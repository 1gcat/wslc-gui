use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use wslc_core::updater::{
    CheckTrigger, DEFAULT_MANIFEST_URL, DownloadError, InstallKind, MANIFEST_SCHEMA_VERSION,
    ManifestAsset, ManifestCheckOutcome, ReleaseInfo, UpdateFailureStage, UpdateManager,
    UpdateManifest, UpdateState, download_verified_installer, evaluate_manifest,
    fetch_latest_manifest,
};
use wslc_core::{CoreError, NotifyCategory, PlatformHost, UiNotifier};

#[derive(Default)]
struct RecordingUi {
    wakes: AtomicUsize,
}

impl RecordingUi {
    fn count(&self) -> usize {
        self.wakes.load(Ordering::Acquire)
    }
}

impl UiNotifier for RecordingUi {
    fn wake(&self) {
        self.wakes.fetch_add(1, Ordering::AcqRel);
    }
}

#[derive(Default)]
struct RecordingHost {
    toasts: Mutex<Vec<(NotifyCategory, String, String)>>,
    tray_updates: Mutex<Vec<Option<String>>>,
    launched_installers: Mutex<Vec<PathBuf>>,
    fail_launch: AtomicBool,
}

impl RecordingHost {
    fn toasts(&self) -> Vec<(NotifyCategory, String, String)> {
        self.toasts.lock().clone()
    }

    fn tray_updates(&self) -> Vec<Option<String>> {
        self.tray_updates.lock().clone()
    }

    fn launched_installers(&self) -> Vec<PathBuf> {
        self.launched_installers.lock().clone()
    }
}

impl PlatformHost for RecordingHost {
    fn notify_toast(&self, category: NotifyCategory, title: &str, body: &str) {
        self.toasts
            .lock()
            .push((category, title.to_owned(), body.to_owned()));
    }

    fn open_url(&self, _url: &str) -> Result<(), CoreError> {
        Ok(())
    }

    fn open_path(&self, _path: &Path) -> Result<(), CoreError> {
        Ok(())
    }

    fn host_total_memory_bytes(&self) -> Option<u64> {
        None
    }

    fn tray_set_update_available(&self, version: Option<&str>) {
        self.tray_updates.lock().push(version.map(str::to_owned));
    }

    fn launch_installer_and_exit(&self, installer_path: &Path) -> Result<(), CoreError> {
        self.launched_installers
            .lock()
            .push(installer_path.to_path_buf());
        if self.fail_launch.load(Ordering::Acquire) {
            return Err(CoreError::Updater("simulated launch failure".to_owned()));
        }
        Ok(())
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn sample_manifest(version: &str, prerelease: bool) -> UpdateManifest {
    let mut assets = HashMap::new();
    assets.insert(
        "windows-x64-installer".to_owned(),
        ManifestAsset {
            name: format!("wslc-gui-{version}-windows-x64-setup.exe"),
            url: format!(
                "https://github.com/1gcat/wslc-gui/releases/download/v{version}/wslc-gui-{version}-windows-x64-setup.exe"
            ),
            size: 1_048_576,
            sha256: "A".repeat(64),
        },
    );
    assets.insert(
        "windows-arm64-installer".to_owned(),
        ManifestAsset {
            name: format!("wslc-gui-{version}-windows-arm64-setup.exe"),
            url: format!(
                "https://github.com/1gcat/wslc-gui/releases/download/v{version}/wslc-gui-{version}-windows-arm64-setup.exe"
            ),
            size: 2_097_152,
            sha256: "B".repeat(64),
        },
    );
    assets.insert(
        "windows-x64-portable".to_owned(),
        ManifestAsset {
            name: format!("wslc-gui-{version}-windows-x64-portable.zip"),
            url: format!(
                "https://github.com/1gcat/wslc-gui/releases/download/v{version}/wslc-gui-{version}-windows-x64-portable.zip"
            ),
            size: 524_288,
            sha256: "C".repeat(64),
        },
    );
    UpdateManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        version: version.to_owned(),
        tag_name: format!("v{version}"),
        prerelease,
        published_at: "2026-12-24T12:00:00Z".to_owned(),
        release_url: format!("https://github.com/1gcat/wslc-gui/releases/tag/v{version}"),
        notes: "## Changelog\n- Faster refresh\n\n## Artifacts\n- setup.exe".to_owned(),
        assets,
    }
}

fn manifest_json_for_loopback(version: &str, url: String, payload: &[u8]) -> String {
    let mut assets = HashMap::new();
    assets.insert(
        "windows-x64-installer".to_owned(),
        ManifestAsset {
            name: format!("wslc-gui-{version}-windows-x64-setup.exe"),
            url,
            size: payload.len() as u64,
            sha256: sha256_hex(payload),
        },
    );
    let manifest = UpdateManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        version: version.to_owned(),
        tag_name: format!("v{version}"),
        prerelease: false,
        published_at: "2026-12-24T12:00:00Z".to_owned(),
        release_url: format!("https://github.com/1gcat/wslc-gui/releases/tag/v{version}"),
        notes: "Bug fixes".to_owned(),
        assets,
    };
    serde_json::to_string(&manifest).expect("serialize manifest")
}

#[derive(Clone)]
enum StubResponse {
    Fixed {
        status: u16,
        reason: &'static str,
        content_type: &'static str,
        body: Vec<u8>,
    },
    Chunked {
        chunk_size: usize,
        chunk_count: usize,
        delay: Duration,
        byte: u8,
        declared_length: Option<usize>,
    },
}

