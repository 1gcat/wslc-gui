use thiserror::Error;
use wslc_driver::DriverError;

/// Shared domain error type for `wslc-core` stores, Compose orchestration,
/// platform bridges, and the self-updater.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error(transparent)]
    Driver(#[from] DriverError),

    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),

    #[error("config error: {0}")]
    Config(String),

    #[error("yaml error: {0}")]
    Yaml(String),

    #[error("json error: {0}")]
    Json(String),

    #[error("parse error: {0}")]
    Parse(String),

    #[error("unsafe host path `{path}`: {reason}")]
    UnsafeHostPath { path: String, reason: String },

    #[error("compose error: {0}")]
    Compose(String),

    #[error("updater error: {0}")]
    Updater(String),

    #[error("platform error: {0}")]
    Platform(String),
}
