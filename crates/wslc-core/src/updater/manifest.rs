//! Static `latest.json` update manifest parsing, strict validation, and fetching.

use std::collections::HashMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tracing::warn;
use url::Url;

use super::{InstallKind, InstallerAsset, ReleaseInfo};

/// Default static manifest URL served via GitHub Releases CDN (no API rate limits).
pub const DEFAULT_MANIFEST_URL: &str =
    "https://github.com/1gcat/wslc-gui/releases/latest/download/latest.json";

/// Supported manifest schema version.
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;

/// Per-endpoint HTTP request timeout for fetching `latest.json`.
const MANIFEST_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Maximum character count retained for display release notes.
const MAX_RELEASE_NOTES_CHARS: usize = 1600;

/// Single downloadable asset entry inside `latest.json` (matches `xtask/src/manifest.rs`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManifestAsset {
    pub name: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

/// Static `latest.json` release manifest (matches `xtask/src/manifest.rs` field-for-field).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateManifest {
    pub schema_version: u32,
    pub version: String,
    pub tag_name: String,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub published_at: String,
    pub release_url: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub assets: HashMap<String, ManifestAsset>,
}

/// Result of comparing a parsed [`UpdateManifest`] against the running version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestCheckOutcome {
    /// Running version is up to date (or the remote release is a prerelease).
    UpToDate,
    /// A newer stable release is available.
    Available(ReleaseInfo),
}

/// Returns the expected Windows installer filename for `version` and `arch` (`x64` / `arm64`).
#[must_use]
pub fn expected_windows_installer_name(version: &str, arch: &str) -> String {
    format!("wslc-gui-{version}-windows-{arch}-setup.exe")
}

/// Validates that `raw` is a well-formed URL with no credentials, a non-empty host,
/// and HTTPS scheme (or loopback HTTP strictly when `allow_loopback_http` is true for tests).
pub(crate) fn is_allowed_url(raw: &str, allow_loopback_http: bool) -> bool {
    let trimmed = raw.trim();
    // Require explicit `https://` or `http://` and guard raw authority before WHATWG
    // normalization (e.g. `https:///no-host`, `https://\no-host`, `https:@example.com`,
    // `https:/@example.com`, `https://@example.com`).
    let rest = if let Some(prefix) = trimmed.get(..8)
        && prefix.eq_ignore_ascii_case("https://")
    {
        &trimmed[8..]
    } else if let Some(prefix) = trimmed.get(..7)
        && prefix.eq_ignore_ascii_case("http://")
    {
        &trimmed[7..]
    } else {
        return false;
    };
    let authority = rest.split(['/', '\\', '?', '#']).next().unwrap_or(rest);
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let Ok(parsed) = Url::parse(trimmed) else {
        return false;
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    let has_host = parsed.host_str().is_some_and(|host| !host.is_empty());
    if !has_host {
        return false;
    }
    match parsed.scheme() {
        "https" => true,
        "http" if allow_loopback_http => {
            matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
        }
        _ => false,
    }
}

/// Validates and lowercases a 64-character hexadecimal SHA-256 digest.
#[must_use]
pub fn normalize_sha256_hex(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(trimmed.to_ascii_lowercase())
    } else {
        None
    }
}

/// Strips trailing artifact boilerplate sections, collapses blank lines, and caps note length.
#[must_use]
pub fn trim_release_notes(raw: &str) -> String {
    let mut end = raw.len();
    for marker in ["## Artifacts", "## 产物说明"] {
        if let Some(idx) = raw.find(marker) {
            end = end.min(idx);
        }
    }
    let without_artifacts = &raw[..end];
    let mut cleaned_lines = Vec::new();
    let mut prev_blank = false;
    for line in without_artifacts.lines() {
        let trimmed = line.trim_end();
        let is_blank = trimmed.trim().is_empty();
        if is_blank {
            if !prev_blank && !cleaned_lines.is_empty() {
                cleaned_lines.push("");
            }
        } else {
            cleaned_lines.push(trimmed);
        }
        prev_blank = is_blank;
    }
    let joined = cleaned_lines.join("\n").trim().to_owned();
    if joined.chars().count() <= MAX_RELEASE_NOTES_CHARS {
        return joined;
    }
    let truncated: String = joined.chars().take(MAX_RELEASE_NOTES_CHARS).collect();
    format!("{}…", truncated.trim_end())
}