struct StubServer {
    addr: std::net::SocketAddr,
    hits: Arc<AtomicUsize>,
    task: JoinHandle<()>,
}

impl StubServer {
    async fn start(routes: Vec<(String, StubResponse)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = hits.clone();
        let route_map: Arc<HashMap<String, StubResponse>> = Arc::new(routes.into_iter().collect());

        let task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let hits = hits_clone.clone();
                let route_map = route_map.clone();
                tokio::spawn(async move {
                    let mut buf = [0_u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or("/");
                    hits.fetch_add(1, Ordering::SeqCst);

                    let Some(resp) = route_map.get(path) else {
                        let _ = stream
                            .write_all(
                                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            )
                            .await;
                        return;
                    };

                    match resp {
                        StubResponse::Fixed {
                            status,
                            reason,
                            content_type,
                            body,
                        } => {
                            let header = format!(
                                "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(header.as_bytes()).await;
                            let _ = stream.write_all(body).await;
                        }
                        StubResponse::Chunked {
                            chunk_size,
                            chunk_count,
                            delay,
                            byte,
                            declared_length,
                        } => {
                            let len_header = declared_length
                                .map(|l| format!("Content-Length: {l}\r\n"))
                                .unwrap_or_default();
                            let header = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\n{len_header}Connection: close\r\n\r\n"
                            );
                            if stream.write_all(header.as_bytes()).await.is_err() {
                                return;
                            }
                            let chunk = vec![*byte; *chunk_size];
                            for _ in 0..*chunk_count {
                                tokio::time::sleep(*delay).await;
                                if stream.write_all(&chunk).await.is_err() {
                                    return;
                                }
                                let _ = stream.flush().await;
                            }
                        }
                    }
                });
            }
        });

        Self { addr, hits, task }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

