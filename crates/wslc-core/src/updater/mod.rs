//! `Hare`-style static `latest.json` self-updater with strict HTTPS validation,
//! SHA-256 verified streaming download, and tray/toast coordination.

pub mod download;
pub mod manifest;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::{Mutex, RwLock};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::host::{NotifyCategory, PlatformHost, UiNotifier};

pub use self::download::{
    DownloadError, DownloadProgress, default_update_dir, download_verified_installer,
};
pub use self::manifest::{
    DEFAULT_MANIFEST_URL, MANIFEST_SCHEMA_VERSION, ManifestAsset, ManifestCheckOutcome,
    UpdateManifest, evaluate_manifest, expected_windows_installer_name, fetch_latest_manifest,
    normalize_sha256_hex, trim_release_notes,
};
use self::manifest::{evaluate_manifest_with_url_policy, fetch_latest_manifest_with_url_policy};

/// Distribution flavor derived strictly at compile time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallKind {
    /// Default Windows Inno Setup installer supporting in-app download and handoff.
    WindowsInstaller,
    /// Portable archive build (`--features portable`); manual browser download only.
    WindowsPortable,
}

impl InstallKind {
    /// Returns the compile-time distribution flavor for the running binary.
    #[must_use]
    pub fn current() -> Self {
        #[cfg(feature = "portable")]
        {
            Self::WindowsPortable
        }
        #[cfg(not(feature = "portable"))]
        {
            Self::WindowsInstaller
        }
    }

    /// Returns `true` only when in-app download and installer handoff are supported.
    #[must_use]
    pub fn supports_auto_install(self) -> bool {
        matches!(self, Self::WindowsInstaller)
    }

    /// Returns `true` for portable builds.
    #[must_use]
    pub fn is_portable(self) -> bool {
        matches!(self, Self::WindowsPortable)
    }

    /// Returns the asset lookup key in `latest.json` for the given normalized architecture.
    #[must_use]
    pub fn asset_key(self, arch: &str) -> String {
        match self {
            Self::WindowsInstaller => format!("windows-{arch}-installer"),
            Self::WindowsPortable => format!("windows-{arch}-portable"),
        }
    }
}

/// Maps the compile-time CPU architecture to the manifest asset label (`x64` / `arm64`).
#[must_use]
pub fn current_arch_label() -> Option<&'static str> {
    match std::env::consts::ARCH {
        "x86_64" => Some("x64"),
        "aarch64" => Some("arm64"),
        _ => None,
    }
}

/// Validated Windows installer asset metadata from `latest.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallerAsset {
    pub name: String,
    pub download_url: String,
    pub size: u64,
    pub sha256: String,
}

/// Metadata describing a newer stable release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: String,
    pub tag_name: String,
    pub release_url: String,
    pub published_at: Option<String>,
    pub notes: String,
    pub installer_asset: Option<InstallerAsset>,
}

/// Stage where an update attempt failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateFailureStage {
    Check,
    Download,
    Install,
}

/// Authoritative state machine owned by [`UpdateManager`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum UpdateState {
    #[default]
    Idle,
    Checking,
    UpToDate {
        checked_at_ms: u64,
    },
    Available(ReleaseInfo),
    Downloading {
        release: ReleaseInfo,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    },
    Installing {
        release: ReleaseInfo,
    },
    Failed {
        stage: UpdateFailureStage,
        message: String,
        release: Option<ReleaseInfo>,
    },
}

/// Trigger source governing failure fallback and toast notification behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckTrigger {
    /// Background check shortly after launch: notifies on available update; silently reverts to `Idle` on error.
    Startup,
    /// Explicit user check: no toast on available update; transitions to `Failed { stage: Check }` on error.
    Manual,
}

/// Coordinates manifest checks, SHA-256 verified downloads, cancellation, and installer handoff.
pub struct UpdateManager {
    current_version: String,
    install_kind: InstallKind,
    arch_label: Option<&'static str>,
    manifest_urls: Vec<String>,
    update_dir: PathBuf,
    allow_loopback_http: bool,
    client: reqwest::Client,
    state: RwLock<UpdateState>,
    download_cancel: Mutex<Option<CancellationToken>>,
}

impl Default for UpdateManager {
    fn default() -> Self {
        Self::new()
    }
}

