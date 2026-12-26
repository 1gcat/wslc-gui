use std::fs;
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use wslc_driver::RemoteMode;

use crate::error::CoreError;
use crate::paths::{AppPaths, atomic_write_str};

/// UI color theme preference.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

/// UI localization preference.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LanguageMode {
    #[default]
    #[serde(rename = "system")]
    System,
    #[serde(rename = "en-US", alias = "en-us", alias = "en_us")]
    EnUs,
    #[serde(rename = "zh-CN", alias = "zh-cn", alias = "zh_cn")]
    ZhCn,
}

/// Desktop toast notification preferences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationSettings {
    pub enabled: bool,
    pub container_events: bool,
    pub update_available: bool,
    pub operation_errors: bool,
}

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            container_events: true,
            update_available: true,
            operation_errors: true,
        }
    }
}

/// Persistent user configuration stored in `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub theme: ThemeMode,
    pub language: LanguageMode,
    pub wslc_path: Option<PathBuf>,
    pub remote_mode: RemoteMode,
    pub registry_mirror: Option<String>,
    pub check_update_on_startup: bool,
    pub close_to_tray: bool,
    pub start_minimized: bool,
    pub tray_mini_panel: bool,
    pub notifications: NotificationSettings,
    pub favicon_enabled: bool,
    pub auto_refresh_secs: u64,
    pub compact_density: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            theme: ThemeMode::System,
            language: LanguageMode::System,
            wslc_path: None,
            remote_mode: RemoteMode::Auto,
            registry_mirror: None,
            check_update_on_startup: true,
            close_to_tray: true,
            start_minimized: false,
            tray_mini_panel: true,
            notifications: NotificationSettings::default(),
            favicon_enabled: false,
            auto_refresh_secs: 5,
            compact_density: false,
        }
    }
}

/// Result of loading `config.toml`, including any backup path created when a
/// corrupt config file was preserved before falling back to defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigLoadOutcome {
    pub config: AppConfig,
    pub recovered_corrupt_backup: Option<PathBuf>,
}

/// Atomic TOML persistence store for [`AppConfig`] with non-destructive
/// corrupt-file recovery.
#[derive(Debug, Clone)]
pub struct ConfigStore {
    path: PathBuf,
}

impl ConfigStore {
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    #[must_use]
    pub fn from_paths(paths: &AppPaths) -> Self {
        Self::new(paths.config_file())
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Loads `config.toml`, returning defaults when absent.
    ///
    /// If the existing file contains invalid UTF-8 or malformed TOML, the raw
    /// original bytes are preserved at `config.toml.corrupt.<timestamp>` and
    /// defaults are returned without silently destroying user edits.
    #[must_use]
    pub fn load(&self) -> ConfigLoadOutcome {
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return ConfigLoadOutcome {
                    config: AppConfig::default(),
                    recovered_corrupt_backup: None,
                };
            }
            Err(err) => {
                tracing::warn!(
                    path = %self.path.display(),
                    error = %err,
                    "failed to read config.toml; falling back to defaults"
                );
                return ConfigLoadOutcome {
                    config: AppConfig::default(),
                    recovered_corrupt_backup: None,
                };
            }
        };

        let parse_result = std::str::from_utf8(&bytes)
            .map_err(|err| err.to_string())
            .and_then(|text| toml::from_str::<AppConfig>(text).map_err(|err| err.to_string()));

        match parse_result {
            Ok(config) => ConfigLoadOutcome {
                config,
                recovered_corrupt_backup: None,
            },
            Err(reason) => {
                let backup = self.preserve_corrupt_file();
                tracing::warn!(
                    path = %self.path.display(),
                    backup = ?backup,
                    error = %reason,
                    "corrupt config.toml detected; preserved backup and loaded defaults"
                );
                ConfigLoadOutcome {
                    config: AppConfig::default(),
                    recovered_corrupt_backup: backup,
                }
            }
        }
    }

    /// Atomically saves `cfg` as pretty-printed TOML.
    pub fn save(&self, cfg: &AppConfig) -> Result<(), CoreError> {
        let rendered =
            toml::to_string_pretty(cfg).map_err(|err| CoreError::Config(err.to_string()))?;
        atomic_write_str(&self.path, &rendered)
    }

    fn preserve_corrupt_file(&self) -> Option<PathBuf> {
        let backup_path = next_corrupt_backup_path(&self.path);
        match fs::rename(&self.path, &backup_path) {
            Ok(()) => Some(backup_path),
            Err(rename_err) => {
                tracing::warn!(
                    path = %self.path.display(),
                    backup = %backup_path.display(),
                    error = %rename_err,
                    "failed to rename corrupt config.toml; attempting copy fallback"
                );
                match fs::copy(&self.path, &backup_path) {
                    Ok(_) => Some(backup_path),
                    Err(copy_err) => {
                        tracing::warn!(
                            path = %self.path.display(),
                            backup = %backup_path.display(),
                            error = %copy_err,
                            "failed to back up corrupt config.toml"
                        );
                        None
                    }
                }
            }
        }
    }
}

fn next_corrupt_backup_path(config_path: &Path) -> PathBuf {
    let parent = config_path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = config_path
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_else(|| "config.toml".into());
    let timestamp = Utc::now().format("%Y%m%dT%H%M%S%.3fZ");
    let base = parent.join(format!("{file_name}.corrupt.{timestamp}"));
    if !base.exists() {
        return base;
    }

    let mut suffix = 1_u32;
    loop {
        let candidate = parent.join(format!("{file_name}.corrupt.{timestamp}.{suffix}"));
        if !candidate.exists() {
            return candidate;
        }
        suffix += 1;
    }
}
