use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use regex::bytes::Regex as BytesRegex;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio::task::{AbortHandle, JoinHandle};

use crate::error::DriverError;
use crate::model::ExecResult;

/// Win32 creation flag preventing console window flashes for background children.
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Default maximum captured bytes per stdout/stderr stream (4 MiB).
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;

/// Default timeout for read-only CLI invocations.
pub const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(15);

/// Default timeout for mutating CLI invocations.
pub const DEFAULT_MUTATION_TIMEOUT: Duration = Duration::from_secs(600);

const STREAM_CHANNEL_CAPACITY: usize = 256;
const DEFAULT_STREAM_LINE_BYTES: usize = 1024 * 1024;
const PROMPT_TAIL_BYTES: usize = 64;

/// Aborts all registered spawned tasks when dropped unless explicitly disarmed.
struct AbortOnDrop(Vec<AbortHandle>);

impl AbortOnDrop {
    fn new(handles: impl IntoIterator<Item = AbortHandle>) -> Self {
        Self(handles.into_iter().collect())
    }

    fn push(&mut self, handle: AbortHandle) {
        self.0.push(handle);
    }

    #[cfg(test)]
    fn disarm(&mut self) {
        self.0.clear();
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        for handle in &self.0 {
            handle.abort();
        }
    }
}

/// Secret payload delivered exclusively over piped `stdin` and redacted in `Debug`.
pub struct SecretStdin(Vec<u8>);