impl UpdateManager {
    /// Creates a production updater configured with an HTTPS-only `reqwest::Client`.
    #[must_use]
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .https_only(true)
            .build()
            .expect("build https-only reqwest client");
        Self {
            current_version: env!("CARGO_PKG_VERSION").to_owned(),
            install_kind: InstallKind::current(),
            arch_label: current_arch_label(),
            manifest_urls: vec![DEFAULT_MANIFEST_URL.to_owned()],
            update_dir: default_update_dir(),
            allow_loopback_http: false,
            client,
            state: RwLock::new(UpdateState::Idle),
            download_cancel: Mutex::new(None),
        }
    }

    /// Creates an updater seeded with a specific [`InstallKind`] and initial [`UpdateState`]
    /// (useful for deterministic UI tests).
    #[must_use]
    pub fn with_initial_state(install_kind: InstallKind, initial_state: UpdateState) -> Self {
        Self {
            install_kind,
            state: RwLock::new(initial_state),
            ..Self::new()
        }
    }

    /// Test constructor permitting loopback HTTP (`127.0.0.1`, `localhost`, `[::1]`) stubs.
    /// Production callers must use [`UpdateManager::new`].
    #[doc(hidden)]
    #[must_use]
    pub fn new_for_test(
        current_version: &str,
        install_kind: InstallKind,
        arch_label: Option<&'static str>,
        manifest_urls: Vec<String>,
        update_dir: PathBuf,
    ) -> Self {
        Self {
            current_version: current_version.to_owned(),
            install_kind,
            arch_label,
            manifest_urls,
            update_dir,
            allow_loopback_http: true,
            client: reqwest::Client::new(),
            state: RwLock::new(UpdateState::Idle),
            download_cancel: Mutex::new(None),
        }
    }

    /// Returns a cloned snapshot of the current [`UpdateState`].
    #[must_use]
    pub fn snapshot(&self) -> UpdateState {
        self.state.read().clone()
    }

    /// Returns the configured [`InstallKind`].
    #[must_use]
    pub fn install_kind(&self) -> InstallKind {
        self.install_kind
    }

    /// Returns `true` when an update has been detected and has not yet completed.
    #[must_use]
    pub fn has_available_update(&self) -> bool {
        matches!(
            *self.state.read(),
            UpdateState::Available(_)
                | UpdateState::Downloading { .. }
                | UpdateState::Installing { .. }
                | UpdateState::Failed {
                    release: Some(_),
                    ..
                }
        )
    }

    /// Starts an asynchronous update check. Re-entrant calls while checking,
    /// downloading, or installing (and startup checks past `Idle`) are ignored.
    pub fn check_for_updates(
        self: &Arc<Self>,
        trigger: CheckTrigger,
        host: Arc<dyn PlatformHost>,
        ui: Arc<dyn UiNotifier>,
    ) {
        {
            let mut guard = self.state.write();
            if trigger == CheckTrigger::Startup && !matches!(*guard, UpdateState::Idle) {
                return;
            }
            if matches!(
                *guard,
                UpdateState::Checking
                    | UpdateState::Downloading { .. }
                    | UpdateState::Installing { .. }
            ) {
                return;
            }
            *guard = UpdateState::Checking;
        }
        ui.wake();

        let manager = self.clone();
        tokio::spawn(async move {
            let fetch_result = fetch_latest_manifest_with_url_policy(
                &manager.client,
                &manager.manifest_urls,
                &manager.current_version,
                manager.allow_loopback_http,
            )
            .await
            .and_then(|manifest| {
                evaluate_manifest_with_url_policy(
                    &manifest,
                    &manager.current_version,
                    manager.install_kind,
                    manager.arch_label,
                    manager.allow_loopback_http,
                )
            });

            match fetch_result {
                Ok(ManifestCheckOutcome::UpToDate) => {
                    *manager.state.write() = UpdateState::UpToDate {
                        checked_at_ms: unix_now_ms(),
                    };
                    host.tray_set_update_available(None);
                    ui.wake();
                    info!(current = %manager.current_version, "update check complete: up to date");
                }
                Ok(ManifestCheckOutcome::Available(release)) => {
                    let version = release.version.clone();
                    *manager.state.write() = UpdateState::Available(release);
                    host.tray_set_update_available(Some(&version));
                    ui.wake();
                    info!(
                        current = %manager.current_version,
                        latest = %version,
                        kind = ?manager.install_kind,
                        "update check found newer release"
                    );
                    if trigger == CheckTrigger::Startup {
                        let title = format!("Update available (v{version})");
                        let body = format!("wslc-gui v{version} is ready to download.");
                        host.notify_toast(NotifyCategory::Update, &title, &body);
                    }
                }
                Err(error) => {
                    warn!(trigger = ?trigger, error = %error, "update check failed");
                    match trigger {
                        CheckTrigger::Startup => {
                            *manager.state.write() = UpdateState::Idle;
                        }
                        CheckTrigger::Manual => {
                            *manager.state.write() = UpdateState::Failed {
                                stage: UpdateFailureStage::Check,
                                message: error,
                                release: None,
                            };
                            host.tray_set_update_available(None);
                        }
                    }
                    ui.wake();
                }
            }
        });
    }

    /// Starts streaming download, SHA-256 verification, and installer handoff.
    /// No-op for portable builds or states without a validated [`InstallerAsset`].
    pub fn download_and_install(
        self: &Arc<Self>,
        host: Arc<dyn PlatformHost>,
        ui: Arc<dyn UiNotifier>,
    ) {
        if !self.install_kind.supports_auto_install() {
            return;
        }
        let (release, asset, cancel) = {
            let mut guard = self.state.write();
            let candidate = match &*guard {
                UpdateState::Available(release) => Some(release.clone()),
                UpdateState::Failed {
                    release: Some(release),
                    ..
                } => Some(release.clone()),
                _ => None,
            };
            let Some(release) = candidate else {
                return;
            };
            let Some(asset) = release.installer_asset.clone() else {
                return;
            };
            // Register cancel token while holding `state` write lock (order: state -> download_cancel)
            // so any observer seeing `Downloading` can always cancel immediately.
            let cancel = CancellationToken::new();
            *self.download_cancel.lock() = Some(cancel.clone());
            *guard = UpdateState::Downloading {
                release: release.clone(),
                downloaded_bytes: 0,
                total_bytes: Some(asset.size),
            };
            (release, asset, cancel)
        };
        ui.wake();

        let manager = self.clone();
        tokio::spawn(async move {
            let progress_manager = manager.clone();
            let progress_release = release.clone();
            let progress_ui = ui.clone();

            let download_result = download_verified_installer(
                &manager.client,
                &asset,
                &manager.update_dir,
                cancel.clone(),
                move |progress| {
                    *progress_manager.state.write() = UpdateState::Downloading {
                        release: progress_release.clone(),
                        downloaded_bytes: progress.downloaded_bytes,
                        total_bytes: progress.total_bytes,
                    };
                    progress_ui.wake();
                },
            )
            .await;

            let installer_path = match download_result {
                Ok(path) => {
                    // Atomically clear cancel token and decide Installing vs Available under
                    // consistent lock ordering (state -> download_cancel).
                    let mut state_guard = manager.state.write();
                    *manager.download_cancel.lock() = None;
                    if cancel.is_cancelled() {
                        *state_guard = UpdateState::Available(release.clone());
                        drop(state_guard);
                        info!(
                            version = %release.version,
                            "update download cancelled before installer launch"
                        );
                        ui.wake();
                        return;
                    }
                    *state_guard = UpdateState::Installing {
                        release: release.clone(),
                    };
                    path
                }
                Err(DownloadError::Cancelled) => {
                    *manager.download_cancel.lock() = None;
                    info!(version = %release.version, "update download cancelled by user");
                    *manager.state.write() = UpdateState::Available(release);
                    ui.wake();
                    return;
                }
                Err(err) => {
                    *manager.download_cancel.lock() = None;
                    warn!(version = %release.version, error = %err, "update download failed");
                    *manager.state.write() = UpdateState::Failed {
                        stage: UpdateFailureStage::Download,
                        message: err.to_string(),
                        release: Some(release),
                    };
                    ui.wake();
                    return;
                }
            };
            ui.wake();

            match host.launch_installer_and_exit(&installer_path) {
                Ok(()) => {
                    info!(
                        version = %release.version,
                        installer = %installer_path.display(),
                        "installer launched for handoff"
                    );
                }
                Err(err) => {
                    warn!(version = %release.version, error = %err, "failed to launch installer");
                    *manager.state.write() = UpdateState::Failed {
                        stage: UpdateFailureStage::Install,
                        message: err.to_string(),
                        release: Some(release),
                    };
                    ui.wake();
                }
            }
        });
    }

    /// Cancels an in-flight installer download, if any.
    pub fn cancel_download(&self) {
        if let Some(token) = self.download_cancel.lock().as_ref() {
            token.cancel();
        }
    }
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn prod_updater_enforces_https_only_client() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let updater = UpdateManager::new();
        assert!(!updater.allow_loopback_http);
        let url = format!("http://{addr}/latest.json");
        let err = updater
            .client
            .get(&url)
            .send()
            .await
            .expect_err("https-only production client must reject plain http");
        assert!(
            err.to_string().to_ascii_lowercase().contains("http"),
            "unexpected error: {err}"
        );
    }
}
