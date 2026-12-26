use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::RwLock;
use wslc_core::{NotificationSettings, NotifyCategory};

/// Evaluates whether a toast notification should be displayed under current preferences.
#[must_use]
pub fn should_show_notification(
    settings: &NotificationSettings,
    muted: bool,
    category: NotifyCategory,
) -> bool {
    if muted || !settings.enabled {
        return false;
    }
    match category {
        NotifyCategory::Container => settings.container_events,
        NotifyCategory::Update => settings.update_available,
        NotifyCategory::Engine => settings.operation_errors,
        NotifyCategory::Image => true,
    }
}

/// Non-fatal wrapper around Windows toast notifications that respects master,
/// per-category, and tray mute settings.
pub struct WindowsToast {
    app_id: String,
    settings: RwLock<NotificationSettings>,
    muted: Arc<AtomicBool>,
}

impl WindowsToast {
    /// Creates a new toast dispatcher with its own mute flag.
    #[must_use]
    pub fn new(app_id: impl Into<String>, settings: NotificationSettings) -> Self {
        Self::with_muted(app_id, settings, Arc::new(AtomicBool::new(false)))
    }

    /// Creates a new toast dispatcher sharing a mute flag with [`crate::TrayController`].
    #[must_use]
    pub fn with_muted(
        app_id: impl Into<String>,
        settings: NotificationSettings,
        muted: Arc<AtomicBool>,
    ) -> Self {
        Self {
            app_id: app_id.into(),
            settings: RwLock::new(settings),
            muted,
        }
    }

    /// Returns the shared mute flag so tray UI toggles stay synchronized.
    #[must_use]
    pub fn muted_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.muted)
    }

    /// Replaces the active notification settings.
    pub fn update_settings(&self, settings: NotificationSettings) {
        *self.settings.write() = settings;
    }

    /// Updates the tray-level mute override.
    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Release);
    }

    /// Returns `true` when tray-level mute is active.
    #[must_use]
    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Acquire)
    }

    /// Displays a toast if permitted by settings and mute state.
    ///
    /// Failures in unpackaged or headless environments (missing AUMID registration)
    /// are logged as warnings instead of propagating errors or panicking.
    pub fn notify(&self, category: NotifyCategory, title: &str, body: &str) {
        let allowed = {
            let settings = self.settings.read();
            should_show_notification(&settings, self.is_muted(), category)
        };
        if !allowed {
            return;
        }

        #[cfg(all(windows, feature = "toast"))]
        {
            use winrt_toast_reborn::{Toast, ToastManager};

            let manager = ToastManager::new(&self.app_id);
            let mut toast = Toast::new();
            toast.text1(title).text2(body);

            if let Err(err) = manager.show(&toast) {
                tracing::warn!(
                    app_id = %self.app_id,
                    ?category,
                    error = %err,
                    "failed to display Windows toast notification"
                );
            }
        }

        #[cfg(not(all(windows, feature = "toast")))]
        {
            tracing::debug!(
                app_id = %self.app_id,
                ?category,
                title,
                body,
                "toast notifications disabled or unavailable on this build target"
            );
        }
    }
}