impl Drop for StubServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn wait_until<F>(mut pred: F)
where
    F: FnMut() -> bool,
{
    for _ in 0..150 {
        if pred() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for updater state transition");
}

#[test]
fn manifest_rejects_http_urls_in_prod_and_skips_prereleases() {
    assert_eq!(
        DEFAULT_MANIFEST_URL,
        "https://github.com/1gcat/wslc-gui/releases/latest/download/latest.json"
    );
    assert_eq!(MANIFEST_SCHEMA_VERSION, 1);

    // 1. Valid newer stable release (x64 & arm64) with normalized lowercase SHA-256.
    let valid = sample_manifest("0.2.0", false);
    for (arch, expected_sha) in [("x64", "a".repeat(64)), ("arm64", "b".repeat(64))] {
        let outcome = evaluate_manifest(&valid, "0.1.0", InstallKind::WindowsInstaller, Some(arch))
            .expect("valid manifest should pass");
        match outcome {
            ManifestCheckOutcome::Available(info) => {
                assert_eq!(info.version, "0.2.0");
                assert_eq!(info.tag_name, "v0.2.0");
                assert_eq!(info.published_at.as_deref(), Some("2026-12-24T12:00:00Z"));
                assert!(!info.notes.contains("## Artifacts"));
                let asset = info.installer_asset.expect("expected installer asset");
                assert_eq!(
                    asset.name,
                    format!("wslc-gui-0.2.0-windows-{arch}-setup.exe")
                );
                assert_eq!(asset.sha256, expected_sha);
            }
            ManifestCheckOutcome::UpToDate => panic!("expected Available"),
        }
    }

    // 2. Skip prerelease flag, semver prerelease, equal, and older versions.
    for (version, prerelease) in [
        ("0.2.0", true),
        ("0.2.0-rc.1", false),
        ("0.1.0", false),
        ("0.0.9", false),
    ] {
        let manifest = sample_manifest(version, prerelease);
        let outcome = evaluate_manifest(
            &manifest,
            "0.1.0",
            InstallKind::WindowsInstaller,
            Some("x64"),
        )
        .expect("comparison should succeed");
        assert_eq!(
            outcome,
            ManifestCheckOutcome::UpToDate,
            "version={version} prerelease={prerelease}"
        );
    }

    // 3. Reject unsupported schema version.
    let mut bad_schema = sample_manifest("0.2.0", false);
    bad_schema.schema_version = 2;
    assert!(
        evaluate_manifest(
            &bad_schema,
            "0.1.0",
            InstallKind::WindowsInstaller,
            Some("x64")
        )
        .is_err()
    );

    // 4. Reject non-HTTPS, loopback HTTP, empty host, and credentialed release_url in prod.
    for bad_release_url in [
        "http://github.com/1gcat/wslc-gui/releases/tag/v0.2.0",
        "http://127.0.0.1:8080/releases/tag/v0.2.0",
        "http://localhost:8080/releases/tag/v0.2.0",
        "http://[::1]:8080/releases/tag/v0.2.0",
        "https://user:pass@github.com/1gcat/wslc-gui/releases/tag/v0.2.0",
        "https://user@github.com/1gcat/wslc-gui/releases/tag/v0.2.0",
        "https://@github.com/1gcat/wslc-gui/releases/tag/v0.2.0",
        "https:@github.com/1gcat/wslc-gui/releases/tag/v0.2.0",
        "https:/@github.com/1gcat/wslc-gui/releases/tag/v0.2.0",
        "https://\\no-host",
        "https:///no-host",
        "file:///C:/evil.exe",
    ] {
        let mut m = sample_manifest("0.2.0", false);
        m.release_url = bad_release_url.to_owned();
        assert!(
            evaluate_manifest(&m, "0.1.0", InstallKind::WindowsInstaller, Some("x64")).is_err(),
            "release_url `{bad_release_url}` must be rejected"
        );
    }

    // 5. Degrade installer_asset to None on insecure URL, wrong filename, size 0, bad hash, or bad arch.
    let mut bad_asset_url = sample_manifest("0.2.0", false);
    bad_asset_url
        .assets
        .get_mut("windows-x64-installer")
        .unwrap()
        .url = "http://github.com/1gcat/wslc-gui/releases/download/v0.2.0/wslc-gui-0.2.0-windows-x64-setup.exe".to_owned();
    assert!(matches!(
        evaluate_manifest(
            &bad_asset_url,
            "0.1.0",
            InstallKind::WindowsInstaller,
            Some("x64")
        )
        .unwrap(),
        ManifestCheckOutcome::Available(ReleaseInfo {
            installer_asset: None,
            ..
        })
    ));

    let mut cred_asset_url = sample_manifest("0.2.0", false);
    cred_asset_url
        .assets
        .get_mut("windows-x64-installer")
        .unwrap()
        .url = "https://token@github.com/1gcat/wslc-gui/releases/download/v0.2.0/wslc-gui-0.2.0-windows-x64-setup.exe".to_owned();
    assert!(matches!(
        evaluate_manifest(
            &cred_asset_url,
            "0.1.0",
            InstallKind::WindowsInstaller,
            Some("x64")
        )
        .unwrap(),
        ManifestCheckOutcome::Available(ReleaseInfo {
            installer_asset: None,
            ..
        })
    ));

    let mut wrong_name = sample_manifest("0.2.0", false);
    wrong_name
        .assets
        .get_mut("windows-x64-installer")
        .unwrap()
        .name = "../wslc-gui-0.2.0-windows-x64-setup.exe".to_owned();
    assert!(matches!(
        evaluate_manifest(
            &wrong_name,
            "0.1.0",
            InstallKind::WindowsInstaller,
            Some("x64")
        )
        .unwrap(),
        ManifestCheckOutcome::Available(ReleaseInfo {
            installer_asset: None,
            ..
        })
    ));

    let mut zero_size = sample_manifest("0.2.0", false);
    zero_size
        .assets
        .get_mut("windows-x64-installer")
        .unwrap()
        .size = 0;
    assert!(matches!(
        evaluate_manifest(
            &zero_size,
            "0.1.0",
            InstallKind::WindowsInstaller,
            Some("x64")
        )
        .unwrap(),
        ManifestCheckOutcome::Available(ReleaseInfo {
            installer_asset: None,
            ..
        })
    ));

    let mut bad_sha = sample_manifest("0.2.0", false);
    bad_sha
        .assets
        .get_mut("windows-x64-installer")
        .unwrap()
        .sha256 = "not-hex".to_owned();
    assert!(matches!(
        evaluate_manifest(
            &bad_sha,
            "0.1.0",
            InstallKind::WindowsInstaller,
            Some("x64")
        )
        .unwrap(),
        ManifestCheckOutcome::Available(ReleaseInfo {
            installer_asset: None,
            ..
        })
    ));

    assert!(matches!(
        evaluate_manifest(&valid, "0.1.0", InstallKind::WindowsInstaller, Some("x86")).unwrap(),
        ManifestCheckOutcome::Available(ReleaseInfo {
            installer_asset: None,
            ..
        })
    ));

    // 6. Exact schema parity check against xtask/src/manifest.rs JSON shape.
    let xtask_json = r#"{
      "schema_version": 1,
      "version": "0.2.0",
      "tag_name": "v0.2.0",
      "prerelease": false,
      "published_at": "2026-12-24T12:00:00Z",
      "release_url": "https://github.com/1gcat/wslc-gui/releases/tag/v0.2.0",
      "notes": "Initial release",
      "assets": {
        "windows-x64-installer": {
          "name": "wslc-gui-0.2.0-windows-x64-setup.exe",
          "url": "https://github.com/1gcat/wslc-gui/releases/download/v0.2.0/wslc-gui-0.2.0-windows-x64-setup.exe",
          "size": 12345678,
          "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        }
      }
    }"#;
    let parsed: UpdateManifest = serde_json::from_str(xtask_json).expect("deserialize xtask json");
    assert_eq!(parsed.schema_version, 1);
    assert_eq!(parsed.published_at, "2026-12-24T12:00:00Z");
    assert!(matches!(
        evaluate_manifest(&parsed, "0.1.0", InstallKind::WindowsInstaller, Some("x64")).unwrap(),
        ManifestCheckOutcome::Available(ReleaseInfo {
            installer_asset: Some(_),
            ..
        })
    ));
}

#[tokio::test]
async fn startup_failure_silently_reverts_to_idle_while_manual_enters_failed() {
    // Allocate a port and immediately drop the listener so connections fail deterministically.
    let dead_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = dead_listener.local_addr().unwrap();
    drop(dead_listener);
    let dead_url = format!("http://{dead_addr}/latest.json");

    let dir = tempfile::tempdir().unwrap();
    let updater = Arc::new(UpdateManager::new_for_test(
        "0.1.0",
        InstallKind::WindowsInstaller,
        Some("x64"),
        vec![dead_url],
        dir.path().to_path_buf(),
    ));
    let host = Arc::new(RecordingHost::default());
    let ui = Arc::new(RecordingUi::default());

    // Startup failure reverts silently to Idle with zero notifications.
    updater.check_for_updates(CheckTrigger::Startup, host.clone(), ui.clone());
    wait_until(|| matches!(updater.snapshot(), UpdateState::Idle) && ui.count() >= 2).await;
    assert!(host.toasts().is_empty());
    assert!(host.tray_updates().is_empty());
    assert!(!updater.has_available_update());

    // Manual failure enters Failed { stage: Check, release: None }, clears tray, no toast.
    let wakes_before = ui.count();
    updater.check_for_updates(CheckTrigger::Manual, host.clone(), ui.clone());
    wait_until(|| matches!(updater.snapshot(), UpdateState::Failed { .. })).await;
    match updater.snapshot() {
        UpdateState::Failed {
            stage,
            message,
            release,
        } => {
            assert_eq!(stage, UpdateFailureStage::Check);
            assert!(!message.is_empty());
            assert!(release.is_none());
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    assert!(ui.count() > wakes_before);
    assert_eq!(host.tray_updates(), vec![None]);
    assert!(host.toasts().is_empty());

    // Startup check finding a newer release updates tray and emits one Update toast.
    let payload = b"setup-payload".to_vec();
    let server = StubServer::start(vec![(
        "/latest.json".to_owned(),
        StubResponse::Fixed {
            status: 200,
            reason: "OK",
            content_type: "application/json",
            body: manifest_json_for_loopback(
                "0.2.0",
                "https://example.invalid/s.exe".to_owned(),
                &payload,
            )
            .into_bytes(),
        },
    )])
    .await;
    let ok_updater = Arc::new(UpdateManager::new_for_test(
        "0.1.0",
        InstallKind::WindowsInstaller,
        Some("x64"),
        vec![server.url("/latest.json")],
        dir.path().to_path_buf(),
    ));
    let ok_host = Arc::new(RecordingHost::default());
    let ok_ui = Arc::new(RecordingUi::default());

    ok_updater.check_for_updates(CheckTrigger::Startup, ok_host.clone(), ok_ui.clone());
    wait_until(|| matches!(ok_updater.snapshot(), UpdateState::Available(_))).await;
    assert_eq!(ok_host.tray_updates(), vec![Some("0.2.0".to_owned())]);
    let toasts = ok_host.toasts();
    assert_eq!(toasts.len(), 1);
    assert_eq!(toasts[0].0, NotifyCategory::Update);
    assert!(toasts[0].1.contains("0.2.0") || toasts[0].2.contains("0.2.0"));
    assert!(ok_updater.has_available_update());

    // Startup re-entrancy guard: ignored when state is no longer Idle.
    let hits_before = server.hits();
    ok_updater.check_for_updates(CheckTrigger::Startup, ok_host.clone(), ok_ui.clone());
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(server.hits(), hits_before);

    // Manual check on UpToDate transitions cleanly and clears tray.
    let same_updater = Arc::new(UpdateManager::new_for_test(
        "0.2.0",
        InstallKind::WindowsInstaller,
        Some("x64"),
        vec![server.url("/latest.json")],
        dir.path().to_path_buf(),
    ));
    let same_host = Arc::new(RecordingHost::default());
    let same_ui = Arc::new(RecordingUi::default());
    same_updater.check_for_updates(CheckTrigger::Manual, same_host.clone(), same_ui.clone());
    wait_until(|| matches!(same_updater.snapshot(), UpdateState::UpToDate { .. })).await;
    assert_eq!(same_host.tray_updates(), vec![None]);
    assert!(same_host.toasts().is_empty());

    // Fallback across endpoints succeeds when first returns 500 (via new_for_test loopback policy),
    // while public fetch_latest_manifest rejects loopback HTTP under the production HTTPS-only policy.
    let fallback_server = StubServer::start(vec![
        (
            "/fail.json".to_owned(),
            StubResponse::Fixed {
                status: 500,
                reason: "Internal Server Error",
                content_type: "text/plain",
                body: Vec::new(),
            },
        ),
        (
            "/ok.json".to_owned(),
            StubResponse::Fixed {
                status: 200,
                reason: "OK",
                content_type: "application/json",
                body: serde_json::to_vec(&sample_manifest("0.3.0", false)).unwrap(),
            },
        ),
    ])
    .await;
    assert!(
        fetch_latest_manifest(
            &reqwest::Client::new(),
            &[fallback_server.url("/ok.json")],
            "0.1.0",
        )
        .await
        .is_err(),
        "public fetch_latest_manifest must reject plain http endpoints"
    );
    let fb_updater = Arc::new(UpdateManager::new_for_test(
        "0.1.0",
        InstallKind::WindowsInstaller,
        Some("x64"),
        vec![
            fallback_server.url("/fail.json"),
            fallback_server.url("/ok.json"),
        ],
        dir.path().to_path_buf(),
    ));
    let fb_host = Arc::new(RecordingHost::default());
    let fb_ui = Arc::new(RecordingUi::default());
    fb_updater.check_for_updates(CheckTrigger::Manual, fb_host, fb_ui);
    wait_until(|| matches!(fb_updater.snapshot(), UpdateState::Available(_))).await;
    match fb_updater.snapshot() {
        UpdateState::Available(info) => assert_eq!(info.version, "0.3.0"),
        other => panic!("expected Available(0.3.0), got {other:?}"),
    }
}

#[tokio::test]
async fn download_verifies_exact_size_and_sha256_reuses_valid_cache_and_cleans_part_on_cancel() {
    let valid_payload = vec![0x5A_u8; 32 * 1024];
    let short_payload = b"too-short".to_vec();
    let oversized_payload = vec![0x7B_u8; 1024];

    let server = StubServer::start(vec![
        (
            "/valid.exe".to_owned(),
            StubResponse::Fixed {
                status: 200,
                reason: "OK",
                content_type: "application/octet-stream",
                body: valid_payload.clone(),
            },
        ),
        (
            "/short.exe".to_owned(),
            StubResponse::Fixed {
                status: 200,
                reason: "OK",
                content_type: "application/octet-stream",
                body: short_payload,
            },
        ),
        (
            "/oversized.exe".to_owned(),
            StubResponse::Fixed {
                status: 200,
                reason: "OK",
                content_type: "application/octet-stream",
                body: oversized_payload,
            },
        ),
        (
            "/slow.exe".to_owned(),
            StubResponse::Chunked {
                chunk_size: 1024,
                chunk_count: 30,
                delay: Duration::from_millis(60),
                byte: b's',
                declared_length: Some(30 * 1024),
            },
        ),
        (
            "/throttled.exe".to_owned(),
            StubResponse::Chunked {
                chunk_size: 512,
                chunk_count: 10,
                delay: Duration::from_millis(12),
                byte: b't',
                declared_length: Some(10 * 512),
            },
        ),
    ])
    .await;

    let client = reqwest::Client::new();
    let dir = tempfile::tempdir().unwrap();
    let part_path = |name: &str| dir.path().join(format!("{name}.part"));

    // 1. Tampered SHA-256 -> HashMismatch, .part deleted, final .exe absent.
    let bad_hash_asset = wslc_core::updater::InstallerAsset {
        name: "wslc-gui-0.2.0-windows-x64-setup.exe".to_owned(),
        download_url: server.url("/valid.exe"),
        size: valid_payload.len() as u64,
        sha256: "f".repeat(64),
    };
    let err = download_verified_installer(
        &client,
        &bad_hash_asset,
        dir.path(),
        CancellationToken::new(),
        |_| {},
    )
    .await
    .expect_err("hash mismatch must fail");
    assert!(matches!(err, DownloadError::HashMismatch { .. }));
    assert!(!part_path(&bad_hash_asset.name).exists());
    assert!(!dir.path().join(&bad_hash_asset.name).exists());

    // 2a. Short response -> SizeMismatch, .part deleted.
    let short_asset = wslc_core::updater::InstallerAsset {
        name: "wslc-gui-0.2.0-windows-x64-setup.exe".to_owned(),
        download_url: server.url("/short.exe"),
        size: 128,
        sha256: sha256_hex(&[0_u8; 128]),
    };
    let err = download_verified_installer(
        &client,
        &short_asset,
        dir.path(),
        CancellationToken::new(),
        |_| {},
    )
    .await
    .expect_err("short size must fail");
    assert!(matches!(err, DownloadError::SizeMismatch { .. }));
    assert!(!part_path(&short_asset.name).exists());
    assert!(!dir.path().join(&short_asset.name).exists());

    // 2b. Oversized response (> asset.size) -> aborted with SizeMismatch, .part deleted.
    let oversized_asset = wslc_core::updater::InstallerAsset {
        name: "wslc-gui-0.2.0-windows-x64-setup.exe".to_owned(),
        download_url: server.url("/oversized.exe"),
        size: 64,
        sha256: sha256_hex(&[0_u8; 64]),
    };
    let err = download_verified_installer(
        &client,
        &oversized_asset,
        dir.path(),
        CancellationToken::new(),
        |_| {},
    )
    .await
    .expect_err("oversized body must fail");
    assert!(matches!(err, DownloadError::SizeMismatch { .. }));
    assert!(!part_path(&oversized_asset.name).exists());
    assert!(!dir.path().join(&oversized_asset.name).exists());

    // Stale artifact cleanup preserves unrelated subdirectories.
    let stale_exe = dir.path().join("wslc-gui-0.1.0-windows-x64-setup.exe");
    let stale_part = dir.path().join("wslc-gui-0.1.0-windows-x64-setup.exe.part");
    let stale_sig = dir.path().join("ready-old.sig");
    let keep_subdir = dir.path().join("keep-dir");
    std::fs::write(&stale_exe, b"old").unwrap();
    std::fs::write(&stale_part, b"part").unwrap();
    std::fs::write(&stale_sig, b"sig").unwrap();
    std::fs::create_dir(&keep_subdir).unwrap();

    // 3. Valid download -> verified .exe, .part deleted, second call reuses cache with 0 HTTP requests.
    let valid_asset = wslc_core::updater::InstallerAsset {
        name: "wslc-gui-0.2.0-windows-x64-setup.exe".to_owned(),
        download_url: server.url("/valid.exe"),
        size: valid_payload.len() as u64,
        sha256: sha256_hex(&valid_payload),
    };
    let mut progress_points = Vec::new();
    let final_path = download_verified_installer(
        &client,
        &valid_asset,
        dir.path(),
        CancellationToken::new(),
        |p| progress_points.push(p),
    )
    .await
    .expect("valid download should succeed");

    assert_eq!(final_path, dir.path().join(&valid_asset.name));
    assert_eq!(std::fs::read(&final_path).unwrap(), valid_payload);
    assert!(!part_path(&valid_asset.name).exists());
    assert!(!stale_exe.exists());
    assert!(!stale_part.exists());
    assert!(!stale_sig.exists());
    assert!(keep_subdir.is_dir());
    assert_eq!(
        progress_points.last().unwrap().downloaded_bytes,
        valid_payload.len() as u64
    );

    let hits_before_reuse = server.hits();
    let reused_path = download_verified_installer(
        &client,
        &valid_asset,
        dir.path(),
        CancellationToken::new(),
        |_| {},
    )
    .await
    .expect("valid cache should be reused");
    assert_eq!(reused_path, final_path);
    assert_eq!(server.hits(), hits_before_reuse);

    // Same-size tampered cache must NOT be reused.
    std::fs::write(&final_path, vec![0xEE_u8; valid_payload.len()]).unwrap();
    let repaired_path = download_verified_installer(
        &client,
        &valid_asset,
        dir.path(),
        CancellationToken::new(),
        |_| {},
    )
    .await
    .expect("tampered cache should trigger redownload");
    assert_eq!(server.hits(), hits_before_reuse + 1);
    assert_eq!(std::fs::read(&repaired_path).unwrap(), valid_payload);

    // 4. Cancellation mid-stream -> Cancelled, .part deleted.
    let slow_asset = wslc_core::updater::InstallerAsset {
        name: "wslc-gui-0.3.0-windows-x64-setup.exe".to_owned(),
        download_url: server.url("/slow.exe"),
        size: 30 * 1024,
        sha256: "b".repeat(64),
    };
    let cancel = CancellationToken::new();
    let cancel_trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(110)).await;
        cancel_trigger.cancel();
    });
    let err = download_verified_installer(&client, &slow_asset, dir.path(), cancel, |_| {})
        .await
        .expect_err("cancelled download must return Cancelled");
    assert!(matches!(err, DownloadError::Cancelled));
    assert!(!part_path(&slow_asset.name).exists());

    // 5. Progress callbacks are throttled to 150 ms while always emitting final completion.
    let throttled_payload = vec![b't'; 10 * 512];
    let throttled_asset = wslc_core::updater::InstallerAsset {
        name: "wslc-gui-0.4.0-windows-x64-setup.exe".to_owned(),
        download_url: server.url("/throttled.exe"),
        size: throttled_payload.len() as u64,
        sha256: sha256_hex(&throttled_payload),
    };
    let mut throttled_events = Vec::new();
    download_verified_installer(
        &client,
        &throttled_asset,
        dir.path(),
        CancellationToken::new(),
        |p| throttled_events.push(p),
    )
    .await
    .expect("throttled download should succeed");
    assert!(
        throttled_events.len() <= 3,
        "expected throttled progress callbacks, got {}",
        throttled_events.len()
    );
    assert_eq!(
        throttled_events.last().unwrap().downloaded_bytes,
        throttled_payload.len() as u64
    );
}

