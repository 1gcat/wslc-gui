use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use wslc_driver::{
    CopyFilesOptions, DriverError, ExecCommandOptions, ListContainersOptions, ResourceKey,
    WslcDriver,
};

use crate::error::CoreError;

/// Maximum number of bytes returned by [`ContainerFilesService::preview_text_file`].
pub const MAX_PREVIEW_BYTES: usize = 64 * 1024;

const LIST_DIR_SCRIPT: &str = r#"
dir="${1:-/}"
[ -d "$dir" ] || exit 44
for entry in "$dir"/.[!.]* "$dir"/..?* "$dir"/*; do
  [ -e "$entry" ] || [ -L "$entry" ] || continue
  name="${entry##*/}"
  if [ -L "$entry" ]; then
    kind="l"
    size=""
  elif [ -d "$entry" ]; then
    kind="d"
    size=""
  elif [ -f "$entry" ]; then
    kind="f"
    size="$(stat -c %s "$entry" 2>/dev/null || wc -c < "$entry" 2>/dev/null || echo '')"
    size="$(printf '%s' "$size" | tr -d '[:space:]')"
  else
    kind="o"
    size=""
  fi
  printf '%s\t%s\t%s\n' "$kind" "$size" "$name"
done
"#;

const PREVIEW_FILE_SCRIPT: &str = r#"
p="$1"
[ -f "$p" ] || exit 44
head -c 65537 -- "$p" 2>/dev/null || dd if="$p" bs=1 count=65537 2>/dev/null
"#;

/// Reason why interactive directory browsing fell back to path-based transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnavailableReason {
    Stopped,
    NoShell,
}

/// Directory entry discovered inside a running container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size_bytes: Option<u64>,
}

/// Outcome of attempting to browse a container directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FilesBrowseResult {
    Entries(Vec<FileEntry>),
    PathTransferOnly(UnavailableReason),
}

/// Bounded UTF-8 text preview returned by [`ContainerFilesService::preview_text_file`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilePreview {
    pub content: String,
    pub truncated: bool,
    pub size_bytes: usize,
}

/// Safety validator for host file paths targeted by container downloads.
pub struct FileTransferGuard;

impl FileTransferGuard {
    /// Validates that `relative_name` stays strictly within `dest_dir` and does
    /// not traverse parent directories, use drive roots/UNC prefixes, target
    /// Windows reserved device names, contain illegal/control characters, end
    /// with a trailing dot/space, or traverse any existing host symlink/reparse point.
    pub fn validate_host_download_target(
        dest_dir: &Path,
        relative_name: &str,
    ) -> Result<PathBuf, CoreError> {
        let unsafe_err = |reason: String| CoreError::UnsafeHostPath {
            path: relative_name.to_owned(),
            reason,
        };

        if relative_name.trim().is_empty() {
            return Err(unsafe_err("path must not be empty".to_owned()));
        }

        if relative_name.chars().any(char::is_control) {
            return Err(unsafe_err("path contains control characters".to_owned()));
        }

        if relative_name.starts_with('/') || relative_name.starts_with('\\') {
            return Err(unsafe_err(
                "absolute or UNC paths are not allowed".to_owned(),
            ));
        }

        if has_windows_drive_prefix(relative_name) {
            return Err(unsafe_err(
                "drive-qualified paths are not allowed".to_owned(),
            ));
        }

        let rel_path = Path::new(relative_name);
        if rel_path.is_absolute()
            || rel_path
                .components()
                .any(|c| matches!(c, Component::Prefix(_) | Component::RootDir))
        {
            return Err(unsafe_err("path root or prefix is not allowed".to_owned()));
        }

        let mut target = dest_dir.to_path_buf();
        let mut segment_count = 0_usize;

        for segment in relative_name.split(['/', '\\']) {
            if segment.is_empty() {
                return Err(unsafe_err("empty path segment is not allowed".to_owned()));
            }
            if segment == "." || segment == ".." {
                return Err(unsafe_err(
                    "relative navigation segments are not allowed".to_owned(),
                ));
            }
            if segment.ends_with('.') || segment.ends_with(' ') {
                return Err(unsafe_err(
                    "trailing dots or spaces in path segments are not allowed".to_owned(),
                ));
            }
            if segment
                .chars()
                .any(|ch| matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
            {
                return Err(unsafe_err(
                    "path contains illegal Windows characters".to_owned(),
                ));
            }
            if is_windows_reserved_name(segment) {
                return Err(unsafe_err(format!(
                    "Windows reserved device name `{segment}` is not allowed"
                )));
            }

            target.push(segment);
            segment_count += 1;

            if is_existing_symlink_or_reparse(&target)? {
                return Err(unsafe_err(format!(
                    "host path segment `{}` is a symlink or reparse point",
                    target.display()
                )));
            }
        }

        if segment_count == 0 {
            return Err(unsafe_err(
                "path must contain at least one segment".to_owned(),
            ));
        }

        Ok(target)
    }
}

/// Container file browsing, bounded text preview, and guarded host transfer service.
#[derive(Debug, Clone, Default)]
pub struct ContainerFilesService;

impl ContainerFilesService {
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    /// Validates a host download target path via [`FileTransferGuard`].
    pub fn validate_host_download_target(
        dest_dir: &Path,
        relative_name: &str,
    ) -> Result<PathBuf, CoreError> {
        FileTransferGuard::validate_host_download_target(dest_dir, relative_name)
    }

