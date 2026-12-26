use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use reqwest::redirect::Policy;
use sha2::{Digest, Sha256};
use url::{Host, Url};

use crate::config::AppConfig;
use crate::error::CoreError;
use crate::paths::{AppPaths, atomic_write};

/// Maximum accepted favicon payload size (256 KiB).
pub const MAX_FAVICON_BYTES: usize = 256 * 1024;

/// Per-request HTTP timeout for loopback favicon fetches.
pub const FAVICON_TIMEOUT: Duration = Duration::from_secs(3);

/// Disk cache TTL (7 days).
pub const FAVICON_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);

const MAX_LOOPBACK_REDIRECTS: usize = 3;

/// Opt-in, loopback-only favicon fetcher with a 7-day disk cache under
/// `AppPaths::icons_dir()`.
///
/// Fetching is disabled unless `config.favicon_enabled == true`, strictly
/// rejects non-loopback URLs (including redirects), caps responses at 256 KiB,
/// and enforces a 3-second timeout.
#[derive(Clone)]
pub struct FaviconCache {
    cache_dir: PathBuf,
    client: reqwest::Client,
}

impl FaviconCache {
    /// Creates a favicon cache rooted at `paths.icons_dir()`.
    pub fn new(paths: &AppPaths) -> Result<Self, CoreError> {
        Self::from_dir(paths.icons_dir())
    }

    /// Creates a favicon cache rooted at `cache_dir`.
    pub fn from_dir(cache_dir: PathBuf) -> Result<Self, CoreError> {
        let redirect_policy = Policy::custom(|attempt| {
            if attempt.previous().len() >= MAX_LOOPBACK_REDIRECTS {
                return attempt.error("too many redirects fetching favicon");
            }
            if is_loopback_url(attempt.url()) {
                attempt.follow()
            } else {
                attempt.error("favicon redirect to non-loopback host rejected")
            }
        });

        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(FAVICON_TIMEOUT)
            .connect_timeout(FAVICON_TIMEOUT)
            .redirect(redirect_policy)
            .build()
            .map_err(|err| CoreError::Platform(format!("failed to build HTTP client: {err}")))?;

        Ok(Self { cache_dir, client })
    }

    /// Validates that `raw_url` uses HTTP/HTTPS and targets a loopback host
    /// (`127.0.0.1`, `localhost`, `::1`).
    pub fn is_allowed_url(raw_url: &str) -> Result<Url, CoreError> {
        let parsed = Url::parse(raw_url)
            .map_err(|err| CoreError::Platform(format!("invalid favicon URL: {err}")))?;
        if !is_loopback_url(&parsed) {
            return Err(CoreError::Platform(format!(
                "favicon URL must use http/https on a loopback host: `{raw_url}`"
            )));
        }
        Ok(parsed)
    }

    /// Computes the deterministic SHA-256 disk cache path for `url`.
    #[must_use]
    pub fn cache_path_for(&self, url: &str) -> PathBuf {
        let digest = Sha256::digest(url.as_bytes());
        let mut hex = String::with_capacity(digest.len() * 2 + 4);
        for byte in digest {
            let _ = write!(hex, "{byte:02x}");
        }
        hex.push_str(".bin");
        self.cache_dir.join(hex)
    }

    /// Non-blocking cache lookup for callers that want to avoid network I/O.
    #[must_use]
    pub fn read_cached(&self, config: &AppConfig, raw_url: &str) -> Option<Vec<u8>> {
        if !config.favicon_enabled {
            return None;
        }
        let parsed = Self::is_allowed_url(raw_url).ok()?;
        let path = self.cache_path_for(parsed.as_str());
        read_fresh_cache_file(&path)
    }

    /// Returns a cached loopback favicon or fetches it if enabled and absent/expired.
    pub async fn fetch(
        &self,
        config: &AppConfig,
        raw_url: &str,
    ) -> Result<Option<Vec<u8>>, CoreError> {
        if !config.favicon_enabled {
            return Ok(None);
        }

        let parsed = Self::is_allowed_url(raw_url)?;
        let cache_path = self.cache_path_for(parsed.as_str());

        let read_path = cache_path.clone();
        if let Ok(Some(bytes)) =
            tokio::task::spawn_blocking(move || read_fresh_cache_file(&read_path)).await
        {
            return Ok(Some(bytes));
        }

        let client = self.client.clone();
        let candidates = candidate_favicon_urls(&parsed);
        let bytes =
            tokio::time::timeout(FAVICON_TIMEOUT, fetch_first_available(&client, candidates))
                .await
                .map_err(|_| CoreError::Platform("favicon request timed out".to_owned()))??;

        let write_path = cache_path;
        let to_store = bytes.clone();
        match tokio::task::spawn_blocking(move || atomic_write(&write_path, &to_store)).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                tracing::warn!(error = %err, "failed to persist favicon cache entry");
            }
            Err(err) => {
                tracing::warn!(error = %err, "favicon cache write task failed");
            }
        }

        Ok(Some(bytes))
    }
}

fn is_loopback_url(url: &Url) -> bool {
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    match url.host() {
        Some(Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

fn read_fresh_cache_file(path: &Path) -> Option<Vec<u8>> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_FAVICON_BYTES as u64 {
        return None;
    }
    let modified = meta.modified().ok()?;
    let age = SystemTime::now().duration_since(modified).ok()?;
    if age > FAVICON_TTL {
        return None;
    }
    fs::read(path).ok()
}

fn candidate_favicon_urls(parsed: &Url) -> Vec<Url> {
    let path = parsed.path();
    if path.is_empty() || path == "/" {
        let mut ico = parsed.clone();
        ico.set_path("/favicon.ico");
        ico.set_query(None);
        let mut png = parsed.clone();
        png.set_path("/favicon.png");
        png.set_query(None);
        vec![ico, png]
    } else if path == "/favicon.ico" {
        let mut png = parsed.clone();
        png.set_path("/favicon.png");
        png.set_query(None);
        vec![parsed.clone(), png]
    } else {
        vec![parsed.clone()]
    }
}

async fn fetch_first_available(
    client: &reqwest::Client,
    candidates: Vec<Url>,
) -> Result<Vec<u8>, CoreError> {
    let mut last_err = None;
    for url in candidates {
        match fetch_bounded(client, url).await {
            Ok(bytes) => return Ok(bytes),
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.unwrap_or_else(|| CoreError::Platform("no favicon URL candidates".to_owned())))
}

async fn fetch_bounded(client: &reqwest::Client, url: Url) -> Result<Vec<u8>, CoreError> {
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(|err| CoreError::Platform(format!("favicon request failed: {err}")))?;

    if !response.status().is_success() {
        return Err(CoreError::Platform(format!(
            "favicon request returned HTTP {}",
            response.status()
        )));
    }

    if let Some(len) = response.content_length()
        && len > MAX_FAVICON_BYTES as u64
    {
        return Err(CoreError::Platform(format!(
            "favicon content length {len} exceeds {MAX_FAVICON_BYTES} byte limit"
        )));
    }

    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| CoreError::Platform(format!("favicon body read failed: {err}")))?
    {
        if body.len().saturating_add(chunk.len()) > MAX_FAVICON_BYTES {
            return Err(CoreError::Platform(format!(
                "favicon response exceeds {MAX_FAVICON_BYTES} byte limit"
            )));
        }
        body.extend_from_slice(&chunk);
    }

    Ok(body)
}
