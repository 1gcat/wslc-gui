#[cfg(windows)]
use std::ffi::OsStr;
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;

#[cfg(windows)]
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};

#[cfg(windows)]
use crate::error::PlatformError;

/// RAII wrapper ensuring Win32 kernel object handles are closed exactly once.
#[cfg(windows)]
pub(crate) struct OwnedHandle(HANDLE);

#[cfg(windows)]
impl OwnedHandle {
    /// Wraps a raw Win32 handle if it is neither null nor `INVALID_HANDLE_VALUE`.
    ///
    /// # Safety
    /// Caller transfers unique ownership of `handle` and must not close it elsewhere.
    pub(crate) unsafe fn from_raw(handle: HANDLE) -> Option<Self> {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            None
        } else {
            Some(Self(handle))
        }
    }

    pub(crate) fn as_raw(&self) -> HANDLE {
        self.0
    }
}

#[cfg(windows)]
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: `OwnedHandle` exclusively owns a valid non-null kernel handle.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

// SAFETY: `OwnedHandle` is used exclusively for thread-safe kernel objects
// (Job Objects, Events, unowned Mutexes opened with `bInitialOwner = FALSE`, and
// short-lived Process handles) whose lifetimes end in `Drop` via `CloseHandle`.
#[cfg(windows)]
unsafe impl Send for OwnedHandle {}

// SAFETY: Kernel handles are safe to share across threads for wait/signaling/job assignment.
#[cfg(windows)]
unsafe impl Sync for OwnedHandle {}

/// Encodes an `OsStr` as a null-terminated UTF-16 buffer, rejecting interior NULs.
#[cfg(windows)]
pub(crate) fn encode_wide(value: &OsStr) -> Result<Vec<u16>, PlatformError> {
    let mut wide: Vec<u16> = value.encode_wide().collect();
    if wide.contains(&0) {
        return Err(PlatformError::InvalidArgument(
            "string contains an interior NUL character".to_owned(),
        ));
    }
    wide.push(0);
    Ok(wide)
}

/// Encodes a `&str` as a null-terminated UTF-16 buffer, rejecting interior NULs.
#[cfg(windows)]
pub(crate) fn encode_wide_str(value: &str) -> Result<Vec<u16>, PlatformError> {
    encode_wide(OsStr::new(value))
}

/// Attaches a Windows GUI-subsystem process to its parent terminal console when
/// launched interactively from a shell without redirected standard handles.
///
/// No-op when already attached to a console, when stderr/stdout are redirected,
/// or when launched from Explorer without a parent console.
pub fn attach_parent_console_if_needed() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Console::{
            ATTACH_PARENT_PROCESS, AttachConsole, GetConsoleWindow, GetStdHandle, STD_ERROR_HANDLE,
            STD_OUTPUT_HANDLE,
        };

        // SAFETY: Read-only Win32 queries against the current process console/std handles.
        unsafe {
            if !GetConsoleWindow().is_null() {
                return true;
            }
            let stderr = GetStdHandle(STD_ERROR_HANDLE);
            let stdout = GetStdHandle(STD_OUTPUT_HANDLE);
            let has_std_pipe = (!stderr.is_null() && stderr != INVALID_HANDLE_VALUE)
                || (!stdout.is_null() && stdout != INVALID_HANDLE_VALUE);
            if has_std_pipe {
                return true;
            }
            AttachConsole(ATTACH_PARENT_PROCESS) != 0
        }
    }
    #[cfg(not(windows))]
    {
        true
    }
}
