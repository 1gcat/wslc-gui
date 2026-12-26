//! Hardened streaming installer download with exact size + SHA-256 verification,
//! verified cache reuse, stale artifact cleanup, throttling, and cancellation.

use std::fmt::Write as _;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use futures_util::StreamExt as _;
use sha2::{Digest as _, Sha256};
use thiserror::Error;
use tokio::io::AsyncWriteExt as _;
use tokio_util::sync::CancellationToken;
use tracing::warn;

use super::InstallerAsset;

/// Timeout for establishing the HTTP connection and receiving response headers.
const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Per-chunk idle timeout while streaming the installer payload.
const DOWNLOAD_CHUNK_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// Minimum interval between progress callback invocations.
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(150);

/// Snapshot emitted during streaming installer downloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadProgress {
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
}

/// Errors returned by [`download_verified_installer`].
#[derive(Debug, Error)]
pub enum DownloadError {
    #[error("download cancelled")]
    Cancelled,
    #[error("network download failed: {0}")]
    Network(String),
    #[error("download server returned HTTP {0}")]
    HttpStatus(u16),
    #[error("temporary file I/O failed: {0}")]
    Io(String),
    #[error("installer size mismatch (expected {expected} bytes, got {actual} bytes)")]
    SizeMismatch { expected: u64, actual: u64 },
    #[error("installer SHA-256 mismatch (expected {expected}, got {actual})")]
    HashMismatch { expected: String, actual: String },
}

/// Returns the default temporary download directory (`%TEMP%\wslc-gui-updates`).
#[must_use]
pub fn default_update_dir() -> PathBuf {
    std::env::temp_dir().join("wslc-gui-updates")
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn is_safe_filename(name: &str) -> bool {
    !name.is_empty()
        && !name.contains(['/', '\\'])
        && name != "."
        && name != ".."
        && !name.contains("..")
}

/// Removes stale `.exe`, `.part`, and `.sig` files while keeping `keep_filename`
/// and leaving subdirectories untouched.
fn cleanup_stale_update_files(update_dir: &Path, keep_filename: &str) {
    let Ok(entries) = std::fs::read_dir(update_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str == keep_filename {
            continue;
        }
        let is_managed_artifact =
            name_str.ends_with(".exe") || name_str.ends_with(".part") || name_str.ends_with(".sig");
        if is_managed_artifact
            && let Err(err) = std::fs::remove_file(entry.path())
            && err.kind() != std::io::ErrorKind::NotFound
        {
            warn!(
                path = %entry.path().display(),
                error = %err,
                "failed to remove stale update artifact"
            );
        }
    }
}

/// Returns `true` only if `path` exists as a regular file whose exact byte length
/// and streaming SHA-256 digest match the manifest metadata.
fn verify_existing_file_sync(path: &Path, expected_size: u64, expected_sha256: &str) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() || metadata.len() != expected_size {
        return false;
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; 64 * 1024];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => hasher.update(&buf[..n]),
            Err(_) => return false,
        }
    }
    let actual = encode_hex_lower(hasher.finalize().as_slice());
    actual.eq_ignore_ascii_case(expected_sha256)
}

async fn remove_part_best_effort(part_path: &Path) {
    if let Err(err) = tokio::fs::remove_file(part_path).await
        && err.kind() != std::io::ErrorKind::NotFound
    {
        warn!(
            path = %part_path.display(),
            error = %err,
            "failed to remove temporary download part file"
        );
    }
}