    /// Lists `path` inside a running container via a single read-only POSIX `sh -c`
    /// call. Returns [`FilesBrowseResult::PathTransferOnly`] cleanly for stopped
    /// or shell-less (e.g. distroless) containers.
    pub async fn list_dir_running(
        &self,
        driver: &dyn WslcDriver,
        key: &ResourceKey,
        path: &str,
    ) -> Result<FilesBrowseResult, CoreError> {
        let dir = normalize_container_path(path)?;
        let containers = driver
            .container_list(
                &key.session,
                &ListContainersOptions {
                    all: true,
                    size: false,
                    filters: Vec::new(),
                },
            )
            .await?;

        let container = containers
            .iter()
            .find(|c| {
                c.id == key.id || c.name == key.id || c.name.trim_start_matches('/') == key.id
            })
            .ok_or(CoreError::Driver(DriverError::NotFound))?;

        if !container.state.is_running() {
            return Ok(FilesBrowseResult::PathTransferOnly(
                UnavailableReason::Stopped,
            ));
        }

        let exec_opts = ExecCommandOptions {
            container: key.id.clone(),
            command: vec![
                "sh".to_owned(),
                "-c".to_owned(),
                LIST_DIR_SCRIPT.to_owned(),
                "--".to_owned(),
                dir.clone(),
            ],
            user: None,
            workdir: None,
            env: Vec::new(),
            interactive: false,
            tty: false,
        };

        let result = match driver.container_exec(&key.session, &exec_opts).await {
            Ok(res) => res,
            Err(DriverError::NonZeroExit { code, stderr, .. }) => {
                if let Some(reason) = classify_unavailable_exec(code, &stderr) {
                    return Ok(FilesBrowseResult::PathTransferOnly(reason));
                }
                return Err(CoreError::Driver(DriverError::NonZeroExit {
                    cmd: "container exec".to_owned(),
                    code,
                    stderr,
                }));
            }
            Err(err) => return Err(CoreError::Driver(err)),
        };

        if !result.success() {
            if let Some(reason) = classify_unavailable_exec(result.exit_code, &result.stderr) {
                return Ok(FilesBrowseResult::PathTransferOnly(reason));
            }
            if result.exit_code == Some(44) {
                return Err(CoreError::Parse(format!(
                    "container path `{dir}` is not a directory"
                )));
            }
            return Err(CoreError::Parse(format!(
                "failed to list `{dir}` (exit {:?}): {}",
                result.exit_code,
                result.stderr.trim()
            )));
        }

        let mut entries = parse_listing(&dir, &result.stdout);
        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| {
                    a.name
                        .to_ascii_lowercase()
                        .cmp(&b.name.to_ascii_lowercase())
                })
                .then_with(|| a.name.cmp(&b.name))
        });

        Ok(FilesBrowseResult::Entries(entries))
    }

    /// Downloads `container_path` from either a running or stopped container to a
    /// guarded target path inside `dest_dir`.
    pub async fn download_path(
        &self,
        driver: &dyn WslcDriver,
        key: &ResourceKey,
        container_path: &str,
        dest_dir: &Path,
        relative_name: &str,
    ) -> Result<PathBuf, CoreError> {
        self.download_path_with_options(driver, key, container_path, dest_dir, relative_name, false)
            .await
    }

    /// Downloads `container_path` from either a running or stopped container to a
    /// guarded target path inside `dest_dir`, preserving path normalization,
    /// parent directory creation, and optional `--follow-link` behavior.
    pub async fn download_path_with_options(
        &self,
        driver: &dyn WslcDriver,
        key: &ResourceKey,
        container_path: &str,
        dest_dir: &Path,
        relative_name: &str,
        follow_link: bool,
    ) -> Result<PathBuf, CoreError> {
        let source_path = normalize_container_path(container_path)?;
        let target = Self::validate_host_download_target(dest_dir, relative_name)?;
        if let Some(parent) = target.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        driver
            .container_cp(
                &key.session,
                &CopyFilesOptions {
                    source: format!("{}:{source_path}", key.id),
                    destination: target.display().to_string(),
                    archive: false,
                    follow_link,
                    quiet: true,
                },
            )
            .await?;

        Ok(target)
    }

    /// Uploads `host_source` into `container_dest` on either a running or stopped container.
    pub async fn upload_path(
        &self,
        driver: &dyn WslcDriver,
        key: &ResourceKey,
        host_source: &Path,
        container_dest: &str,
    ) -> Result<(), CoreError> {
        self.upload_path_with_options(driver, key, host_source, container_dest, false)
            .await
    }

    /// Uploads `host_source` into `container_dest` on either a running or stopped container,
    /// enforcing host path and container path validation with optional `--follow-link`.
    pub async fn upload_path_with_options(
        &self,
        driver: &dyn WslcDriver,
        key: &ResourceKey,
        host_source: &Path,
        container_dest: &str,
        follow_link: bool,
    ) -> Result<(), CoreError> {
        if host_source.as_os_str().is_empty() {
            return Err(CoreError::UnsafeHostPath {
                path: String::new(),
                reason: "source host path must not be empty".to_owned(),
            });
        }
        let dest = normalize_container_path(container_dest)?;

        driver
            .container_cp(
                &key.session,
                &CopyFilesOptions {
                    source: host_source.display().to_string(),
                    destination: format!("{}:{dest}", key.id),
                    archive: false,
                    follow_link,
                    quiet: true,
                },
            )
            .await?;

        Ok(())
    }

    /// Reads up to 64 KiB of a UTF-8 text file from a running container, rejecting
    /// binary/NUL content cleanly.
    pub async fn preview_text_file(
        &self,
        driver: &dyn WslcDriver,
        key: &ResourceKey,
        container_path: &str,
    ) -> Result<FilePreview, CoreError> {
        let file_path = normalize_container_path(container_path)?;
        let exec_opts = ExecCommandOptions {
            container: key.id.clone(),
            command: vec![
                "sh".to_owned(),
                "-c".to_owned(),
                PREVIEW_FILE_SCRIPT.to_owned(),
                "--".to_owned(),
                file_path.clone(),
            ],
            user: None,
            workdir: None,
            env: Vec::new(),
            interactive: false,
            tty: false,
        };

        let result = driver.container_exec(&key.session, &exec_opts).await?;
        if !result.success() {
            return Err(CoreError::Parse(format!(
                "failed to preview `{file_path}` (exit {:?}): {}",
                result.exit_code,
                result.stderr.trim()
            )));
        }

        if result.stdout.as_bytes().contains(&0) {
            return Err(CoreError::Parse(format!(
                "cannot preview `{file_path}`: file appears to be binary"
            )));
        }

        let (content, truncated) = if result.stdout.len() > MAX_PREVIEW_BYTES {
            let cut = floor_char_boundary(&result.stdout, MAX_PREVIEW_BYTES);
            (result.stdout[..cut].to_owned(), true)
        } else {
            (result.stdout, result.stdout_truncated)
        };
        let size_bytes = content.len();

        Ok(FilePreview {
            content,
            truncated,
            size_bytes,
        })
    }
}