impl SecretStdin {
    #[must_use]
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    #[must_use]
    pub fn from_string(text: String) -> Self {
        Self(text.into_bytes())
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for SecretStdin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl Drop for SecretStdin {
    fn drop(&mut self) {
        self.0.fill(0);
    }
}

/// Process execution specification with bounded timeout, output cap, and redaction.
#[derive(Debug)]
pub struct CommandSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub stdin: Option<SecretStdin>,
    pub timeout: Duration,
    pub max_output_bytes: usize,
    pub redact_arg_indices: Vec<usize>,
}

impl CommandSpec {
    #[must_use]
    pub fn new(program: PathBuf, args: Vec<String>) -> Self {
        Self {
            program,
            args,
            stdin: None,
            timeout: DEFAULT_READ_TIMEOUT,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            redact_arg_indices: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_stdin(mut self, stdin: SecretStdin) -> Self {
        self.stdin = Some(stdin);
        self
    }

    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    #[must_use]
    pub const fn with_max_output_bytes(mut self, max_output_bytes: usize) -> Self {
        self.max_output_bytes = max_output_bytes;
        self
    }

    #[must_use]
    pub fn with_redact_arg_indices(mut self, redact_arg_indices: Vec<usize>) -> Self {
        self.redact_arg_indices = redact_arg_indices;
        self
    }
}

/// Hook for attaching spawned non-interactive child PIDs to a platform Job Object.
pub trait ProcessJobHook: Send + Sync {
    fn attach(&self, pid: u32) -> Result<(), std::io::Error>;
}

/// No-op [`ProcessJobHook`] for unit tests and non-Windows targets.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopProcessJobHook;

impl ProcessJobHook for NoopProcessJobHook {
    fn attach(&self, _pid: u32) -> Result<(), std::io::Error> {
        Ok(())
    }
}

/// Formats a [`CommandSpec`] safely for trace logs, masking redacted arguments
/// and never printing [`SecretStdin`] contents.
#[must_use]
pub fn format_command_for_log(spec: &CommandSpec) -> String {
    let mut parts = Vec::with_capacity(spec.args.len() + 1);
    parts.push(spec.program.display().to_string());
    for (idx, arg) in spec.args.iter().enumerate() {
        if spec.redact_arg_indices.contains(&idx) {
            parts.push("[REDACTED]".to_owned());
        } else {
            parts.push(arg.clone());
        }
    }
    let mut formatted = parts.join(" ");
    if spec.stdin.is_some() {
        formatted.push_str(" < [REDACTED]");
    }
    formatted
}

/// Returns `Err(DriverError::ConfirmationPromptBlocked)` when command output
/// contains an interactive `[y/N]` prompt (even if exit status is `0`).
pub fn detect_declined_confirmation_prompt(output: &str) -> Result<(), DriverError> {
    if has_confirmation_prompt_bytes(output.as_bytes()) {
        Err(DriverError::ConfirmationPromptBlocked)
    } else {
        Ok(())
    }
}

fn has_confirmation_prompt_bytes(output: &[u8]) -> bool {
    static PROMPT_RE: OnceLock<BytesRegex> = OnceLock::new();
    let regex = PROMPT_RE.get_or_init(|| {
        BytesRegex::new(r"(?i)\[y/n\]").expect("confirmation prompt regex must compile")
    });
    regex.is_match(output)
}

/// Stream source for an [`OutputChunk`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamChannel {
    Stdout,
    Stderr,
}

/// Single progress or log segment emitted by a streaming command.
///
/// `carriage_return` is `true` when the segment was terminated by a bare `\r`
/// (in-place terminal progress update) rather than a newline (`\n` / `\r\n`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputChunk {
    pub channel: StreamChannel,
    pub text: String,
    pub carriage_return: bool,
}

/// Handle to a streaming child process emitting CR/LF-delimited stdout & stderr
/// progress chunks while capturing bounded full output for exit diagnostics.
///
/// Dropping this handle aborts reader tasks and kills the underlying child process.
pub struct CommandOutputStream {
    chunks: mpsc::Receiver<OutputChunk>,
    task: Option<JoinHandle<Result<ExecResult, DriverError>>>,
    on_kill: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl CommandOutputStream {
    #[cfg(windows)]
    pub(crate) fn from_parts(
        chunks: mpsc::Receiver<OutputChunk>,
        task: JoinHandle<Result<ExecResult, DriverError>>,
        on_kill: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Self {
        Self {
            chunks,
            task: Some(task),
            on_kill,
        }
    }

    /// Builds an in-memory chunk stream for mock drivers and unit tests.
    #[must_use]
    pub fn from_chunks(chunks: Vec<OutputChunk>, outcome: Result<ExecResult, DriverError>) -> Self {
        let (tx, rx) = mpsc::channel(chunks.len().max(1));
        let task = tokio::spawn(async move {
            for chunk in chunks {
                if tx.send(chunk).await.is_err() {
                    break;
                }
            }
            outcome
        });
        Self {
            chunks: rx,
            task: Some(task),
            on_kill: None,
        }
    }

    /// Receives the next stdout/stderr segment, or `None` once streaming ends.
    pub async fn next_chunk(&mut self) -> Option<OutputChunk> {
        self.chunks.recv().await
    }

    /// Awaits child completion and returns [`ExecResult`] on exit 0, or
    /// [`DriverError::NonZeroExit`] / [`DriverError::Timeout`] on failure.
    pub async fn finish(&mut self) -> Result<ExecResult, DriverError> {
        if let Some(task) = self.task.take() {
            task.await.unwrap_or_else(|err| {
                Err(DriverError::Io(std::io::Error::other(format!(
                    "output stream task failed: {err}"
                ))))
            })
        } else {
            Err(DriverError::Io(std::io::Error::other(
                "output stream already finished or cancelled",
            )))
        }
    }

    /// Immediately aborts streaming and kills the underlying child process.
    pub fn kill(&mut self) {
        self.chunks.close();
        if let Some(cancel_fn) = self.on_kill.take() {
            cancel_fn();
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl Drop for CommandOutputStream {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Handle to a streaming child process emitting stdout lines over a bounded channel.
///
/// Dropping this handle aborts the reader task and kills the underlying process.
pub struct ChildLineStream {
    lines: mpsc::Receiver<String>,
    task: Option<JoinHandle<Result<Option<i32>, std::io::Error>>>,
}

impl ChildLineStream {
    /// Builds an in-memory line stream for mock drivers and unit tests.
    pub(crate) fn from_lines(lines: Vec<String>) -> Self {
        let (tx, rx) = mpsc::channel(lines.len().max(1));
        let task = tokio::spawn(async move {
            for line in lines {
                if tx.send(line).await.is_err() {
                    break;
                }
            }
            Ok(Some(0))
        });
        Self {
            lines: rx,
            task: Some(task),
        }
    }

    /// Receives the next line from stdout, or `None` once the stream finishes.
    pub async fn next_line(&mut self) -> Option<String> {
        self.lines.recv().await
    }

    /// Waits for the child process task to finish and returns its exit code.
    pub async fn wait(&mut self) -> Result<Option<i32>, std::io::Error> {
        if let Some(task) = self.task.take() {
            task.await.unwrap_or_else(|err| {
                Err(std::io::Error::other(format!(
                    "line stream task failed: {err}"
                )))
            })
        } else {
            Ok(None)
        }
    }

    /// Terminates the underlying streaming child process.
    pub fn kill(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl Drop for ChildLineStream {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Safe asynchronous subprocess executor with Job Object attachment,
/// `CREATE_NO_WINDOW`, bounded output capture, and timeouts.
#[derive(Clone)]
pub struct ProcessExecutor {
    job_hook: Arc<dyn ProcessJobHook>,
}

impl ProcessExecutor {
    #[must_use]
    pub fn new(job_hook: Arc<dyn ProcessJobHook>) -> Self {
        Self { job_hook }
    }

    #[must_use]
    pub fn noop() -> Self {
        Self::new(Arc::new(NoopProcessJobHook))
    }

    /// Runs a subprocess to completion with bounded output capture and timeout.
    pub async fn run(&self, spec: CommandSpec) -> Result<ExecResult, DriverError> {
        let (result, _) = self.run_captured(spec).await?;
        Ok(result)
    }

    async fn run_captured(&self, spec: CommandSpec) -> Result<(ExecResult, bool), DriverError> {
        let cmd_log = format_command_for_log(&spec);
        let timeout_ms = spec.timeout.as_millis() as u64;
        tracing::debug!(cmd = %cmd_log, timeout_ms, "spawning command");

        let mut cmd = configure_command(&spec);
        let mut child = cmd.spawn()?;
        attach_job_or_kill(&*self.job_hook, &mut child)?;

        let stdin_pipe = child.stdin.take();
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();

        let stdin_task = spawn_stdin_writer(stdin_pipe, spec.stdin);
        let max_bytes = spec.max_output_bytes;

        let stdout_task = tokio::spawn(async move {
            match stdout_pipe {
                Some(pipe) => read_capped(pipe, max_bytes).await,
                None => Ok((Vec::new(), false, false)),
            }
        });
        let stderr_task = tokio::spawn(async move {
            match stderr_pipe {
                Some(pipe) => read_capped(pipe, max_bytes).await,
                None => Ok((Vec::new(), false, false)),
            }
        });

        let mut task_guard =
            AbortOnDrop::new([stdout_task.abort_handle(), stderr_task.abort_handle()]);
        if let Some(ref writer) = stdin_task {
            task_guard.push(writer.abort_handle());
        }

        let wait_res = tokio::time::timeout(spec.timeout, async {
            let status = child.wait().await;
            let stdout = stdout_task.await;
            let stderr = stderr_task.await;
            (status, stdout, stderr)
        })
        .await;

        let (status_res, stdout_join, stderr_join) = match wait_res {
            Ok(tuple) => tuple,
            Err(_) => {
                let _ = child.start_kill();
                drop(task_guard);
                tracing::warn!(cmd = %cmd_log, timeout_ms, "command timed out");
                return Err(DriverError::Timeout);
            }
        };

        drop(task_guard);

        let status = status_res?;
        let (stdout_bytes, stdout_truncated, stdout_prompt) = stdout_join
            .map_err(|err| std::io::Error::other(format!("stdout reader failed: {err}")))??;
        let (stderr_bytes, stderr_truncated, stderr_prompt) = stderr_join
            .map_err(|err| std::io::Error::other(format!("stderr reader failed: {err}")))??;

        let exec_result = ExecResult {
            exit_code: status.code(),
            stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
            stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
            stdout_truncated,
            stderr_truncated,
        };
        Ok((exec_result, stdout_prompt || stderr_prompt))
    }

    /// Runs a non-interactive command and rejects `[y/N]` confirmation prompts
    /// anywhere in stdout/stderr (even past `max_output_bytes` or on exit `0`).
    pub async fn run_non_interactive(&self, spec: CommandSpec) -> Result<ExecResult, DriverError> {
        let (result, prompt_detected) = self.run_captured(spec).await?;
        if prompt_detected {
            return Err(DriverError::ConfirmationPromptBlocked);
        }
        Ok(result)
    }

    /// Spawns a long-lived child process streaming stdout lines through a bounded channel.
    /// Stderr lines are drained to debug logs so diagnostic messages cannot corrupt structured stdout.
    pub fn spawn_line_stream(&self, spec: CommandSpec) -> Result<ChildLineStream, DriverError> {
        self.spawn_line_stream_inner(spec, false)
    }

    /// Spawns a long-lived child process streaming both stdout and stderr lines merged
    /// into the same bounded channel (used for `container logs --follow`).
    pub fn spawn_merged_line_stream(
        &self,
        spec: CommandSpec,
    ) -> Result<ChildLineStream, DriverError> {
        self.spawn_line_stream_inner(spec, true)
    }

    /// Spawns a long-running CLI command streaming CR/LF-delimited stdout & stderr chunks
    /// in real time while capturing bounded full output for `DriverError::NonZeroExit`.
    pub fn spawn_output_stream(
        &self,
        spec: CommandSpec,
    ) -> Result<CommandOutputStream, DriverError> {
        let cmd_log = format_command_for_log(&spec);
        let timeout = spec.timeout;
        let max_bytes = spec.max_output_bytes;
        let line_cap = max_bytes.min(DEFAULT_STREAM_LINE_BYTES);
        tracing::debug!(
            cmd = %cmd_log,
            timeout_ms = timeout.as_millis() as u64,
            "spawning streaming output command"
        );

        let mut cmd = configure_command(&spec);
        let mut child = cmd.spawn()?;
        attach_job_or_kill(&*self.job_hook, &mut child)?;

        let stdin_pipe = child.stdin.take();
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();

        let stdin_task = spawn_stdin_writer(stdin_pipe, spec.stdin);
        let (tx, rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);

        let tx_out = tx.clone();
        let stdout_reader = tokio::spawn(async move {
            let mut captured = Vec::with_capacity(max_bytes.min(64 * 1024));
            let mut truncated = false;
            if let Some(out_pipe) = stdout_pipe {
                let mut reader = BufReader::new(out_pipe);
                let mut skip_lf = false;
                while let Some((text, cr, raw_bytes)) =
                    read_progress_segment_capped(&mut reader, line_cap, &mut skip_lf).await?
                {
                    append_capped(&mut captured, &raw_bytes, max_bytes, &mut truncated);
                    if tx_out
                        .send(OutputChunk {
                            channel: StreamChannel::Stdout,
                            text,
                            carriage_return: cr,
                        })
                        .await
                        .is_err()
                    {
                        return Ok::<(Vec<u8>, bool, bool), std::io::Error>((
                            captured, truncated, true,
                        ));
                    }
                }
            }
            Ok((captured, truncated, false))
        });

        let tx_err = tx;
        let stderr_reader = tokio::spawn(async move {
            let mut captured = Vec::with_capacity(max_bytes.min(64 * 1024));
            let mut truncated = false;
            if let Some(err_pipe) = stderr_pipe {
                let mut reader = BufReader::new(err_pipe);
                let mut skip_lf = false;
                while let Some((text, cr, raw_bytes)) =
                    read_progress_segment_capped(&mut reader, line_cap, &mut skip_lf).await?
                {
                    append_capped(&mut captured, &raw_bytes, max_bytes, &mut truncated);
                    if tx_err
                        .send(OutputChunk {
                            channel: StreamChannel::Stderr,
                            text,
                            carriage_return: cr,
                        })
                        .await
                        .is_err()
                    {
                        return Ok::<(Vec<u8>, bool, bool), std::io::Error>((
                            captured, truncated, true,
                        ));
                    }
                }
            }
            Ok((captured, truncated, false))
        });

        let mut bg_guard =
            AbortOnDrop::new([stdout_reader.abort_handle(), stderr_reader.abort_handle()]);
        if let Some(ref writer) = stdin_task {
            bg_guard.push(writer.abort_handle());
        }

        let task = tokio::spawn(async move {
            let _bg_guard = bg_guard;
            let wait_res = tokio::time::timeout(timeout, async {
                let mut stdout_reader = stdout_reader;
                let mut stderr_reader = stderr_reader;
                let mut out_res: Option<(Vec<u8>, bool)> = None;
                let mut err_res: Option<(Vec<u8>, bool)> = None;

                while out_res.is_none() || err_res.is_none() {
                    tokio::select! {
                        res = &mut stdout_reader, if out_res.is_none() => {
                            let (bytes, trunc, closed) = res
                                .map_err(|e| std::io::Error::other(format!("stdout reader failed: {e}")))??;
                            if closed {
                                let _ = child.start_kill();
                                return Ok(None);
                            }
                            out_res = Some((bytes, trunc));
                        }
                        res = &mut stderr_reader, if err_res.is_none() => {
                            let (bytes, trunc, closed) = res
                                .map_err(|e| std::io::Error::other(format!("stderr reader failed: {e}")))??;
                            if closed {
                                let _ = child.start_kill();
                                return Ok(None);
                            }
                            err_res = Some((bytes, trunc));
                        }
                    }
                }

                let status = child.wait().await?;
                let (stdout_bytes, stdout_truncated) = out_res.unwrap_or_default();
                let (stderr_bytes, stderr_truncated) = err_res.unwrap_or_default();
                Ok::<Option<ExecResult>, std::io::Error>(Some(ExecResult {
                    exit_code: status.code(),
                    stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
                    stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
                    stdout_truncated,
                    stderr_truncated,
                }))
            })
            .await;

            let exec_result = match wait_res {
                Ok(Ok(Some(res))) => res,
                Ok(Ok(None)) => {
                    return Err(DriverError::Io(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "stream cancelled by consumer",
                    )));
                }
                Ok(Err(err)) => return Err(DriverError::Io(err)),
                Err(_) => {
                    let _ = child.start_kill();
                    tracing::warn!(cmd = %cmd_log, "streaming output command timed out");
                    return Err(DriverError::Timeout);
                }
            };

            if exec_result.success() {
                Ok(exec_result)
            } else {
                Err(DriverError::NonZeroExit {
                    cmd: cmd_log,
                    code: exec_result.exit_code,
                    stderr: if exec_result.stderr.trim().is_empty() {
                        exec_result.stdout
                    } else {
                        exec_result.stderr
                    },
                })
            }
        });

        Ok(CommandOutputStream {
            chunks: rx,
            task: Some(task),
            on_kill: None,
        })
    }

    /// Spawns a streaming CLI command inside a headless Windows ConPTY (`CreatePseudoConsole`)
    /// so TTY-aware executables (such as `wslc.exe image pull`) flush live progress updates
    /// immediately instead of full-buffering stdout until exit.
    ///
    /// Automatically falls back to [`Self::spawn_output_stream`] on non-Windows platforms or
    /// if ConPTY initialization fails.
    pub fn spawn_pty_output_stream(
        &self,
        spec: CommandSpec,
    ) -> Result<CommandOutputStream, DriverError> {
        #[cfg(windows)]
        {
            match crate::conpty::spawn_conpty_stream(&spec, &*self.job_hook) {
                Ok(stream) => return Ok(stream),
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "ConPTY spawn unavailable; falling back to piped output stream"
                    );
                }
            }
        }
        self.spawn_output_stream(spec)
    }

    fn spawn_line_stream_inner(
        &self,
        spec: CommandSpec,
        merge_stderr: bool,
    ) -> Result<ChildLineStream, DriverError> {
        let cmd_log = format_command_for_log(&spec);
        tracing::debug!(cmd = %cmd_log, merge_stderr, "spawning streaming command");

        let mut cmd = configure_command(&spec);
        let mut child = cmd.spawn()?;
        attach_job_or_kill(&*self.job_hook, &mut child)?;

        let stdin_pipe = child.stdin.take();
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let line_cap = spec.max_output_bytes.min(DEFAULT_STREAM_LINE_BYTES);

        let stdin_task = spawn_stdin_writer(stdin_pipe, spec.stdin);
        let (tx, rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);

        let task = if merge_stderr {
            let tx_out = tx.clone();
            let stdout_reader = tokio::spawn(async move {
                if let Some(out_pipe) = stdout_pipe {
                    let mut reader = BufReader::new(out_pipe);
                    while let Some(line) = read_line_capped(&mut reader, line_cap).await? {
                        if tx_out.send(line).await.is_err() {
                            return Ok::<bool, std::io::Error>(true);
                        }
                    }
                }
                Ok(false)
            });

            let tx_err = tx;
            let stderr_reader = tokio::spawn(async move {
                if let Some(err_pipe) = stderr_pipe {
                    let mut reader = BufReader::new(err_pipe);
                    while let Some(line) = read_line_capped(&mut reader, line_cap).await? {
                        if tx_err.send(line).await.is_err() {
                            return Ok::<bool, std::io::Error>(true);
                        }
                    }
                }
                Ok(false)
            });

            let mut bg_guard =
                AbortOnDrop::new([stdout_reader.abort_handle(), stderr_reader.abort_handle()]);
            if let Some(ref writer) = stdin_task {
                bg_guard.push(writer.abort_handle());
            }

            tokio::spawn(async move {
                let _bg_guard = bg_guard;
                let mut stdout_reader = stdout_reader;
                let mut stderr_reader = stderr_reader;
                let mut out_done = false;
                let mut err_done = false;

                while !out_done || !err_done {
                    tokio::select! {
                        res = &mut stdout_reader, if !out_done => {
                            out_done = true;
                            match res {
                                Ok(Ok(true)) => {
                                    let _ = child.start_kill();
                                    break;
                                }
                                Ok(Ok(false)) => {}
                                Ok(Err(err)) => {
                                    let _ = child.start_kill();
                                    return Err(err);
                                }
                                Err(err) => {
                                    let _ = child.start_kill();
                                    return Err(std::io::Error::other(format!(
                                        "stdout line reader failed: {err}"
                                    )));
                                }
                            }
                        }
                        res = &mut stderr_reader, if !err_done => {
                            err_done = true;
                            match res {
                                Ok(Ok(true)) => {
                                    let _ = child.start_kill();
                                    break;
                                }
                                Ok(Ok(false)) => {}
                                Ok(Err(err)) => {
                                    let _ = child.start_kill();
                                    return Err(err);
                                }
                                Err(err) => {
                                    let _ = child.start_kill();
                                    return Err(std::io::Error::other(format!(
                                        "stderr line reader failed: {err}"
                                    )));
                                }
                            }
                        }
                    }
                }

                let status = child.wait().await?;
                Ok(status.code())
            })
        } else {
            let stderr_drain = tokio::spawn(async move {
                if let Some(err_pipe) = stderr_pipe {
                    let mut reader = BufReader::new(err_pipe);
                    while let Ok(Some(line)) = read_line_capped(&mut reader, line_cap).await {
                        tracing::debug!(stream = "stderr", line = %line, "streaming child stderr");
                    }
                }
            });

            let mut bg_guard = AbortOnDrop::new([stderr_drain.abort_handle()]);
            if let Some(ref writer) = stdin_task {
                bg_guard.push(writer.abort_handle());
            }

            tokio::spawn(async move {
                let _bg_guard = bg_guard;

                if let Some(out_pipe) = stdout_pipe {
                    let mut reader = BufReader::new(out_pipe);
                    while let Some(line) = read_line_capped(&mut reader, line_cap).await? {
                        if tx.send(line).await.is_err() {
                            let _ = child.start_kill();
                            break;
                        }
                    }
                }
                drop(tx);

                let status = child.wait().await?;
                Ok(status.code())
            })
        };

        Ok(ChildLineStream {
            lines: rx,
            task: Some(task),
        })
    }

    /// Launches an interactive terminal (`wt.exe` preferred, falling back to `cmd.exe /c start`)
    /// deliberately detached from the [`ProcessJobHook`] so user shells survive app exit.
    pub fn launch_interactive_terminal(
        &self,
        exe: &Path,
        args: &[String],
    ) -> Result<(), DriverError> {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;

            if let Some(wt_path) = find_on_path("wt.exe") {
                let mut cmd = std::process::Command::new(&wt_path);
                cmd.arg("--")
                    .arg(escape_wt_arg(&exe.to_string_lossy()))
                    .args(args.iter().map(|arg| escape_wt_arg(arg)));
                configure_detached_terminal_command(&mut cmd);
                match cmd.spawn() {
                    Ok(_) => return Ok(()),
                    Err(err) => {
                        tracing::debug!(
                            error = %err,
                            "wt.exe launch failed, falling back to cmd.exe /c start"
                        );
                    }
                }
            }

            let raw = format!(
                r#"/d /s /c "start "" {}""#,
                build_cmd_start_command_line(exe, args)
            );
            let mut cmd = std::process::Command::new(resolve_cmd_exe());
            cmd.raw_arg(&raw);
            configure_detached_terminal_command(&mut cmd);
            cmd.spawn()?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = (exe, args);
            Err(DriverError::UnsupportedCapability(
                "interactive terminal launch",
            ))
        }
    }
}

fn configure_command(spec: &CommandSpec) -> Command {
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

fn attach_job_or_kill(hook: &dyn ProcessJobHook, child: &mut Child) -> Result<(), DriverError> {
    if let Some(pid) = child.id()
        && let Err(err) = hook.attach(pid)
    {
        let _ = child.start_kill();
        return Err(DriverError::Io(err));
    }
    Ok(())
}

fn spawn_stdin_writer(
    stdin_pipe: Option<tokio::process::ChildStdin>,
    secret: Option<SecretStdin>,
) -> Option<JoinHandle<()>> {
    let mut pipe = stdin_pipe?;
    let payload = secret?;
    Some(tokio::spawn(async move {
        if let Err(err) = pipe.write_all(payload.as_bytes()).await
            && err.kind() != std::io::ErrorKind::BrokenPipe
        {
            tracing::debug!(error = %err, "failed writing secret stdin payload");
        }
        let _ = pipe.shutdown().await;
    }))
}

async fn read_capped<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    max_bytes: usize,
) -> Result<(Vec<u8>, bool, bool), std::io::Error> {
    let mut captured = Vec::with_capacity(max_bytes.min(64 * 1024));
    let mut truncated = false;
    let mut prompt_detected = false;
    let mut tail = Vec::with_capacity(PROMPT_TAIL_BYTES * 2);
    let mut chunk = [0u8; 8192];

    loop {
        let read = reader.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        let slice = &chunk[..read];
        if !prompt_detected {
            tail.extend_from_slice(slice);
            if has_confirmation_prompt_bytes(&tail) {
                prompt_detected = true;
            }
            if tail.len() > PROMPT_TAIL_BYTES {
                let drop_len = tail.len() - PROMPT_TAIL_BYTES;
                tail.drain(..drop_len);
            }
        }

        let remaining = max_bytes.saturating_sub(captured.len());
        if remaining > 0 {
            let take = remaining.min(read);
            captured.extend_from_slice(&slice[..take]);
            if take < read {
                truncated = true;
            }
        } else {
            truncated = true;
        }
    }

    Ok((captured, truncated, prompt_detected))
}

async fn read_line_capped<R: AsyncBufReadExt + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<String>, std::io::Error> {
    let mut buf = Vec::new();
    let mut truncated = false;

    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if buf.is_empty() && !truncated {
                return Ok(None);
            }
            break;
        }

        if let Some((chunk, _)) = available.split_once(|&b| b == b'\n') {
            let remaining = max_bytes.saturating_sub(buf.len());
            if remaining > 0 {
                let take = remaining.min(chunk.len());
                buf.extend_from_slice(&chunk[..take]);
            }
            let consumed = chunk.len() + 1;
            reader.consume(consumed);
            break;
        }

        let len = available.len();
        let remaining = max_bytes.saturating_sub(buf.len());
        if remaining > 0 {
            let take = remaining.min(len);
            buf.extend_from_slice(&available[..take]);
            if take < len {
                truncated = true;
            }
        } else {
            truncated = true;
        }
        reader.consume(len);
    }

    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
}

fn append_capped(dst: &mut Vec<u8>, src: &[u8], max_bytes: usize, truncated: &mut bool) {
    let remaining = max_bytes.saturating_sub(dst.len());
    if remaining > 0 {
        let take = remaining.min(src.len());
        dst.extend_from_slice(&src[..take]);
        if take < src.len() {
            *truncated = true;
        }
    } else if !src.is_empty() {
        *truncated = true;
    }
}

/// Reads a single CR- or LF-delimited segment without blocking to peek past a bare `\r`.
///
/// Returns `(decoded_text, is_carriage_return, raw_bytes_with_terminator)` so callers can
/// stream live in-place progress updates immediately while retaining exact full output.
async fn read_progress_segment_capped<R: AsyncBufReadExt + Unpin>(
    reader: &mut R,
    max_bytes: usize,
    skip_leading_lf: &mut bool,
) -> Result<Option<(String, bool, Vec<u8>)>, std::io::Error> {
    let mut buf = Vec::new();
    let mut raw = Vec::new();
    let mut truncated = false;
    let mut carriage_return = false;

    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if buf.is_empty() && !truncated {
                return Ok(None);
            }
            break;
        }

        if *skip_leading_lf {
            *skip_leading_lf = false;
            if available[0] == b'\n' {
                reader.consume(1);
                continue;
            }
        }

        if let Some(pos) = available.iter().position(|&b| b == b'\n' || b == b'\r') {
            let chunk = &available[..pos];
            let delim = available[pos];
            let remaining = max_bytes.saturating_sub(buf.len());
            if remaining > 0 {
                let take = remaining.min(chunk.len());
                buf.extend_from_slice(&chunk[..take]);
                raw.extend_from_slice(&chunk[..take]);
            }
            if delim == b'\r' {
                if available.get(pos + 1) == Some(&b'\n') {
                    raw.push(b'\n');
                    reader.consume(pos + 2);
                    carriage_return = false;
                } else {
                    raw.push(b'\n');
                    reader.consume(pos + 1);
                    *skip_leading_lf = true;
                    carriage_return = true;
                }
            } else {
                raw.push(b'\n');
                reader.consume(pos + 1);
                carriage_return = false;
            }
            break;
        }

        let len = available.len();
        let remaining = max_bytes.saturating_sub(buf.len());
        if remaining > 0 {
            let take = remaining.min(len);
            buf.extend_from_slice(&available[..take]);
            raw.extend_from_slice(&available[..take]);
            if take < len {
                truncated = true;
            }
        } else {
            truncated = true;
        }
        reader.consume(len);
    }

    Ok(Some((
        String::from_utf8_lossy(&buf).into_owned(),
        carriage_return,
        raw,
    )))
}

/// Escapes `;` as `\;` so Windows Terminal (`wt.exe`) does not split arguments
/// into separate subcommands.
#[must_use]
pub fn escape_wt_arg(arg: &str) -> String {
    arg.replace(';', r"\;")
}

/// Formats and escapes a single argument for safe invocation via `cmd.exe /d /s /c`.
#[must_use]
pub fn escape_cmd_arg(arg: &str) -> String {
    let crt = quote_win32_arg(arg);
    let mut out = String::with_capacity(crt.len() + 8);
    for ch in crt.chars() {
        match ch {
            '(' | ')' | '%' | '!' | '^' | '"' | '<' | '>' | '&' | '|' => {
                out.push('^');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

/// Builds the escaped command tail placed after `cmd.exe /d /s /c "start "" ..."`
/// so shell metacharacters cannot be interpreted by `cmd.exe`.
#[must_use]
pub fn build_cmd_start_command_line(exe: &Path, args: &[String]) -> String {
    let mut parts = Vec::with_capacity(args.len() + 1);
    parts.push(escape_cmd_arg(&exe.to_string_lossy()));
    for arg in args {
        parts.push(escape_cmd_arg(arg));
    }
    parts.join(" ")
}

pub(crate) fn quote_win32_arg(arg: &str) -> String {
    let needs_quotes = arg.is_empty()
        || arg
            .chars()
            .any(|ch| ch.is_whitespace() || ch == '"' || "&|<>()^%!;,".contains(ch));
    if !needs_quotes {
        return arg.to_owned();
    }

    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
            continue;
        }
        if ch == '"' {
            for _ in 0..(backslashes * 2 + 1) {
                out.push('\\');
            }
            out.push('"');
        } else {
            for _ in 0..backslashes {
                out.push('\\');
            }
            out.push(ch);
        }
        backslashes = 0;
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Resolves an executable strictly from absolute entries in `path_var`,
/// ignoring empty and relative segments.
#[must_use]
pub fn find_on_path_in(binary: &str, path_var: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let path_var = path_var?;
    for dir in std::env::split_paths(path_var) {
        if dir.as_os_str().is_empty() || !dir.is_absolute() {
            continue;
        }
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(windows)]
fn find_on_path(binary: &str) -> Option<PathBuf> {
    find_on_path_in(binary, std::env::var_os("PATH").as_deref())
}

#[cfg(windows)]
fn configure_detached_terminal_command(cmd: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;

    cmd.inherit_handles(false);
}

#[cfg(windows)]
fn resolve_cmd_exe() -> PathBuf {
    if let Some(system_root) = std::env::var_os("SystemRoot") {
        let candidate = PathBuf::from(system_root).join("System32").join("cmd.exe");
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from("cmd.exe")
}

#[cfg(test)]
mod tests {
    use super::{AbortOnDrop, read_line_capped};

    #[tokio::test]
    async fn abort_on_drop_cancels_pending_task_unless_disarmed() {
        let pending = tokio::spawn(std::future::pending::<()>());
        let mut guard = AbortOnDrop::new([pending.abort_handle()]);
        drop(guard);
        assert!(pending.await.unwrap_err().is_cancelled());

        let kept = tokio::spawn(async { 42u32 });
        guard = AbortOnDrop::new([kept.abort_handle()]);
        guard.disarm();
        drop(guard);
        assert_eq!(kept.await.unwrap(), 42);
    }

    #[tokio::test]
    async fn read_line_capped_handles_lf_crlf_eof_and_truncation() {
        let mut reader = tokio::io::BufReader::new(&b"alpha\r\nbeta\ngamma-too-long\ndelta"[..]);
        assert_eq!(
            read_line_capped(&mut reader, 8).await.unwrap().as_deref(),
            Some("alpha")
        );
        assert_eq!(
            read_line_capped(&mut reader, 8).await.unwrap().as_deref(),
            Some("beta")
        );
        assert_eq!(
            read_line_capped(&mut reader, 8).await.unwrap().as_deref(),
            Some("gamma-to")
        );
        assert_eq!(
            read_line_capped(&mut reader, 8).await.unwrap().as_deref(),
            Some("delta")
        );
        assert_eq!(read_line_capped(&mut reader, 8).await.unwrap(), None);
    }

    #[cfg(windows)]
    #[test]
    fn detached_terminal_command_does_not_inherit_parent_handles() {
        use std::io::Read;
        use std::os::windows::io::FromRawHandle;
        use std::os::windows::process::CommandExt;
        use std::time::Duration;
        use windows_sys::Win32::Foundation::{HANDLE, TRUE};
        use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
        use windows_sys::Win32::System::Pipes::CreatePipe;

        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: TRUE,
        };
        let mut read_raw: HANDLE = std::ptr::null_mut();
        let mut write_raw: HANDLE = std::ptr::null_mut();
        // SAFETY: Output pointers and `SECURITY_ATTRIBUTES` are valid stack locations.
        let ok = unsafe { CreatePipe(&mut read_raw, &mut write_raw, &sa, 0) };
        assert_ne!(ok, 0, "CreatePipe failed");

        // SAFETY: Both handles were freshly created by `CreatePipe`.
        let mut read_file = unsafe { std::fs::File::from_raw_handle(read_raw as _) };
        let write_file = unsafe { std::fs::File::from_raw_handle(write_raw as _) };

        let mut cmd = std::process::Command::new(super::resolve_cmd_exe());
        cmd.raw_arg(r#"/d /s /c "ping -n 4 127.0.0.1 >nul""#)
            .creation_flags(super::CREATE_NO_WINDOW);
        super::configure_detached_terminal_command(&mut cmd);

        let mut child = cmd.spawn().expect("spawn detached cmd");
        // Drop parent's write handle while child is still sleeping.
        drop(write_file);

        let (tx, rx) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let mut buf = [0u8; 8];
            let res = read_file.read(&mut buf);
            let _ = tx.send(res);
        });

        let read_outcome = rx.recv_timeout(Duration::from_millis(600));
        let _ = child.kill();
        let _ = child.wait();
        let _ = reader.join();

        let bytes_read = read_outcome
            .expect("pipe read timed out because detached child inherited parent handle")
            .expect("pipe read failed");
        assert_eq!(
            bytes_read, 0,
            "expected immediate EOF once parent write end closed"
        );

        let mut ok_cmd = std::process::Command::new(super::resolve_cmd_exe());
        ok_cmd
            .raw_arg(r#"/d /s /c "exit 0""#)
            .creation_flags(super::CREATE_NO_WINDOW);
        super::configure_detached_terminal_command(&mut ok_cmd);
        assert!(
            ok_cmd.status().expect("spawn detached exit cmd").success(),
            "detached cmd.exe with inherit_handles(false) should exit cleanly"
        );
    }
}
