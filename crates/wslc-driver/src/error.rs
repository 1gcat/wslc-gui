use thiserror::Error;

/// Errors produced by `wslc` CLI execution, tolerant JSON decoding,
/// capability probing, and `wslc-remote` safety checks.
#[derive(Debug, Error)]
pub enum DriverError {
    #[error("resource not found")]
    NotFound,

    #[error("command timed out")]
    Timeout,

    #[error("command `{cmd}` exited with code {code:?}: {stderr}")]
    NonZeroExit {
        cmd: String,
        code: Option<i32>,
        stderr: String,
    },

    #[error("command emitted an interactive confirmation prompt and was blocked")]
    ConfirmationPromptBlocked,

    #[error("failed to parse wslc output")]
    ParseError,

    #[error("unsupported wslc capability: {0}")]
    UnsupportedCapability(&'static str),

    #[error("unsafe operation on wslc-remote volume `{volume}`: {reason}")]
    UnsafeRemoteVolumeOp { volume: String, reason: String },

    #[error("wslc-remote probe failed: {0}")]
    RemoteProbeFailed(String),

    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}
