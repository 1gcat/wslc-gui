//! Windows platform integration: process Job Object, single-instance guard,
//! notification-area tray icon, toast notifications, host memory queries, and
//! installer handoff.

pub mod error;
pub mod installer;
pub mod job;
pub mod memory;
pub mod single_instance;
pub mod toast;
pub mod tray;
pub mod tray_theme;
mod win32;

use std::path::Path;
use std::sync::Arc;

use wslc_core::{CoreError, NotifyCategory, PlatformHost};

pub use error::PlatformError;
pub use installer::{launch_installer, validate_installer_path};
pub use job::ChildProcessJob;
pub use memory::host_total_memory_bytes;
pub use single_instance::{SingleInstanceGuard, SingleInstanceOutcome};
pub use toast::{WindowsToast, should_show_notification};
pub use tray::{TrayAction, TrayController, TrayHandle, TrayLabels, tray_icon_rgba_for_health};
pub use tray_theme::{
    PreferredAppMode, apply_tray_menu_theme, is_immersive_color_set_name,
    preferred_app_mode_for_theme, resolve_menu_dark_mode,
};
pub use win32::attach_parent_console_if_needed;

/// Validates that `url` uses `http://` or `https://`, contains a non-empty authority,
/// and has no whitespace, control characters, or NULs.
pub fn validate_http_url(url: &str) -> Result<(), PlatformError> {
    if url.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return Err(PlatformError::InvalidUrl(
            "URL must not contain whitespace or control characters".to_owned(),
        ));
    }

    let rest = if let Some(stripped) = strip_ascii_prefix_ignore_case(url, "https://") {
        stripped
    } else if let Some(stripped) = strip_ascii_prefix_ignore_case(url, "http://") {
        stripped
    } else {
        return Err(PlatformError::InvalidUrl(
            "only http:// and https:// URLs are allowed".to_owned(),
        ));
    };

    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return Err(PlatformError::InvalidUrl(
            "URL must include a non-empty host".to_owned(),
        ));
    }
    Ok(())
}

fn strip_ascii_prefix_ignore_case<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    let head = value.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        value.get(prefix.len()..)
    } else {
        None
    }
}

/// Concrete [`PlatformHost`] implementation backed by Win32 services, tray handle,
/// toast notifications, and `open`.
pub struct WindowsPlatformHost {
    tray: Option<TrayHandle>,
    toast: Arc<WindowsToast>,
    on_exit_requested: Arc<dyn Fn() + Send + Sync>,
}

impl WindowsPlatformHost {
    /// Creates a new [`WindowsPlatformHost`] wired to an optional [`TrayHandle`],
    /// a [`WindowsToast`] dispatcher, and a graceful-exit callback used after
    /// launching an update installer.
    #[must_use]
    pub fn new(
        tray: Option<TrayHandle>,
        toast: Arc<WindowsToast>,
        on_exit_requested: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self {
            tray,
            toast,
            on_exit_requested,
        }
    }
}

impl PlatformHost for WindowsPlatformHost {
    fn notify_toast(&self, category: NotifyCategory, title: &str, body: &str) {
        self.toast.notify(category, title, body);
    }

    fn open_url(&self, url: &str) -> Result<(), CoreError> {
        validate_http_url(url)?;
        open::that_detached(url).map_err(|err| CoreError::Platform(err.to_string()))
    }

    fn open_path(&self, path: &Path) -> Result<(), CoreError> {
        if !path.exists() {
            return Err(CoreError::Platform(format!(
                "path does not exist: {}",
                path.display()
            )));
        }
        open::that_detached(path).map_err(|err| CoreError::Platform(err.to_string()))
    }

    fn host_total_memory_bytes(&self) -> Option<u64> {
        host_total_memory_bytes()
    }

    fn tray_set_update_available(&self, version: Option<&str>) {
        if let Some(tray) = &self.tray {
            tray.set_update_available(version);
        }
    }

    fn launch_installer_and_exit(&self, installer_path: &Path) -> Result<(), CoreError> {
        launch_installer(installer_path)?;
        (self.on_exit_requested)();
        Ok(())
    }
}
