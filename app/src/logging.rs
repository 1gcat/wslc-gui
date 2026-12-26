use std::fs;
use std::io::IsTerminal;
use std::path::Path;

use anyhow::Context;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::time::LocalTime;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// Keeps the non-blocking daily rolling log writer alive for the process lifetime.
pub struct LoggingGuard {
    _file_guard: WorkerGuard,
}

/// Initializes structured tracing with `RUST_LOG` filtering, local RFC-3339
/// timestamps, console (`stderr`) output, and daily rotating non-blocking log
/// files under `logs_dir`.
pub fn init_logging(logs_dir: &Path) -> anyhow::Result<LoggingGuard> {
    wslc_platform::attach_parent_console_if_needed();

    fs::create_dir_all(logs_dir)
        .with_context(|| format!("failed to create logs directory {}", logs_dir.display()))?;

    let appender = rolling::daily(logs_dir, "wslc-gui.log");
    let (file_writer, file_guard) = tracing_appender::non_blocking(appender);

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new("info,wslc_gui=info,wslc_core=info,wslc_driver=info,wslc_platform=info")
    });

    let file_layer = tracing_subscriber::fmt::layer()
        .with_timer(LocalTime::rfc_3339())
        .with_ansi(false)
        .with_writer(file_writer);

    let console_layer = tracing_subscriber::fmt::layer()
        .with_timer(LocalTime::rfc_3339())
        .with_ansi(std::io::stderr().is_terminal())
        .with_writer(std::io::stderr);

    // Use `try_init` so repeated calls in tests do not panic.
    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(file_layer)
        .with(console_layer)
        .try_init();

    Ok(LoggingGuard {
        _file_guard: file_guard,
    })
}
