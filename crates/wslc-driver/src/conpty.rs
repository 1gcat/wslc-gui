#![cfg(windows)]

use std::ffi::OsStr;
use std::fs::File;
use std::io::Read;
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::FromRawHandle;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::mpsc;
use windows_sys::Win32::Foundation::{
    CloseHandle, FALSE, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Console::{COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CREATE_SUSPENDED, CreateEventW, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, InitializeProcThreadAttributeList,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION,
    ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW, SetEvent, TerminateProcess,
    UpdateProcThreadAttribute, WaitForMultipleObjects,
};

use crate::error::DriverError;
use crate::exec::{
    CommandOutputStream, CommandSpec, OutputChunk, ProcessJobHook, StreamChannel,
    format_command_for_log, quote_win32_arg,
};
use crate::model::ExecResult;

const PTY_COLS: i16 = 160;
const PTY_ROWS: i16 = 40;
const PTY_CHANNEL_CAPACITY: usize = 256;
const PTY_MAX_LINE_BYTES: usize = 256 * 1024;

struct OwnedHandle(HANDLE);

impl OwnedHandle {
    unsafe fn from_raw(raw: HANDLE) -> Option<Self> {
        if raw.is_null() || raw == INVALID_HANDLE_VALUE {
            None
        } else {
            Some(Self(raw))
        }
    }

    fn as_raw(&self) -> HANDLE {
        self.0
    }

    fn into_raw(self) -> HANDLE {
        let raw = self.0;
        std::mem::forget(self);
        raw
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: `OwnedHandle` exclusively owns a valid Win32 handle.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

// SAFETY: Kernel handles (pipes, processes, events) are safe to move/share across threads.
unsafe impl Send for OwnedHandle {}
unsafe impl Sync for OwnedHandle {}

struct OwnedPseudoConsole(HPCON);

impl Drop for OwnedPseudoConsole {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: `self.0` was created by `CreatePseudoConsole` and is closed exactly once.
            unsafe {
                ClosePseudoConsole(self.0);
            }
        }
    }
}

// SAFETY: `HPCON` is an opaque Win32 kernel pseudo-console handle safe to close from worker threads.
unsafe impl Send for OwnedPseudoConsole {}

struct ProcThreadAttrList {
    buf: Vec<u8>,
    initialized: bool,
}

impl ProcThreadAttrList {
    fn new(count: u32) -> Result<Self, std::io::Error> {
        let mut size: usize = 0;
        // SAFETY: First call queries required buffer byte length.
        unsafe {
            let _ = InitializeProcThreadAttributeList(std::ptr::null_mut(), count, 0, &mut size);
        }
        if size == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut buf = vec![0u8; size];
        // SAFETY: `buf` is sized to the exact length reported by `InitializeProcThreadAttributeList`.
        let ok = unsafe {
            InitializeProcThreadAttributeList(
                buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST,
                count,
                0,
                &mut size,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self {
            buf,
            initialized: true,
        })
    }

    fn as_mut_ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST
    }

    fn set_pseudo_console(&mut self, hpc: HPCON) -> Result<(), std::io::Error> {
        // SAFETY: `self.buf` holds an initialized attribute list; `hpc` stays alive until `CreateProcessW` returns.
        let ok = unsafe {
            UpdateProcThreadAttribute(
                self.as_mut_ptr(),
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                hpc as *const core::ffi::c_void,
                size_of::<HPCON>(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for ProcThreadAttrList {
    fn drop(&mut self) {
        if self.initialized {
            // SAFETY: Matches successful `InitializeProcThreadAttributeList`.
            unsafe {
                DeleteProcThreadAttributeList(self.as_mut_ptr());
            }
        }
    }
}

struct CancelSignal {
    event: OwnedHandle,
    cancelled: AtomicBool,
}

impl CancelSignal {
    fn new() -> Result<Arc<Self>, std::io::Error> {
        // SAFETY: Creates an unnamed manual-reset Win32 event initially unsignaled.
        let raw = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        let event =
            unsafe { OwnedHandle::from_raw(raw) }.ok_or_else(std::io::Error::last_os_error)?;
        Ok(Arc::new(Self {
            event,
            cancelled: AtomicBool::new(false),
        }))
    }

    fn trigger(&self) {
        self.cancelled.store(true, Ordering::Release);
        // SAFETY: `self.event` is a live Win32 event handle.
        unsafe {
            let _ = SetEvent(self.event.as_raw());
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    fn raw_handle(&self) -> HANDLE {
        self.event.as_raw()
    }
}

fn create_pipe_pair() -> Result<(OwnedHandle, OwnedHandle), std::io::Error> {
    let mut read_raw: HANDLE = std::ptr::null_mut();
    let mut write_raw: HANDLE = std::ptr::null_mut();
    // SAFETY: Output pointers are valid stack locations.
    let ok = unsafe { CreatePipe(&mut read_raw, &mut write_raw, std::ptr::null(), 0) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let read =
        unsafe { OwnedHandle::from_raw(read_raw) }.ok_or_else(std::io::Error::last_os_error)?;
    let write =
        unsafe { OwnedHandle::from_raw(write_raw) }.ok_or_else(std::io::Error::last_os_error)?;
    Ok((read, write))
}

fn build_command_line_wide(spec: &CommandSpec) -> Vec<u16> {
    let mut parts = Vec::with_capacity(spec.args.len() + 1);
    parts.push(quote_win32_arg(&spec.program.to_string_lossy()));
    for arg in &spec.args {
        parts.push(quote_win32_arg(arg));
    }
    let joined = parts.join(" ");
    let mut wide: Vec<u16> = OsStr::new(&joined).encode_wide().collect();
    wide.push(0);
    wide
}

/// Spawns `spec` attached to a headless Windows ConPTY (`CreatePseudoConsole`) so CLI tools
/// like `wslc.exe` detect a real TTY, flush output immediately, and emit live byte progress.
pub(crate) fn spawn_conpty_stream(
    spec: &CommandSpec,
    job_hook: &dyn ProcessJobHook,
) -> Result<CommandOutputStream, DriverError> {
    let cmd_log = format_command_for_log(spec);
    let timeout = spec.timeout;
    let max_bytes = spec.max_output_bytes;

    let (in_read, in_write) = create_pipe_pair()?;
    let (out_read, out_write) = create_pipe_pair()?;

    let mut hpc_raw: HPCON = 0;
    // SAFETY: All pipe handles are valid; ConPTY duplicates the ends it uses.
    let hr = unsafe {
        CreatePseudoConsole(
            COORD {
                X: PTY_COLS,
                Y: PTY_ROWS,
            },
            in_read.as_raw(),
            out_write.as_raw(),
            0,
            &mut hpc_raw,
        )
    };
    if hr != 0 || hpc_raw == 0 {
        return Err(DriverError::Io(std::io::Error::other(format!(
            "CreatePseudoConsole failed (HRESULT 0x{:08X})",
            hr as u32
        ))));
    }
    let hpc = OwnedPseudoConsole(hpc_raw);

    // Close child-side pipe ends in our process immediately so ConPTY owns them solely.
    drop(in_read);
    drop(out_write);

    let mut attr_list = ProcThreadAttrList::new(1)?;
    attr_list.set_pseudo_console(hpc.0)?;

    // SAFETY: `STARTUPINFOEXW` is valid when zeroed and `cb` is set to its exact byte size.
    let mut si: STARTUPINFOEXW = unsafe { zeroed() };
    si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    // Explicitly null standard handles so the child binds to ConPTY instead of inheriting
    // a redirected stdout/stderr handle from a parent shell or test runner.
    si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    si.StartupInfo.hStdInput = std::ptr::null_mut();
    si.StartupInfo.hStdOutput = std::ptr::null_mut();
    si.StartupInfo.hStdError = std::ptr::null_mut();
    si.lpAttributeList = attr_list.as_mut_ptr();

    let mut cmd_wide = build_command_line_wide(spec);
    // SAFETY: `PROCESS_INFORMATION` is a plain C struct initialized by `CreateProcessW`.
    let mut pi: PROCESS_INFORMATION = unsafe { zeroed() };

    let created = unsafe {
        CreateProcessW(
            std::ptr::null(),
            cmd_wide.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            FALSE,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED,
            std::ptr::null(),
            std::ptr::null(),
            &si.StartupInfo,
            &mut pi,
        )
    };
    if created == 0 {
        return Err(DriverError::Io(std::io::Error::last_os_error()));
    }

    let process_handle =
        unsafe { OwnedHandle::from_raw(pi.hProcess) }.ok_or_else(std::io::Error::last_os_error)?;
    let thread_handle =
        unsafe { OwnedHandle::from_raw(pi.hThread) }.ok_or_else(std::io::Error::last_os_error)?;

    // Attach child PID to Job Object while suspended (zero orphan window).
    if let Err(err) = job_hook.attach(pi.dwProcessId) {
        // SAFETY: `process_handle` is a live suspended child process.
        unsafe {
            let _ = TerminateProcess(process_handle.as_raw(), 1);
        }
        return Err(DriverError::Io(err));
    }

    // SAFETY: `thread_handle` is the primary thread of the newly created suspended process.
    let resumed = unsafe { ResumeThread(thread_handle.as_raw()) };
    drop(thread_handle);
    if resumed == u32::MAX {
        unsafe {
            let _ = TerminateProcess(process_handle.as_raw(), 1);
        }
        return Err(DriverError::Io(std::io::Error::last_os_error()));
    }

    tracing::debug!(
        cmd = %cmd_log,
        pid = pi.dwProcessId,
        timeout_ms = timeout.as_millis() as u64,
        "spawned ConPTY streaming command"
    );

    let cancel = CancelSignal::new()?;
    let (tx, rx) = mpsc::channel(PTY_CHANNEL_CAPACITY);

    // Transfer `out_read` into a blocking OS thread so PTY bytes stream to Tokio immediately.
    let reader_file = unsafe { File::from_raw_handle(out_read.into_raw() as _) };
    let reader_cancel = Arc::clone(&cancel);
    let reader_thread = std::thread::Builder::new()
        .name("wslc-conpty-reader".to_owned())
        .spawn(move || read_pty_loop(reader_file, tx, max_bytes, reader_cancel))
        .map_err(DriverError::Io)?;

    let wait_cancel = Arc::clone(&cancel);
    let task = tokio::task::spawn_blocking(move || {
        let handles = [process_handle.as_raw(), wait_cancel.raw_handle()];
        let wait_ms = timeout.as_millis().min(u32::MAX as u128) as u32;
        // SAFETY: Both handles remain live for the duration of the wait.
        let wait_result = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), FALSE, wait_ms) };

        let mut timed_out = false;
        let mut exit_code: Option<i32> = None;

        if wait_result == WAIT_OBJECT_0 {
            let mut raw_code: u32 = 0;
            // SAFETY: Process has exited; querying its exit code.
            let ok = unsafe { GetExitCodeProcess(process_handle.as_raw(), &mut raw_code) };
            if ok != 0 {
                exit_code = Some(raw_code as i32);
            }
        } else if wait_result == WAIT_OBJECT_0 + 1 || wait_cancel.is_cancelled() {
            // Cancelled by caller.
            unsafe {
                let _ = TerminateProcess(process_handle.as_raw(), 1);
            }
        } else if wait_result == WAIT_TIMEOUT {
            timed_out = true;
            unsafe {
                let _ = TerminateProcess(process_handle.as_raw(), 1);
            }
        } else {
            unsafe {
                let _ = TerminateProcess(process_handle.as_raw(), 1);
            }
            drop(hpc);
            drop(in_write);
            let _ = reader_thread.join();
            return Err(DriverError::Io(std::io::Error::last_os_error()));
        }

        // Closing the PseudoConsole flushes any final buffered VT output and signals EOF
        // to the reader thread so it drains cleanly and terminates.
        drop(hpc);
        drop(in_write);

        let (captured_raw, truncated) = reader_thread.join().unwrap_or_default();

        if timed_out {
            tracing::warn!(cmd = %cmd_log, "ConPTY streaming command timed out");
            return Err(DriverError::Timeout);
        }
        if wait_cancel.is_cancelled() {
            return Err(DriverError::Io(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "ConPTY stream cancelled by consumer",
            )));
        }

        let clean_text = clean_conpty_transcript(&captured_raw);
        let exec_result = ExecResult {
            exit_code,
            stdout: clean_text.clone(),
            stderr: String::new(),
            stdout_truncated: truncated,
            stderr_truncated: false,
        };
        if exec_result.success() {
            Ok(exec_result)
        } else {
            Err(DriverError::NonZeroExit {
                cmd: cmd_log,
                code: exec_result.exit_code,
                stderr: clean_text,
            })
        }
    });

    let kill_signal = Arc::clone(&cancel);
    let on_kill: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        kill_signal.trigger();
    });

    Ok(CommandOutputStream::from_parts(rx, task, Some(on_kill)))
}

fn read_pty_loop(
    mut file: File,
    tx: mpsc::Sender<OutputChunk>,
    max_bytes: usize,
    cancel: Arc<CancelSignal>,
) -> (Vec<u8>, bool) {
    let mut buf = [0u8; 4096];
    let mut captured: Vec<u8> = Vec::with_capacity(max_bytes.min(64 * 1024));
    let mut truncated = false;
    let mut splitter = PtyVtSplitter::new();
    let mut emitted: Vec<(String, bool)> = Vec::with_capacity(16);

    loop {
        let read = match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => break,
        };

        let slice = &buf[..read];
        let remaining = max_bytes.saturating_sub(captured.len());
        if remaining > 0 {
            let take = remaining.min(slice.len());
            captured.extend_from_slice(&slice[..take]);
            if take < slice.len() {
                truncated = true;
            }
        } else {
            truncated = true;
        }

        emitted.clear();
        splitter.push_bytes(slice, &mut emitted);
        for (text, carriage_return) in emitted.drain(..) {
            if tx
                .blocking_send(OutputChunk {
                    channel: StreamChannel::Stdout,
                    text,
                    carriage_return,
                })
                .is_err()
            {
                cancel.trigger();
                return (captured, truncated);
            }
        }
    }

    if !cancel.is_cancelled() {
        emitted.clear();
        splitter.finish(&mut emitted);
        for (text, carriage_return) in emitted.drain(..) {
            let _ = tx.blocking_send(OutputChunk {
                channel: StreamChannel::Stdout,
                text,
                carriage_return,
            });
        }
    }

    (captured, truncated)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum VtParseState {
    Normal,
    Esc,
    EscSkip(u8),
    Csi(Vec<u8>),
    Osc { saw_esc: bool },
}

/// Incremental VT/ConPTY stream splitter that separates multi-line and cursor-positioned
/// terminal repaints (`\x1b[row;colH`, `\x1b[?25h`, `\r`, `\n`) into clean individual lines
/// in real time — without waiting for `\n` or merging sibling progress rows together.
struct PtyVtSplitter {
    state: VtParseState,
    line_buf: Vec<u8>,
    line_from_cursor_or_cr: bool,
    skip_leading_lf: bool,
}

impl PtyVtSplitter {
    fn new() -> Self {
        Self {
            state: VtParseState::Normal,
            line_buf: Vec::with_capacity(256),
            line_from_cursor_or_cr: false,
            skip_leading_lf: false,
        }
    }

    fn flush_line(&mut self, force_cr: bool, out: &mut Vec<(String, bool)>) {
        if self.line_buf.is_empty() {
            return;
        }
        let raw = String::from_utf8_lossy(&self.line_buf);
        let cleaned = raw.trim_end();
        if !cleaned.trim().is_empty() {
            out.push((cleaned.to_owned(), force_cr || self.line_from_cursor_or_cr));
        }
        self.line_buf.clear();
    }

    fn push_bytes(&mut self, slice: &[u8], out: &mut Vec<(String, bool)>) {
        let mut i = 0;
        while i < slice.len() {
            let b = slice[i];
            i += 1;

            match &mut self.state {
                VtParseState::Normal => {
                    if self.skip_leading_lf {
                        self.skip_leading_lf = false;
                        if b == b'\n' {
                            continue;
                        }
                    }
                    match b {
                        0x1B => {
                            self.state = VtParseState::Esc;
                        }
                        b'\r' => {
                            if i < slice.len() && slice[i] == b'\n' {
                                i += 1;
                                self.flush_line(false, out);
                                self.line_from_cursor_or_cr = false;
                            } else {
                                self.skip_leading_lf = true;
                                self.flush_line(true, out);
                                self.line_from_cursor_or_cr = true;
                            }
                        }
                        b'\n' => {
                            self.flush_line(false, out);
                            self.line_from_cursor_or_cr = false;
                        }
                        b'\t' | 0x20..=0x7E | 0x80..=0xFF
                            if self.line_buf.len() < PTY_MAX_LINE_BYTES =>
                        {
                            self.line_buf.push(b);
                        }
                        _ => {
                            // Ignore NUL, BEL, BS, and other non-printable control bytes.
                        }
                    }
                }
                VtParseState::Esc => match b {
                    b'[' => {
                        self.state = VtParseState::Csi(Vec::with_capacity(16));
                    }
                    b']' => {
                        self.state = VtParseState::Osc { saw_esc: false };
                    }
                    b'(' | b')' | b'*' | b'+' => {
                        self.state = VtParseState::EscSkip(1);
                    }
                    _ => {
                        self.state = VtParseState::Normal;
                    }
                },
                VtParseState::EscSkip(rem) => {
                    if *rem <= 1 {
                        self.state = VtParseState::Normal;
                    } else {
                        *rem -= 1;
                    }
                }
                VtParseState::Csi(params) => {
                    if (0x20..=0x3F).contains(&b) {
                        if params.len() < 64 {
                            params.push(b);
                        }
                    } else {
                        let is_cursor_move = matches!(
                            b,
                            b'H' | b'f' | b'A' | b'B' | b'E' | b'F' | b'G' | b'd' | b'J'
                        );
                        let is_frame_commit = b == b'h' && params.as_slice() == b"?25";
                        self.state = VtParseState::Normal;
                        if is_cursor_move || is_frame_commit {
                            self.flush_line(true, out);
                            self.line_from_cursor_or_cr = is_cursor_move;
                        }
                    }
                }
                VtParseState::Osc { saw_esc } => {
                    if b == 0x07 || (*saw_esc && b == b'\\') {
                        self.state = VtParseState::Normal;
                    } else if *saw_esc && b == b'[' {
                        self.state = VtParseState::Csi(Vec::with_capacity(16));
                    } else {
                        *saw_esc = b == 0x1B;
                    }
                }
            }
        }
    }

    fn finish(&mut self, out: &mut Vec<(String, bool)>) {
        self.flush_line(false, out);
    }
}

fn clean_conpty_transcript(raw: &[u8]) -> String {
    let mut splitter = PtyVtSplitter::new();
    let mut lines = Vec::new();
    splitter.push_bytes(raw, &mut lines);
    splitter.finish(&mut lines);
    lines
        .into_iter()
        .map(|(line, _)| line)
        .collect::<Vec<_>>()
        .join("\n")
}
