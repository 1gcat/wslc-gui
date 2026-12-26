use thiserror::Error;
use wslc_core::CoreError;

/// Error type returned by `wslc-platform` Win32 and desktop-shell operations.
#[derive(Debug, Error)]
pub enum PlatformError {
    #[error("Win32 `{operation}` failed (code {code})")]
    Win32 { operation: &'static str, code: u32 },

    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),

    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    #[error("invalid url: {0}")]
    InvalidUrl(String),

    #[error("tray error: {0}")]
    Tray(String),

    #[error("toast error: {0}")]
    Toast(String),

    #[error("unsupported platform capability: {0}")]
    Unsupported(&'static str),
}

impl PlatformError {
    /// Captures `GetLastError()` for a failed Win32 call.
    #[cfg(windows)]
    #[must_use]
    pub fn last_win32(operation: &'static str) -> Self {
        // SAFETY: `GetLastError` has no preconditions and reads thread-local error state.
        let code = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        Self::Win32 { operation, code }
    }
}

impl From<PlatformError> for CoreError {
    fn from(err: PlatformError) -> Self {
        Self::Platform(err.to_string())
    }
}