fn parse_semver(raw: &str) -> Result<semver::Version, String> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    semver::Version::parse(stripped).map_err(|err| format!("invalid semver `{raw}`: {err}"))
}

/// Evaluates `manifest` under the strict production URL policy (HTTPS only).
pub fn evaluate_manifest(
    manifest: &UpdateManifest,
    current_version: &str,
    install_kind: InstallKind,
    arch_label: Option<&str>,
) -> Result<ManifestCheckOutcome, String> {
    evaluate_manifest_with_url_policy(manifest, current_version, install_kind, arch_label, false)
}

/// Internal manifest evaluation entry allowing loopback HTTP solely for test constructors.
pub(crate) fn evaluate_manifest_with_url_policy(
    manifest: &UpdateManifest,
    current_version: &str,
    install_kind: InstallKind,
    arch_label: Option<&str>,
    allow_loopback_http: bool,
) -> Result<ManifestCheckOutcome, String> {
    if manifest.schema_version != MANIFEST_SCHEMA_VERSION {
        return Err(format!(
            "unsupported manifest schema_version {} (expected {})",
            manifest.schema_version, MANIFEST_SCHEMA_VERSION
        ));
    }

    let current = parse_semver(current_version)?;
    let latest = parse_semver(&manifest.version)?;
    if manifest.prerelease || !latest.pre.is_empty() || latest <= current {
        return Ok(ManifestCheckOutcome::UpToDate);
    }

    if !is_allowed_url(&manifest.release_url, allow_loopback_http) {
        return Err(format!(
            "manifest contains disallowed release_url: {}",
            manifest.release_url
        ));
    }

    let normalized_version = latest.to_string();
    let tag_name = if manifest.tag_name.trim().is_empty() {
        format!("v{normalized_version}")
    } else {
        manifest.tag_name.trim().to_owned()
    };

    let installer_asset = if install_kind.supports_auto_install() {
        resolve_windows_installer_asset(
            manifest,
            &normalized_version,
            install_kind,
            arch_label,
            allow_loopback_http,
        )
    } else {
        None
    };

    let published_at = {
        let trimmed = manifest.published_at.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    };

    Ok(ManifestCheckOutcome::Available(ReleaseInfo {
        version: normalized_version,
        tag_name,
        release_url: manifest.release_url.trim().to_owned(),
        published_at,
        notes: trim_release_notes(&manifest.notes),
        installer_asset,
    }))
}

fn resolve_windows_installer_asset(
    manifest: &UpdateManifest,
    normalized_version: &str,
    install_kind: InstallKind,
    arch_label: Option<&str>,
    allow_loopback_http: bool,
) -> Option<InstallerAsset> {
    let arch = arch_label.filter(|a| matches!(*a, "x64" | "arm64"))?;
    let key = install_kind.asset_key(arch);
    let asset = manifest.assets.get(&key)?;
    let expected_name = expected_windows_installer_name(normalized_version, arch);
    if asset.name != expected_name {
        warn!(
            asset_key = %key,
            actual = %asset.name,
            expected = %expected_name,
            "installer filename does not match expected template; falling back to manual download"
        );
        return None;
    }
    if asset.size == 0 {
        warn!(
            asset_key = %key,
            "installer size is zero; falling back to manual download"
        );
        return None;
    }
    let Some(sha256) = normalize_sha256_hex(&asset.sha256) else {
        warn!(
            asset_key = %key,
            "installer sha256 is invalid; falling back to manual download"
        );
        return None;
    };
    if !is_allowed_url(&asset.url, allow_loopback_http) {
        warn!(
            asset_key = %key,
            url = %asset.url,
            "installer download url rejected by url policy; falling back to manual download"
        );
        return None;
    }
    Some(InstallerAsset {
        name: asset.name.clone(),
        download_url: asset.url.trim().to_owned(),
        size: asset.size,
        sha256,
    })
}

/// Fetches and parses `UpdateManifest` from the first responding HTTPS endpoint in `endpoints`.
pub async fn fetch_latest_manifest(
    client: &reqwest::Client,
    endpoints: &[String],
    current_version: &str,
) -> Result<UpdateManifest, String> {
    fetch_latest_manifest_with_url_policy(client, endpoints, current_version, false).await
}

