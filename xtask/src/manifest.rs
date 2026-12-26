use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const MANIFEST_SCHEMA_VERSION: u32 = 1;

const VALID_ASSET_KEYS: &[&str] = &[
    "windows-x64-installer",
    "windows-x64-portable",
    "windows-arm64-installer",
    "windows-arm64-portable",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManifestAsset {
    pub name: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateManifest {
    pub schema_version: u32,
    pub version: String,
    pub tag_name: String,
    pub prerelease: bool,
    pub published_at: String,
    pub release_url: String,
    pub notes: String,
    pub assets: BTreeMap<String, ManifestAsset>,
}

#[derive(Debug, Clone)]
pub struct ReleaseAssetInput {
    pub key: String,
    pub name: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone)]
pub struct ReleaseManifestInput {
    pub version: String,
    pub tag_name: String,
    pub prerelease: bool,
    pub published_at: String,
    pub release_url: String,
    pub notes: String,
    pub assets: Vec<ReleaseAssetInput>,
}

pub fn build_release_manifest(input: ReleaseManifestInput) -> Result<String> {
    if input.version.trim().is_empty() {
        bail!("version must not be empty");
    }
    if input.tag_name.trim().is_empty() {
        bail!("tag_name must not be empty");
    }
    if input.published_at.trim().is_empty() {
        bail!("published_at must not be empty");
    }
    if !input.release_url.starts_with("https://") {
        bail!("release_url must use https://");
    }
    if input.assets.is_empty() {
        bail!("manifest must contain at least one asset");
    }

    let mut assets = BTreeMap::new();
    for asset in input.assets {
        if !VALID_ASSET_KEYS.contains(&asset.key.as_str()) {
            bail!(
                "invalid asset key '{}'; expected one of {}",
                asset.key,
                VALID_ASSET_KEYS.join(", ")
            );
        }
        if asset.name.trim().is_empty() || asset.name.contains(['/', '\\']) {
            bail!("invalid asset filename '{}'", asset.name);
        }
        if !asset.url.starts_with("https://") {
            bail!("asset '{}' url must use https://", asset.key);
        }
        if asset.size == 0 {
            bail!("asset '{}' size must be greater than zero", asset.key);
        }
        let sha256 = asset.sha256.to_ascii_lowercase();
        if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!(
                "asset '{}' sha256 must be exactly 64 hex characters",
                asset.key
            );
        }
        if assets
            .insert(
                asset.key.clone(),
                ManifestAsset {
                    name: asset.name,
                    url: asset.url,
                    size: asset.size,
                    sha256,
                },
            )
            .is_some()
        {
            bail!("duplicate asset key '{}'", asset.key);
        }
    }

    let manifest = UpdateManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        version: input.version,
        tag_name: input.tag_name,
        prerelease: input.prerelease,
        published_at: input.published_at,
        release_url: input.release_url,
        notes: input.notes,
        assets,
    };

    let mut json = serde_json::to_string_pretty(&manifest)
        .context("failed to serialize UpdateManifest JSON")?;
    json.push('\n');
    Ok(json)
}

pub fn sha256_file(path: &Path) -> Result<(u64, String)> {
    let mut file =
        File::open(path).with_context(|| format!("failed to open asset {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; 64 * 1024];
    let mut total = 0_u64;
    loop {
        let n = file
            .read(&mut buf)
            .with_context(|| format!("failed to read asset {}", path.display()))?;
        if n == 0 {
            break;
        }
        total += n as u64;
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok((total, hex))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_input(version: &str) -> ReleaseManifestInput {
        ReleaseManifestInput {
            version: version.to_string(),
            tag_name: format!("v{version}"),
            prerelease: false,
            published_at: "2026-12-24T12:00:00Z".to_string(),
            release_url: format!("https://github.com/1gcat/wslc-gui/releases/tag/v{version}"),
            notes: "Initial release".to_string(),
            assets: vec![ReleaseAssetInput {
                key: "windows-x64-installer".to_string(),
                name: format!("wslc-gui-{version}-windows-x64-setup.exe"),
                url: format!(
                    "https://github.com/1gcat/wslc-gui/releases/download/v{version}/wslc-gui-{version}-windows-x64-setup.exe"
                ),
                size: 12_345_678,
                sha256: "A".repeat(64),
            }],
        }
    }

    #[test]
    fn release_manifest_contains_schema_v1_and_expected_asset_key() {
        let json = build_release_manifest(sample_input("0.1.0")).unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["schema_version"], 1);
        assert_eq!(v["version"], "0.1.0");
        assert_eq!(v["tag_name"], "v0.1.0");
        assert_eq!(v["prerelease"], false);
        assert_eq!(v["published_at"], "2026-12-24T12:00:00Z");
        assert_eq!(
            v["release_url"],
            "https://github.com/1gcat/wslc-gui/releases/tag/v0.1.0"
        );
        assert_eq!(v["notes"], "Initial release");
        assert_eq!(
            v["assets"]["windows-x64-installer"]["name"],
            "wslc-gui-0.1.0-windows-x64-setup.exe"
        );
        assert_eq!(
            v["assets"]["windows-x64-installer"]["sha256"],
            "a".repeat(64)
        );
        assert_eq!(v["assets"]["windows-x64-installer"]["size"], 12_345_678);
    }

    #[test]
    fn rejects_non_https_urls_and_invalid_asset_metadata() {
        let mut bad_url = sample_input("0.1.0");
        bad_url.release_url = "http://github.com/1gcat/wslc-gui/releases/tag/v0.1.0".to_string();
        assert!(build_release_manifest(bad_url).is_err());

        let mut bad_asset_url = sample_input("0.1.0");
        bad_asset_url.assets[0].url = "http://example.com/setup.exe".to_string();
        assert!(build_release_manifest(bad_asset_url).is_err());

        let mut bad_sha = sample_input("0.1.0");
        bad_sha.assets[0].sha256 = "not-a-sha256".to_string();
        assert!(build_release_manifest(bad_sha).is_err());

        let mut bad_key = sample_input("0.1.0");
        bad_key.assets[0].key = "linux-x64-tarball".to_string();
        assert!(build_release_manifest(bad_key).is_err());

        let mut empty_assets = sample_input("0.1.0");
        empty_assets.assets.clear();
        assert!(build_release_manifest(empty_assets).is_err());
    }

    #[test]
    fn rejects_duplicate_keys_and_zero_size() {
        let mut dup = sample_input("0.1.0");
        let extra = dup.assets[0].clone();
        dup.assets.push(extra);
        assert!(build_release_manifest(dup).is_err());

        let mut zero_size = sample_input("0.1.0");
        zero_size.assets[0].size = 0;
        assert!(build_release_manifest(zero_size).is_err());
    }

    #[test]
    fn sha256_file_computes_known_digest() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("hello.bin");
        std::fs::write(&path, b"abc").unwrap();
        let (size, digest) = sha256_file(&path).unwrap();
        assert_eq!(size, 3);
        assert_eq!(
            digest,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