fn has_windows_drive_prefix(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn is_windows_reserved_name(segment: &str) -> bool {
    let stem = segment
        .split('.')
        .next()
        .unwrap_or(segment)
        .trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn is_existing_symlink_or_reparse(path: &Path) -> Result<bool, CoreError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(CoreError::Io(err)),
    };

    if meta.file_type().is_symlink() {
        return Ok(true);
    }

    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Ok(true);
        }
    }

    Ok(false)
}

fn normalize_container_path(raw: &str) -> Result<String, CoreError> {
    if raw.contains('\0') {
        return Err(CoreError::Parse(
            "container path must not contain NUL bytes".to_owned(),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Parse(
            "container path must not be empty".to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

fn classify_unavailable_exec(exit_code: Option<i32>, stderr: &str) -> Option<UnavailableReason> {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("is not running")
        || lower.contains("cannot exec in a stopped")
        || lower.contains("container is stopped")
    {
        return Some(UnavailableReason::Stopped);
    }
    if matches!(exit_code, Some(126 | 127))
        || lower.contains("executable file not found")
        || lower.contains("sh: not found")
        || (lower.contains("no such file or directory")
            && (lower.contains("bin/sh")
                || lower.contains("sh:")
                || lower.contains("\"sh\"")
                || lower.contains("'sh'")))
        || lower.contains("oci runtime exec failed")
    {
        return Some(UnavailableReason::NoShell);
    }
    None
}

fn parse_listing(dir: &str, stdout: &str) -> Vec<FileEntry> {
    let mut entries = Vec::new();
    for line in stdout.lines() {
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(3, '\t');
        let (Some(kind), Some(size_raw), Some(name)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if name.is_empty() || name == "." || name == ".." {
            continue;
        }
        let path = if dir == "/" {
            format!("/{name}")
        } else {
            format!("{}/{}", dir.trim_end_matches('/'), name)
        };
        let size_bytes = if size_raw.trim().is_empty() {
            None
        } else {
            size_raw.trim().parse::<u64>().ok()
        };
        entries.push(FileEntry {
            name: name.to_owned(),
            path,
            is_dir: kind == "d",
            is_symlink: kind == "l",
            size_bytes,
        });
    }
    entries
}

fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut idx = max_bytes;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}
