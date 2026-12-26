use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::paths::{AppPaths, atomic_write_str};

/// Canonical host name for Docker Hub.
pub const DOCKER_HUB_HOST: &str = "docker.io";

/// Non-secret registry metadata persisted in `registries.json`.
///
/// Passwords and tokens are intentionally absent and must only ever be piped to
/// `wslc login --password-stdin`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryEntry {
    pub host: String,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_in: Option<bool>,
}

impl RegistryEntry {
    /// Returns `true` when this registry has an active authenticated session.
    ///
    /// Legacy entries persisted without `signed_in` infer authentication from a
    /// non-empty `username` for backward compatibility.
    #[must_use]
    pub fn is_signed_in(&self) -> bool {
        self.signed_in.unwrap_or_else(|| {
            self.username
                .as_deref()
                .is_some_and(|name| !name.trim().is_empty())
        })
    }
}

/// Atomic JSON store for [`RegistryEntry`] metadata (zero passwords).
#[derive(Debug, Clone)]
pub struct RegistryStore {
    path: PathBuf,
}

impl RegistryStore {
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    #[must_use]
    pub fn from_paths(paths: &AppPaths) -> Self {
        Self::new(paths.registries_file())
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Lists all configured registries, always guaranteeing that Docker Hub
    /// (`docker.io`) is present.
    pub fn list(&self) -> Result<Vec<RegistryEntry>, CoreError> {
        let mut entries = self.read_raw()?;
        let has_docker_hub = entries
            .iter()
            .any(|entry| entry.host.eq_ignore_ascii_case(DOCKER_HUB_HOST));

        if !has_docker_hub {
            let has_default = entries.iter().any(|entry| entry.is_default);
            entries.insert(
                0,
                RegistryEntry {
                    host: DOCKER_HUB_HOST.to_owned(),
                    username: None,
                    is_default: !has_default,
                    signed_in: Some(false),
                },
            );
        }

        Ok(entries)
    }

    /// Adds or updates registry host/username metadata (never passwords).
    pub fn add(&self, mut entry: RegistryEntry) -> Result<(), CoreError> {
        let host = normalize_registry_host(&entry.host)?;
        entry.host = host;
        entry.username = entry.username.and_then(|name| {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        });

        let mut entries = self.read_raw()?;
        if entry.is_default {
            for existing in &mut entries {
                existing.is_default = false;
            }
        }

        if let Some(existing) = entries
            .iter_mut()
            .find(|item| item.host.eq_ignore_ascii_case(&entry.host))
        {
            *existing = entry;
        } else {
            entries.push(entry);
        }

        self.write_all(&entries)
    }

    /// Removes stored metadata for `host`, returning `true` if a persisted
    /// entry was deleted. Removing `docker.io` clears any saved username while
    /// [`Self::list`] continues to surface the default anonymous entry.
    pub fn remove(&self, host: &str) -> Result<bool, CoreError> {
        let normalized = normalize_registry_host(host)?;
        let mut entries = self.read_raw()?;
        let before = entries.len();
        entries.retain(|item| !item.host.eq_ignore_ascii_case(&normalized));
        if entries.len() == before {
            return Ok(false);
        }
        self.write_all(&entries)?;
        Ok(true)
    }

    fn read_raw(&self) -> Result<Vec<RegistryEntry>, CoreError> {
        let raw = match fs::read_to_string(&self.path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(CoreError::Io(err)),
        };
        if raw.trim().is_empty() {
            return Ok(Vec::new());
        }
        serde_json::from_str(&raw).map_err(|err| CoreError::Json(err.to_string()))
    }

    fn write_all(&self, entries: &[RegistryEntry]) -> Result<(), CoreError> {
        let json = serde_json::to_string_pretty(entries)
            .map_err(|err| CoreError::Json(err.to_string()))?;
        atomic_write_str(&self.path, &json)
    }
}

fn normalize_registry_host(raw: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let cleaned = without_scheme.trim_matches('/').to_ascii_lowercase();
    if cleaned.is_empty() {
        return Err(CoreError::Parse(
            "registry host must not be empty".to_owned(),
        ));
    }
    Ok(cleaned)
}