/// Streams an installer into `<update_dir>/<name>.part`, enforces exact byte count
/// and SHA-256 digest, reuses a verified cached file with zero HTTP requests, cleans
/// stale artifacts, throttles progress callbacks to 150 ms, and atomically renames
/// into place only after verification succeeds.
pub async fn download_verified_installer<F>(
    client: &reqwest::Client,
    asset: &InstallerAsset,
    update_dir: &Path,
    cancel: CancellationToken,
    mut on_progress: F,
) -> Result<PathBuf, DownloadError>
where
    F: FnMut(DownloadProgress),
{
    if !is_safe_filename(&asset.name) {
        return Err(DownloadError::Io("invalid installer filename".to_owned()));
    }
    if asset.size == 0 {
        return Err(DownloadError::SizeMismatch {
            expected: 0,
            actual: 0,
        });
    }

    tokio::fs::create_dir_all(update_dir)
        .await
        .map_err(|err| DownloadError::Io(err.to_string()))?;

    let dir_for_cleanup = update_dir.to_path_buf();
    let keep_name = asset.name.clone();
    let _ = tokio::task::spawn_blocking(move || {
        cleanup_stale_update_files(&dir_for_cleanup, &keep_name);
    })
    .await;

    let final_path = update_dir.join(&asset.name);
    let path_for_verify = final_path.clone();
    let expected_size = asset.size;
    let expected_sha256 = asset.sha256.clone();
    let cache_valid = tokio::task::spawn_blocking(move || {
        verify_existing_file_sync(&path_for_verify, expected_size, &expected_sha256)
    })
    .await
    .unwrap_or(false);
    if cache_valid {
        on_progress(DownloadProgress {
            downloaded_bytes: asset.size,
            total_bytes: Some(asset.size),
        });
        return Ok(final_path);
    }

    if cancel.is_cancelled() {
        return Err(DownloadError::Cancelled);
    }

    let user_agent = format!("wslc-gui/{}", env!("CARGO_PKG_VERSION"));
    let request_fut = client
        .get(&asset.download_url)
        .header(reqwest::header::USER_AGENT, user_agent)
        .send();

    let response = tokio::select! {
        _ = cancel.cancelled() => return Err(DownloadError::Cancelled),
        result = tokio::time::timeout(DOWNLOAD_CONNECT_TIMEOUT, request_fut) => {
            match result {
                Ok(Ok(resp)) => resp,
                Ok(Err(err)) => return Err(DownloadError::Network(err.to_string())),
                Err(_) => return Err(DownloadError::Network("connection timed out".to_owned())),
            }
        }
    };

    let status = response.status();
    if !status.is_success() {
        return Err(DownloadError::HttpStatus(status.as_u16()));
    }
    if let Some(len) = response.content_length()
        && len > asset.size
    {
        return Err(DownloadError::SizeMismatch {
            expected: asset.size,
            actual: len,
        });
    }

    let part_path = update_dir.join(format!("{}.part", asset.name));
    remove_part_best_effort(&part_path).await;
    let mut part_file = tokio::fs::File::create(&part_path)
        .await
        .map_err(|err| DownloadError::Io(err.to_string()))?;

    let total_bytes = Some(asset.size);
    let mut stream = response.bytes_stream();
    let mut hasher = Sha256::new();
    let mut downloaded_bytes: u64 = 0;
    let mut last_emit: Option<Instant> = None;

    loop {
        let next_chunk = tokio::select! {
            _ = cancel.cancelled() => {
                drop(part_file);
                remove_part_best_effort(&part_path).await;
                return Err(DownloadError::Cancelled);
            }
            chunk = tokio::time::timeout(DOWNLOAD_CHUNK_IDLE_TIMEOUT, stream.next()) => chunk,
        };

        let chunk_item = match next_chunk {
            Ok(Some(Ok(bytes))) => bytes,
            Ok(Some(Err(err))) => {
                drop(part_file);
                remove_part_best_effort(&part_path).await;
                return Err(DownloadError::Network(err.to_string()));
            }
            Ok(None) => break,
            Err(_) => {
                drop(part_file);
                remove_part_best_effort(&part_path).await;
                return Err(DownloadError::Network(
                    "download stream read timed out".to_owned(),
                ));
            }
        };

        downloaded_bytes = downloaded_bytes.saturating_add(chunk_item.len() as u64);
        if downloaded_bytes > asset.size {
            drop(part_file);
            remove_part_best_effort(&part_path).await;
            return Err(DownloadError::SizeMismatch {
                expected: asset.size,
                actual: downloaded_bytes,
            });
        }

        if let Err(err) = part_file.write_all(&chunk_item).await {
            drop(part_file);
            remove_part_best_effort(&part_path).await;
            return Err(DownloadError::Io(err.to_string()));
        }
        hasher.update(&chunk_item);

        if last_emit.is_none_or(|t| t.elapsed() >= PROGRESS_EMIT_INTERVAL) {
            last_emit = Some(Instant::now());
            on_progress(DownloadProgress {
                downloaded_bytes,
                total_bytes,
            });
        }
    }

    if let Err(err) = part_file.flush().await {
        drop(part_file);
        remove_part_best_effort(&part_path).await;
        return Err(DownloadError::Io(err.to_string()));
    }
    drop(part_file);

    if downloaded_bytes != asset.size {
        remove_part_best_effort(&part_path).await;
        return Err(DownloadError::SizeMismatch {
            expected: asset.size,
            actual: downloaded_bytes,
        });
    }

    let actual_sha256 = encode_hex_lower(hasher.finalize().as_slice());
    if !actual_sha256.eq_ignore_ascii_case(&asset.sha256) {
        remove_part_best_effort(&part_path).await;
        return Err(DownloadError::HashMismatch {
            expected: asset.sha256.clone(),
            actual: actual_sha256,
        });
    }

    on_progress(DownloadProgress {
        downloaded_bytes,
        total_bytes,
    });

    if let Err(first_err) = tokio::fs::rename(&part_path, &final_path).await {
        if let Err(rm_err) = tokio::fs::remove_file(&final_path).await
            && rm_err.kind() != std::io::ErrorKind::NotFound
        {
            remove_part_best_effort(&part_path).await;
            return Err(DownloadError::Io(first_err.to_string()));
        }
        if let Err(err) = tokio::fs::rename(&part_path, &final_path).await {
            remove_part_best_effort(&part_path).await;
            return Err(DownloadError::Io(err.to_string()));
        }
    }

    Ok(final_path)
}
