use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::CoreError;

/// Category for desktop toast notifications routed through [`PlatformHost`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NotifyCategory {
    Image,
    Container,
    Engine,
    Update,
}

/// Callback invoked by background services when UI-visible state changes.
pub trait UiNotifier: Send + Sync {
    fn wake(&self);
}

/// Platform integration boundary implemented by `wslc-platform` / `app` so
/// `wslc-core` remains free of GUI and Win32 dependencies.
pub trait PlatformHost: Send + Sync {
    fn notify_toast(&self, category: NotifyCategory, title: &str, body: &str);
    fn open_url(&self, url: &str) -> Result<(), CoreError>;
    fn open_path(&self, path: &Path) -> Result<(), CoreError>;
    fn host_total_memory_bytes(&self) -> Option<u64>;
    fn tray_set_update_available(&self, version: Option<&str>);
    fn launch_installer_and_exit(&self, installer_path: &Path) -> Result<(), CoreError>;
}

/// No-op [`UiNotifier`] for headless unit tests and background tasks.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopUiNotifier;

impl UiNotifier for NoopUiNotifier {
    fn wake(&self) {}
}

/// No-op [`PlatformHost`] for headless unit tests and CLI-free environments.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopPlatformHost;

impl PlatformHost for NoopPlatformHost {
    fn notify_toast(&self, _category: NotifyCategory, _title: &str, _body: &str) {}

    fn open_url(&self, _url: &str) -> Result<(), CoreError> {
        Ok(())
    }

    fn open_path(&self, _path: &Path) -> Result<(), CoreError> {
        Ok(())
    }

    fn host_total_memory_bytes(&self) -> Option<u64> {
        None
    }

    fn tray_set_update_available(&self, _version: Option<&str>) {}

    fn launch_installer_and_exit(&self, _installer_path: &Path) -> Result<(), CoreError> {
        Ok(())
    }
}