#[tokio::test]
async fn portable_install_kind_never_sets_installer_asset_and_disables_auto_install() {
    assert!(!InstallKind::WindowsPortable.supports_auto_install());
    assert!(InstallKind::WindowsInstaller.supports_auto_install());
    assert_eq!(
        InstallKind::WindowsPortable.asset_key("x64"),
        "windows-x64-portable"
    );
    assert_eq!(
        InstallKind::WindowsInstaller.asset_key("arm64"),
        "windows-arm64-installer"
    );

    let manifest = sample_manifest("0.2.0", false);
    let outcome = evaluate_manifest(
        &manifest,
        "0.1.0",
        InstallKind::WindowsPortable,
        Some("x64"),
    )
    .expect("portable evaluation should succeed");
    let release = match outcome {
        ManifestCheckOutcome::Available(info) => {
            assert!(info.installer_asset.is_none());
            info
        }
        ManifestCheckOutcome::UpToDate => panic!("expected Available"),
    };

    let updater = Arc::new(UpdateManager::with_initial_state(
        InstallKind::WindowsPortable,
        UpdateState::Available(release),
    ));
    let host = Arc::new(RecordingHost::default());
    let ui = Arc::new(RecordingUi::default());
    updater.download_and_install(host.clone(), ui.clone());
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(matches!(updater.snapshot(), UpdateState::Available(_)));
    assert!(host.launched_installers().is_empty());
}