pub(crate) async fn fetch_latest_manifest_with_url_policy(
    client: &reqwest::Client,
    endpoints: &[String],
    current_version: &str,
    allow_loopback_http: bool,
) -> Result<UpdateManifest, String> {
    if endpoints.is_empty() {
        return Err("no manifest endpoints configured".to_owned());
    }
    let user_agent = format!("wslc-gui/{current_version}");
    let mut last_error = String::new();

    for endpoint in endpoints {
        if !is_allowed_url(endpoint, allow_loopback_http) {
            warn!(endpoint = %endpoint, "manifest endpoint rejected by url policy");
            last_error = format!("disallowed manifest endpoint URL: {endpoint}");
            continue;
        }
        let response = match client
            .get(endpoint)
            .header(reqwest::header::USER_AGENT, &user_agent)
            .header(reqwest::header::ACCEPT, "application/json")
            .timeout(MANIFEST_REQUEST_TIMEOUT)
            .send()
            .await
        {
            Ok(resp) => resp,
            Err(err) => {
                warn!(endpoint = %endpoint, error = %err, "failed to fetch update manifest");
                last_error = format!("network request failed: {err}");
                continue;
            }
        };

        let status = response.status();
        if !status.is_success() {
            warn!(endpoint = %endpoint, status = %status, "update manifest returned non-success status");
            last_error = format!("manifest server returned HTTP {}", status.as_u16());
            continue;
        }

        match response.json::<UpdateManifest>().await {
            Ok(manifest) => return Ok(manifest),
            Err(err) => {
                warn!(endpoint = %endpoint, error = %err, "failed to parse update manifest JSON");
                last_error = format!("failed to parse manifest JSON: {err}");
            }
        }
    }

    Err(last_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_policy_enforces_https_in_prod_and_strict_loopback_in_tests() {
        assert!(is_allowed_url(
            "https://github.com/1gcat/wslc-gui/releases/latest/download/latest.json",
            false
        ));
        assert!(!is_allowed_url("http://127.0.0.1:8080/latest.json", false));
        assert!(!is_allowed_url("http://localhost:8080/latest.json", false));
        assert!(!is_allowed_url("http://[::1]:8080/latest.json", false));
        assert!(is_allowed_url("http://127.0.0.1:8080/latest.json", true));
        assert!(is_allowed_url("http://localhost:8080/latest.json", true));
        assert!(is_allowed_url("http://[::1]:8080/latest.json", true));
        assert!(!is_allowed_url("http://127.0.0.2:8080/latest.json", true));
        assert!(!is_allowed_url("http://example.com/latest.json", true));
        assert!(!is_allowed_url(
            "https://user@example.com/latest.json",
            true
        ));
        assert!(!is_allowed_url(
            "https://user:pass@example.com/latest.json",
            true
        ));
        assert!(is_allowed_url(
            "HTTPS://github.com/1gcat/wslc-gui/releases/latest/download/latest.json",
            false
        ));
        assert!(!is_allowed_url("https://@example.com/latest.json", true));
        assert!(!is_allowed_url("https:@example.com/latest.json", true));
        assert!(!is_allowed_url("https:/@example.com/latest.json", true));
        assert!(!is_allowed_url("https://\\no-host", true));
        assert!(!is_allowed_url("https:///no-host", true));
        assert!(!is_allowed_url("http:\\\\127.0.0.1:8080/latest.json", true));
        assert!(!is_allowed_url("http://user@127.0.0.1:8080/a", true));
        // Byte 8 falls inside a multi-byte UTF-8 sequence; must return false without panicking.
        assert!(!is_allowed_url("https:éé", true));
        assert!(!is_allowed_url("file:///C:/setup.exe", true));
    }

    #[test]
    fn trim_release_notes_strips_sections_and_caps_length() {
        let raw = "## Changes\n- One\n\n\n- Two\n\n## Artifacts\n- setup.exe";
        assert_eq!(trim_release_notes(raw), "## Changes\n- One\n\n- Two");

        let raw_zh = "## 更新记录\n- 修复\n\n## 产物说明\n- 安装包";
        assert_eq!(trim_release_notes(raw_zh), "## 更新记录\n- 修复");

        let huge = "x".repeat(MAX_RELEASE_NOTES_CHARS + 500);
        let capped = trim_release_notes(&huge);
        assert!(capped.ends_with('…'));
        assert_eq!(capped.chars().count(), MAX_RELEASE_NOTES_CHARS + 1);
    }
}
