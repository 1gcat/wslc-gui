use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::Utc;
use directories::BaseDirs;

use crate::error::CoreError;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Resolved filesystem layout for `wslc-gui` persistence and the official
/// `wslc` CLI `settings.yaml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    root: PathBuf,
    wslc_settings_override: Option<PathBuf>,
}

impl AppPaths {
    /// Resolves the production application data directory.
    ///
    /// - Portable builds (`--features portable`): `<exe_dir>/data`
    /// - Standard builds: `%LOCALAPPDATA%\wslc-gui` (via `directories::BaseDirs`)
    #[must_use]
    pub fn resolve() -> Self {
        #[cfg(feature = "portable")]
        let root = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf))
            .map(|dir| dir.join("data"))
            .unwrap_or_else(|| PathBuf::from("data"));

        #[cfg(not(feature = "portable"))]
        let root = BaseDirs::new()
            .map(|dirs| dirs.data_local_dir().join("wslc-gui"))
            .unwrap_or_else(|| PathBuf::from("wslc-gui"));

        Self {
            root,
            wslc_settings_override: None,
        }
    }

    /// Creates an isolated path layout rooted at `root` for tests.
    ///
    /// `wslc_settings_yaml()` is also scoped inside `root/wslc/settings.yaml`
    /// so tests never touch the host user's real `settings.yaml`.
    #[must_use]
    pub fn for_root(root: PathBuf) -> Self {
        let wslc_settings = root.join("wslc").join("settings.yaml");
        Self {
            root,
            wslc_settings_override: Some(wslc_settings),
        }
    }

    /// Overrides the location of `wslc`'s `settings.yaml`.
    #[must_use]
    pub fn with_wslc_settings_yaml(mut self, path: PathBuf) -> Self {
        self.wslc_settings_override = Some(path);
        self
    }

    /// Root application data directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    #[must_use]
    pub fn config_file(&self) -> PathBuf {
        self.root.join("config.toml")
    }

    #[must_use]
    pub fn profiles_file(&self) -> PathBuf {
        self.root.join("profiles.json")
    }

    #[must_use]
    pub fn compose_file(&self) -> PathBuf {
        self.root.join("compose-projects.json")
    }

    #[must_use]
    pub fn registries_file(&self) -> PathBuf {
        self.root.join("registries.json")
    }

    #[must_use]
    pub fn activity_file(&self) -> PathBuf {
        self.root.join("activity.jsonl")
    }

    #[must_use]
    pub fn icons_dir(&self) -> PathBuf {
        self.root.join("icons")
    }

    #[must_use]
    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    #[must_use]
    pub fn wslc_settings_yaml(&self) -> PathBuf {
        if let Some(path) = &self.wslc_settings_override {
            return path.clone();
        }
        BaseDirs::new()
            .map(|dirs| dirs.data_local_dir().join("wslc").join("settings.yaml"))
            .unwrap_or_else(|| PathBuf::from("wslc").join("settings.yaml"))
    }
}

/// Atomically replaces `path` by writing a unique sibling temp file, flushing
/// it to disk, and renaming it over the target path.
pub(crate) fn atomic_write(path: &Path, contents: &[u8]) -> Result<(), CoreError> {
    let parent = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent)?;

    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_else(|| "file".into());
    let pid = std::process::id();
    let ts = Utc::now().timestamp_millis();

    let (tmp_path, mut file) = {
        let mut attempt = 0_u32;
        loop {
            let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let candidate = parent.join(format!(".{file_name}.{pid}.{ts}.{seq}.tmp"));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(file) => break (candidate, file),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists && attempt < 16 => {
                    attempt += 1;
                }
                Err(err) => return Err(CoreError::Io(err)),
            }
        }
    };

    let write_result = file.write_all(contents).and_then(|()| file.sync_all());
    drop(file);

    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(CoreError::Io(err));
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(CoreError::Io(err));
    }

    Ok(())
}

pub(crate) fn atomic_write_str(path: &Path, contents: &str) -> Result<(), CoreError> {
    atomic_write(path, contents.as_bytes())
}