#[tokio::test]
async fn download_and_install_cancels_cleanly_and_hands_off_on_verified_download() {
    let payload = b"verified-installer-payload".to_vec();
    let server = StubServer::start(vec![
        (
            "/slow.exe".to_owned(),
            StubResponse::Chunked {
                chunk_size: 1024,
                chunk_count: 30,
                delay: Duration::from_millis(60),
                byte: b'k',
                declared_length: Some(30 * 1024),
            },
        ),
        (
            "/good.exe".to_owned(),
            StubResponse::Fixed {
                status: 200,
                reason: "OK",
                content_type: "application/octet-stream",
                body: payload.clone(),
            },
        ),
        (
            "/fail.exe".to_owned(),
            StubResponse::Fixed {
                status: 500,
                reason: "Internal Server Error",
                content_type: "text/plain",
                body: Vec::new(),
            },
        ),
    ])
    .await;

    let slow_manifest = {
        let mut m = sample_manifest("0.2.0", false);
        let asset = m.assets.get_mut("windows-x64-installer").unwrap();
        asset.url = server.url("/slow.exe");
        asset.size = 30 * 1024;
        asset.sha256 = "d".repeat(64);
        serde_json::to_vec(&m).unwrap()
    };
    let good_manifest = manifest_json_for_loopback("0.2.0", server.url("/good.exe"), &payload);
    let fail_manifest = manifest_json_for_loopback("0.2.0", server.url("/fail.exe"), &payload);

    let manifest_server = StubServer::start(vec![
        (
            "/slow.json".to_owned(),
            StubResponse::Fixed {
                status: 200,
                reason: "OK",
                content_type: "application/json",
                body: slow_manifest,
            },
        ),
        (
            "/good.json".to_owned(),
            StubResponse::Fixed {
                status: 200,
                reason: "OK",
                content_type: "application/json",
                body: good_manifest.into_bytes(),
            },
        ),
        (
            "/fail.json".to_owned(),
            StubResponse::Fixed {
                status: 200,
                reason: "OK",
                content_type: "application/json",
                body: fail_manifest.into_bytes(),
            },
        ),
    ])
    .await;

    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(RecordingHost::default());
    let ui = Arc::new(RecordingUi::default());

    // 1. Cancel during download_and_install returns cleanly to Available (not Failed).
    let cancel_updater = Arc::new(UpdateManager::new_for_test(
        "0.1.0",
        InstallKind::WindowsInstaller,
        Some("x64"),
        vec![manifest_server.url("/slow.json")],
        dir.path().to_path_buf(),
    ));
    cancel_updater.check_for_updates(CheckTrigger::Manual, host.clone(), ui.clone());
    wait_until(|| matches!(cancel_updater.snapshot(), UpdateState::Available(_))).await;
    cancel_updater.download_and_install(host.clone(), ui.clone());
    wait_until(|| matches!(cancel_updater.snapshot(), UpdateState::Downloading { .. })).await;
    // Re-entrancy guard: check_for_updates is ignored while downloading.
    let hits_while_downloading = manifest_server.hits();
    cancel_updater.check_for_updates(CheckTrigger::Manual, host.clone(), ui.clone());
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(manifest_server.hits(), hits_while_downloading);
    cancel_updater.cancel_download();
    wait_until(|| matches!(cancel_updater.snapshot(), UpdateState::Available(_))).await;
    assert!(host.launched_installers().is_empty());

    // 2. Download failure enters Failed { stage: Download, release: Some(_) }.
    let dl_fail_dir = tempfile::tempdir().unwrap();
    let dl_fail_updater = Arc::new(UpdateManager::new_for_test(
        "0.1.0",
        InstallKind::WindowsInstaller,
        Some("x64"),
        vec![manifest_server.url("/fail.json")],
        dl_fail_dir.path().to_path_buf(),
    ));
    dl_fail_updater.check_for_updates(CheckTrigger::Manual, host.clone(), ui.clone());
    wait_until(|| matches!(dl_fail_updater.snapshot(), UpdateState::Available(_))).await;
    dl_fail_updater.download_and_install(host.clone(), ui.clone());
    wait_until(|| matches!(dl_fail_updater.snapshot(), UpdateState::Failed { .. })).await;
    match dl_fail_updater.snapshot() {
        UpdateState::Failed {
            stage,
            message,
            release,
        } => {
            assert_eq!(stage, UpdateFailureStage::Download);
            assert!(message.contains("500"));
            assert!(release.is_some());
        }
        other => panic!("expected Download failure, got {other:?}"),
    }
    assert!(dl_fail_updater.has_available_update());

    // 3. Complete download transitions to Installing and calls launch_installer_and_exit.
    let good_updater = Arc::new(UpdateManager::new_for_test(
        "0.1.0",
        InstallKind::WindowsInstaller,
        Some("x64"),
        vec![manifest_server.url("/good.json")],
        dir.path().to_path_buf(),
    ));
    good_updater.check_for_updates(CheckTrigger::Manual, host.clone(), ui.clone());
    wait_until(|| matches!(good_updater.snapshot(), UpdateState::Available(_))).await;
    good_updater.download_and_install(host.clone(), ui.clone());
    wait_until(|| matches!(good_updater.snapshot(), UpdateState::Installing { .. })).await;
    wait_until(|| host.launched_installers().len() == 1).await;
    assert_eq!(
        host.launched_installers()[0],
        dir.path().join("wslc-gui-0.2.0-windows-x64-setup.exe")
    );

    // 4. Installer launch error enters Failed { stage: Install, release: Some(_) }.
    let fail_host = Arc::new(RecordingHost::default());
    fail_host.fail_launch.store(true, Ordering::Release);
    let fail_updater = Arc::new(UpdateManager::new_for_test(
        "0.1.0",
        InstallKind::WindowsInstaller,
        Some("x64"),
        vec![manifest_server.url("/good.json")],
        dir.path().to_path_buf(),
    ));
    fail_updater.check_for_updates(CheckTrigger::Manual, fail_host.clone(), ui.clone());
    wait_until(|| matches!(fail_updater.snapshot(), UpdateState::Available(_))).await;
    fail_updater.download_and_install(fail_host.clone(), ui.clone());
    wait_until(|| matches!(fail_updater.snapshot(), UpdateState::Failed { .. })).await;
    match fail_updater.snapshot() {
        UpdateState::Failed {
            stage,
            message,
            release,
        } => {
            assert_eq!(stage, UpdateFailureStage::Install);
            assert!(message.contains("simulated launch failure"));
            assert!(release.is_some());
        }
        other => panic!("expected Install failure, got {other:?}"),
    }
    assert!(fail_updater.has_available_update());
}

#[tokio::test]
async fn late_cancel_and_immediate_cancel_never_launch_installer() {
    struct CancelOnWakeUi {
        target: Mutex<Option<Arc<UpdateManager>>>,
        match_downloaded: u64,
        cancelled: AtomicBool,
    }

    impl UiNotifier for CancelOnWakeUi {
        fn wake(&self) {
            if self.cancelled.load(Ordering::Acquire) {
                return;
            }
            let Some(updater) = self.target.lock().clone() else {
                return;
            };
            if let UpdateState::Downloading {
                downloaded_bytes, ..
            } = updater.snapshot()
                && downloaded_bytes == self.match_downloaded
            {
                self.cancelled.store(true, Ordering::Release);
                updater.cancel_download();
            }
        }
    }

    // Sub-case A: cancel fired synchronously on the very first wake after entering Downloading
    // (proves cancel token is registered before `state` becomes Downloading).
    let slow_server = StubServer::start(vec![(
        "/slow.exe".to_owned(),
        StubResponse::Chunked {
            chunk_size: 1024,
            chunk_count: 30,
            delay: Duration::from_millis(60),
            byte: b'z',
            declared_length: Some(30 * 1024),
        },
    )])
    .await;
    let slow_manifest = {
        let mut m = sample_manifest("0.2.0", false);
        let asset = m.assets.get_mut("windows-x64-installer").unwrap();
        asset.url = slow_server.url("/slow.exe");
        asset.size = 30 * 1024;
        asset.sha256 = "d".repeat(64);
        serde_json::to_vec(&m).unwrap()
    };
    let payload = b"cached-verified-installer".to_vec();
    let good_manifest = manifest_json_for_loopback(
        "0.2.0",
        "https://example.invalid/s.exe".to_owned(),
        &payload,
    );
    let manifest_server = StubServer::start(vec![
        (
            "/slow.json".to_owned(),
            StubResponse::Fixed {
                status: 200,
                reason: "OK",
                content_type: "application/json",
                body: slow_manifest,
            },
        ),
        (
            "/cached.json".to_owned(),
            StubResponse::Fixed {
                status: 200,
                reason: "OK",
                content_type: "application/json",
                body: good_manifest.into_bytes(),
            },
        ),
    ])
    .await;

    let slow_dir = tempfile::tempdir().unwrap();
    let host = Arc::new(RecordingHost::default());
    let plain_ui = Arc::new(RecordingUi::default());
    let imm_updater = Arc::new(UpdateManager::new_for_test(
        "0.1.0",
        InstallKind::WindowsInstaller,
        Some("x64"),
        vec![manifest_server.url("/slow.json")],
        slow_dir.path().to_path_buf(),
    ));
    imm_updater.check_for_updates(CheckTrigger::Manual, host.clone(), plain_ui.clone());
    wait_until(|| matches!(imm_updater.snapshot(), UpdateState::Available(_))).await;

    let imm_ui = Arc::new(CancelOnWakeUi {
        target: Mutex::new(Some(imm_updater.clone())),
        match_downloaded: 0,
        cancelled: AtomicBool::new(false),
    });
    imm_updater.download_and_install(host.clone(), imm_ui.clone());
    wait_until(|| matches!(imm_updater.snapshot(), UpdateState::Available(_))).await;
    assert!(imm_ui.cancelled.load(Ordering::Acquire));
    assert!(host.launched_installers().is_empty());

    // Sub-case B: late cancel fired inside the final completion progress callback on a verified
    // cached file — guaranteed to return `Ok(path)` from `download_verified_installer` with
    // `cancel.is_cancelled() == true`, and must revert to Available without launching installer.
    let cache_dir = tempfile::tempdir().unwrap();
    let cached_path = cache_dir
        .path()
        .join("wslc-gui-0.2.0-windows-x64-setup.exe");
    std::fs::write(&cached_path, &payload).unwrap();

    let late_updater = Arc::new(UpdateManager::new_for_test(
        "0.1.0",
        InstallKind::WindowsInstaller,
        Some("x64"),
        vec![manifest_server.url("/cached.json")],
        cache_dir.path().to_path_buf(),
    ));
    late_updater.check_for_updates(CheckTrigger::Manual, host.clone(), plain_ui.clone());
    wait_until(|| matches!(late_updater.snapshot(), UpdateState::Available(_))).await;

    let late_ui = Arc::new(CancelOnWakeUi {
        target: Mutex::new(Some(late_updater.clone())),
        match_downloaded: payload.len() as u64,
        cancelled: AtomicBool::new(false),
    });
    late_updater.download_and_install(host.clone(), late_ui.clone());
    wait_until(|| {
        late_ui.cancelled.load(Ordering::Acquire)
            && matches!(late_updater.snapshot(), UpdateState::Available(_))
    })
    .await;
    // Allow any stray follow-up transition to surface if the guard failed.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(matches!(late_updater.snapshot(), UpdateState::Available(_)));
    assert!(host.launched_installers().is_empty());
}
