use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, SystemTime};

use tempfile::TempDir;
use wslc_core::{
    ActivityCategory, ActivityFilter, ActivityStore, AppConfig, AppPaths, ContainerFilesService,
    CoreError, DiagnosticsExporter, DiagnosticsInput, DiskUsageAnalyzer, FaviconCache,
    FilesBrowseResult, NoopPlatformHost, NoopUiNotifier, NotifyCategory, PlatformHost,
    ReclaimCategory, ReclaimRequest, UiNotifier, UnavailableReason, VolumeUsageStatus,
};
use wslc_driver::{
    ContainerState, ContainerSummary, EngineCapabilities, EngineEvent, EngineEventActor,
    ExecResult, ImageSummary, MockDriver, MockFault, RemoteStatus, ResourceKey, SessionTarget,
    VolumeSummary,
};

fn run_async<F: std::future::Future>(fut: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime")
        .block_on(fut)
}

#[test]
fn host_traits_and_noop_impls_work() {
    let notifier: Arc<dyn UiNotifier> = Arc::new(NoopUiNotifier);
    notifier.wake();

    let host: Arc<dyn PlatformHost> = Arc::new(NoopPlatformHost);
    host.notify_toast(NotifyCategory::Container, "Title", "Body");
    assert!(host.open_url("http://127.0.0.1:8080").is_ok());
    assert!(host.open_path(Path::new(".")).is_ok());
    assert_eq!(host.host_total_memory_bytes(), None);
    host.tray_set_update_available(Some("0.2.0"));
    host.tray_set_update_available(None);
    assert!(
        host.launch_installer_and_exit(Path::new("setup.exe"))
            .is_ok()
    );
}

#[test]
fn file_transfer_guard_rejects_traversal_reserved_names_and_drive_roots() {
    let tmp = TempDir::new().expect("tempdir");
    let dest = tmp.path();

    let bad_names = [
        "",
        "   ",
        ".",
        "..",
        "../../evil.txt",
        "sub/../../evil.txt",
        "sub\\..\\evil.txt",
        "/etc/passwd",
        "\\Windows\\System32\\cmd.exe",
        "C:\\evil.txt",
        "C:/evil.txt",
        "c:evil.txt",
        "\\\\server\\share\\file.txt",
        "CON",
        "con",
        "CON .txt",
        "PRN",
        "prn   .txt",
        "AUX",
        "NUL",
        "NUL.txt",
        "NUL  .log",
        "com1",
        "sub/COM1 .tar.gz",
        "COM9.tar.gz",
        "LPT1",
        "lpt9.log",
        "sub/CON.txt",
        "trailingdot.",
        "trailingspace ",
        "sub/bad./ok.txt",
        "bad<char>.txt",
        "bad:stream.txt",
        "bad|name.txt",
        "bad?name.txt",
        "bad*name.txt",
        "bad\0name.txt",
        "bad\nname.txt",
        "sub//double.txt",
    ];

    for name in bad_names {
        let err = ContainerFilesService::validate_host_download_target(dest, name)
            .expect_err(&format!("expected UnsafeHostPath for `{name:?}`"));
        assert!(
            matches!(err, CoreError::UnsafeHostPath { .. }),
            "expected UnsafeHostPath for `{name:?}`, got {err:?}"
        );
    }

    // Valid relative paths succeed.
    let valid = ContainerFilesService::validate_host_download_target(dest, "logs/app.log")
        .expect("valid relative path");
    assert_eq!(valid, dest.join("logs").join("app.log"));

    // Symlink target rejection (skip gracefully if host lacks symlink privilege).
    let outside = TempDir::new().expect("outside tempdir");
    let outside_file = outside.path().join("secret.txt");
    std::fs::write(&outside_file, b"secret").expect("write outside");
    let link_target = dest.join("escape.txt");
    let link_dir = dest.join("linkdir");

    #[cfg(windows)]
    let file_link_res = std::os::windows::fs::symlink_file(&outside_file, &link_target);
    #[cfg(unix)]
    let file_link_res = std::os::unix::fs::symlink(&outside_file, &link_target);

    if file_link_res.is_ok() {
        let err = ContainerFilesService::validate_host_download_target(dest, "escape.txt")
            .expect_err("expected symlink target to be rejected");
        assert!(matches!(err, CoreError::UnsafeHostPath { .. }));
    }

    #[cfg(windows)]
    let dir_link_res = std::os::windows::fs::symlink_dir(outside.path(), &link_dir);
    #[cfg(unix)]
    let dir_link_res = std::os::unix::fs::symlink(outside.path(), &link_dir);

    if dir_link_res.is_ok() {
        let err = ContainerFilesService::validate_host_download_target(dest, "linkdir/secret.txt")
            .expect_err("expected symlink ancestor to be rejected");
        assert!(matches!(err, CoreError::UnsafeHostPath { .. }));
    }
}

#[test]
fn container_files_service_handles_stopped_noshell_cp_and_preview_cap() {
    run_async(async {
        let tmp = TempDir::new().expect("tempdir");
        let driver = MockDriver::new();
        let service = ContainerFilesService::new();

        driver.state().containers.insert(
            SessionTarget::Default,
            vec![
                ContainerSummary {
                    id: "stopped-1".to_owned(),
                    name: "stopped".to_owned(),
                    image: "alpine".to_owned(),
                    state: ContainerState::Exited,
                    ..Default::default()
                },
                ContainerSummary {
                    id: "distroless-1".to_owned(),
                    name: "distroless".to_owned(),
                    image: "gcr.io/distroless/static".to_owned(),
                    state: ContainerState::Running,
                    ..Default::default()
                },
                ContainerSummary {
                    id: "running-1".to_owned(),
                    name: "running".to_owned(),
                    image: "alpine".to_owned(),
                    state: ContainerState::Running,
                    ..Default::default()
                },
            ],
        );

        // Stopped container -> PathTransferOnly(Stopped) without calling exec.
        let stopped_key = ResourceKey::new(SessionTarget::Default, "stopped-1");
        let browse_stopped = service
            .list_dir_running(&driver, &stopped_key, "/")
            .await
            .expect("stopped browse");
        assert_eq!(
            browse_stopped,
            FilesBrowseResult::PathTransferOnly(UnavailableReason::Stopped)
        );
        assert!(
            !driver
                .recorded_calls()
                .iter()
                .any(|c| c.op == "container_exec")
        );

        // Download & upload still work on stopped container via native container_cp.
        let downloaded = service
            .download_path(&driver, &stopped_key, "/etc/hosts", tmp.path(), "hosts")
            .await
            .expect("download from stopped");
        assert_eq!(downloaded, tmp.path().join("hosts"));

        let upload_src = tmp.path().join("upload.txt");
        std::fs::write(&upload_src, b"hello").expect("write upload");
        service
            .upload_path(&driver, &stopped_key, &upload_src, "/tmp/upload.txt")
            .await
            .expect("upload to stopped");
        // Download & upload with follow_link = true still run normalization & create_dir_all.
        let nested_dl = service
            .download_path_with_options(
                &driver,
                &stopped_key,
                "  /etc/hosts  ",
                tmp.path(),
                "nested/sub/hosts",
                true,
            )
            .await
            .expect("follow_link download creates nested parents");
        assert_eq!(
            nested_dl,
            tmp.path().join("nested").join("sub").join("hosts")
        );
        assert!(tmp.path().join("nested").join("sub").is_dir());

        let bad_nul_dl = service
            .download_path_with_options(
                &driver,
                &stopped_key,
                "/etc/\0hosts",
                tmp.path(),
                "hosts2",
                true,
            )
            .await
            .expect_err("NUL container path must be rejected when follow_link = true");
        assert!(matches!(bad_nul_dl, CoreError::Parse(_)));

        let bad_empty_up = service
            .upload_path_with_options(&driver, &stopped_key, Path::new(""), "/tmp/x", true)
            .await
            .expect_err("empty host path must be rejected when follow_link = true");
        assert!(matches!(bad_empty_up, CoreError::UnsafeHostPath { .. }));

        service
            .upload_path_with_options(
                &driver,
                &stopped_key,
                &upload_src,
                " /tmp/upload2.txt ",
                true,
            )
            .await
            .expect("follow_link upload normalizes container dest");

        assert_eq!(
            driver
                .recorded_calls()
                .iter()
                .filter(|c| c.op == "container_cp")
                .count(),
            4
        );

        // Missing shell -> PathTransferOnly(NoShell).
        driver.state().default_exec_result = ExecResult {
            exit_code: Some(127),
            stdout: String::new(),
            stderr: "sh: not found".to_owned(),
            stdout_truncated: false,
            stderr_truncated: false,
        };
        let distroless_key = ResourceKey::new(SessionTarget::Default, "distroless-1");
        let browse_noshell = service
            .list_dir_running(&driver, &distroless_key, "/")
            .await
            .expect("noshell browse");
        assert_eq!(
            browse_noshell,
            FilesBrowseResult::PathTransferOnly(UnavailableReason::NoShell)
        );

        // Shell-specific missing binary error with non-127 exit code still maps to NoShell.
        driver.state().default_exec_result = ExecResult {
            exit_code: Some(1),
            stdout: String::new(),
            stderr: "exec /bin/sh: no such file or directory".to_owned(),
            stdout_truncated: false,
            stderr_truncated: false,
        };
        let browse_bin_sh = service
            .list_dir_running(&driver, &distroless_key, "/")
            .await
            .expect("missing /bin/sh browse");
        assert_eq!(
            browse_bin_sh,
            FilesBrowseResult::PathTransferOnly(UnavailableReason::NoShell)
        );

        // Unrelated path containing "sh" must NOT be misclassified as NoShell.
        driver.state().default_exec_result = ExecResult {
            exit_code: Some(1),
            stdout: String::new(),
            stderr: "ls: /usr/share/missing: No such file or directory".to_owned(),
            stdout_truncated: false,
            stderr_truncated: false,
        };
        let browse_share_err = service
            .list_dir_running(&driver, &distroless_key, "/usr/share/missing")
            .await
            .expect_err("unrelated /usr/share error must not become NoShell");
        assert!(matches!(browse_share_err, CoreError::Parse(_)));

        // Running listing parses tab-separated entries cleanly (dirs first).
        driver.state().default_exec_result = ExecResult {
            exit_code: Some(0),
            stdout: "f\t12\tzebra.txt\nd\t\tapp\nl\t\tlatest\n".to_owned(),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
        };
        let running_key = ResourceKey::new(SessionTarget::Default, "running-1");
        let browse_ok = service
            .list_dir_running(&driver, &running_key, "/")
            .await
            .expect("running browse");
        match browse_ok {
            FilesBrowseResult::Entries(entries) => {
                assert_eq!(entries.len(), 3);
                assert_eq!(entries[0].name, "app");
                assert!(entries[0].is_dir);
                assert_eq!(entries[1].name, "latest");
                assert!(entries[1].is_symlink);
                assert_eq!(entries[2].name, "zebra.txt");
                assert_eq!(entries[2].size_bytes, Some(12));
            }
            other => panic!("expected Entries, got {other:?}"),
        }

        // Preview caps at 64 KiB and rejects NUL bytes.
        driver.state().default_exec_result = ExecResult {
            exit_code: Some(0),
            stdout: "a".repeat(70_000),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
        };
        let preview = service
            .preview_text_file(&driver, &running_key, "/var/log/big.log")
            .await
            .expect("preview text");
        assert_eq!(preview.content.len(), 64 * 1024);
        assert!(preview.truncated);

        driver.state().default_exec_result = ExecResult {
            exit_code: Some(0),
            stdout: "abc\0def".to_owned(),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
        };
        let bin_err = service
            .preview_text_file(&driver, &running_key, "/bin/busybox")
            .await
            .expect_err("binary preview must fail");
        assert!(matches!(bin_err, CoreError::Parse(_)));
    });
}

#[test]
fn activity_store_scrubs_exec_command_payloads_and_deduplicates_and_caps_500() {
    let tmp = TempDir::new().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().to_path_buf());
    let store = ActivityStore::from_paths(&paths);

    let mut attrs = BTreeMap::new();
    attrs.insert("execID".to_owned(), "exec-99".to_owned());
    attrs.insert("name".to_owned(), "web".to_owned());
    attrs.insert("cmd".to_owned(), "env MY_SECRET=hunter2".to_owned());
    attrs.insert("env".to_owned(), "TOKEN=supersecret".to_owned());

    let exec_event = EngineEvent {
        event_type: "container".to_owned(),
        action: "exec_create: /bin/sh -c MY_SECRET=hunter2".to_owned(),
        actor: EngineEventActor {
            id: "cid-1".to_owned(),
            attributes: attrs.clone(),
        },
        time_unix: Some(1_700_000_000),
        time_nano: Some(1_700_000_000_000_000_001),
        status: Some("exec_create: MY_SECRET=hunter2".to_owned()),
        ..Default::default()
    };

    // Push identical event twice; must deduplicate.
    store.push_engine_event(SessionTarget::Default, exec_event.clone());
    store.push_engine_event(SessionTarget::Default, exec_event);

    let all = store.query(&ActivityFilter::default());
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].action, "exec_create");
    assert_eq!(
        all[0].attributes.get("execID").map(String::as_str),
        Some("exec-99")
    );
    assert!(!all[0].attributes.contains_key("cmd"));
    assert!(!all[0].attributes.contains_key("env"));

    // Verify persisted JSONL omits secrets completely.
    let persisted = std::fs::read_to_string(paths.activity_file()).expect("read activity.jsonl");
    assert!(!persisted.contains("hunter2"));
    assert!(!persisted.contains("supersecret"));
    assert!(!persisted.contains("MY_SECRET"));
    assert_eq!(persisted.lines().count(), 1);

    // Push 520 distinct image events -> rolling cap at 500 entries.
    for i in 0..520_i64 {
        let ev = EngineEvent {
            event_type: "image".to_owned(),
            action: "pull".to_owned(),
            actor: EngineEventActor {
                id: format!("img-{i}"),
                attributes: BTreeMap::new(),
            },
            time_unix: Some(1_700_000_100 + i),
            time_nano: Some(1_700_000_100_000_000_000 + i),
            ..Default::default()
        };
        store.push_engine_event(SessionTarget::Default, ev);
    }

    let capped = store.query(&ActivityFilter::default());
    assert_eq!(capped.len(), 500);
    // Newest first.
    assert_eq!(capped[0].actor_id, "img-519");
    assert_eq!(capped[499].actor_id, "img-20");

    // Category filter & case-insensitive substring query (`img-51` + `img-510..=img-519`).
    let filtered = store.query(&ActivityFilter {
        category: ActivityCategory::Image,
        query: "IMG-51".to_owned(),
        session: None,
    });
    assert_eq!(filtered.len(), 11);

    // Reload from disk preserves capped sanitized state.
    let reloaded = ActivityStore::from_paths(&paths);
    assert_eq!(reloaded.query(&ActivityFilter::default()).len(), 500);

    // Clear removes all entries and rewrites empty JSONL.
    store.clear().expect("clear activity store");
    assert!(store.query(&ActivityFilter::default()).is_empty());
    let after_clear = std::fs::read_to_string(paths.activity_file()).expect("read cleared file");
    assert!(after_clear.is_empty());
}

#[test]
fn diagnostics_exporter_redacts_passwords_tokens_and_proxy_creds() {
    let logs = "\
2026-12-24 INFO Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.secret.sig
2026-12-24 INFO Authorization: Basic dXNlcjpwYXNz
2026-12-24 INFO HTTP_PROXY=https://user:pass@proxy.internal:8443
2026-12-24 INFO git clone https://ghp_secret@github.com/org/repo
2026-12-24 INFO proxy=http://token@proxy:8080
2026-12-24 INFO endpoint=https://user:@host.example/api
2026-12-24 INFO docs=https://github.com/org/@handle
2026-12-24 INFO PASSWORD=super-secret-value
2026-12-24 INFO api_key=\"sk-1234567890abcdef\"
2026-12-24 INFO token=tok_live_987654
-----BEGIN RSA PRIVATE KEY-----
MIIEowIBAAKCAQEAsecretkeybytes
-----END RSA PRIVATE KEY-----
";
    let report = DiagnosticsExporter::build_redacted_report(&DiagnosticsInput {
        app_version: "0.1.0",
        install_kind: "windows-installer",
        os_info: "Windows 11 24H2",
        wslc_version: "wslc 3.0.5.0",
        capabilities: Some(&EngineCapabilities::default()),
        remote_status: &RemoteStatus::Available {
            distro: Some("Ubuntu".to_owned()),
        },
        recent_logs: logs,
    });

    assert!(report.contains("0.1.0"));
    assert!(report.contains("windows-installer"));
    assert!(report.contains("wslc 3.0.5.0"));
    assert!(report.contains("https://***@proxy.internal:8443"));
    assert!(report.contains("https://***@github.com/org/repo"));
    assert!(report.contains("http://***@proxy:8080"));
    assert!(report.contains("https://***@host.example/api"));
    assert!(report.contains("https://github.com/org/@handle"));
    assert!(report.contains("***"));
    assert!(!report.contains("eyJhbGciOiJIUzI1NiJ9"));
    assert!(!report.contains("dXNlcjpwYXNz"));
    assert!(!report.contains("user:pass"));
    assert!(!report.contains("ghp_secret"));
    assert!(!report.contains("http://token@"));
    assert!(!report.contains("super-secret-value"));
    assert!(!report.contains("sk-1234567890abcdef"));
    assert!(!report.contains("tok_live_987654"));
    assert!(!report.contains("MIIEowIBAAKCAQEAsecretkeybytes"));
}

#[test]
fn disk_usage_marks_uninspected_volumes_as_unknown_not_unused() {
    run_async(async {
        let driver = MockDriver::new();
        {
            let mut state = driver.state();
            state.images.insert(
                SessionTarget::Default,
                vec![
                    ImageSummary {
                        id: "img-used".to_owned(),
                        repository: "nginx".to_owned(),
                        tag: "latest".to_owned(),
                        repo_tags: vec!["nginx:latest".to_owned()],
                        size_bytes: Some(1000),
                        ..Default::default()
                    },
                    ImageSummary {
                        id: "img-dangling".to_owned(),
                        repo_tags: vec!["<none>:<none>".to_owned()],
                        size_bytes: Some(2000),
                        ..Default::default()
                    },
                ],
            );
            state.containers.insert(
                SessionTarget::Default,
                vec![
                    ContainerSummary {
                        id: "c-ok".to_owned(),
                        name: "web".to_owned(),
                        image: "nginx:latest".to_owned(),
                        state: ContainerState::Running,
                        size_bytes: Some(500),
                        ..Default::default()
                    },
                    ContainerSummary {
                        id: "c-fail".to_owned(),
                        name: "db".to_owned(),
                        image: "postgres:16".to_owned(),
                        state: ContainerState::Exited,
                        size_bytes: None,
                        ..Default::default()
                    },
                ],
            );
            state.volumes.insert(
                SessionTarget::Default,
                vec![
                    VolumeSummary {
                        name: "vol-attached".to_owned(),
                        driver: "local".to_owned(),
                        size_bytes: Some(400),
                        ..Default::default()
                    },
                    VolumeSummary {
                        name: "wslcr_shared".to_owned(),
                        driver: "local".to_owned(),
                        size_bytes: Some(800),
                        ..Default::default()
                    },
                ],
            );
            // Only c-ok has inspect data; c-fail returns NotFound -> partial inspect failure!
            state.container_inspects.insert(
                ResourceKey::new(SessionTarget::Default, "c-ok"),
                r#"{"Mounts":[{"Type":"volume","Name":"vol-attached"}]}"#.to_owned(),
            );
        }

        let analyzer = DiskUsageAnalyzer::new();
        let report = analyzer
            .analyze(&driver, &[SessionTarget::Default])
            .await
            .expect("disk usage analyze");

        assert!(report.has_unknown_usage);
        assert!(!report.container_sizes_exact);
        assert_eq!(report.total_image_bytes, 3000);
        assert_eq!(report.total_container_writable_bytes, 500);
        assert_eq!(report.dangling_images.len(), 1);
        assert!(report.confirmed_unused_volumes.is_empty());
        assert_eq!(report.unknown_volumes.len(), 1);
        assert_eq!(report.unknown_volumes[0].name, "wslcr_shared");
        assert!(report.unknown_volumes[0].is_remote_nfs);
        assert_eq!(report.unknown_volumes[0].usage, VolumeUsageStatus::Unknown);

        // Now add inspect data for c-fail so inspection is complete -> wslcr_shared is ConfirmedUnused.
        driver.state().container_inspects.insert(
            ResourceKey::new(SessionTarget::Default, "c-fail"),
            r#"{"Mounts":[]}"#.to_owned(),
        );
        let exact_report = analyzer
            .analyze(&driver, &[SessionTarget::Default])
            .await
            .expect("exact analyze");
        assert!(exact_report.unknown_volumes.is_empty());
        assert_eq!(exact_report.confirmed_unused_volumes.len(), 1);
        assert_eq!(
            exact_report.confirmed_unused_volumes[0].name,
            "wslcr_shared"
        );

        // Reclaim volumes delegates through driver.volume_prune and surfaces UnsafeRemoteVolumeOp.
        driver.inject_fault(
            "volume_prune",
            MockFault::UnsafeRemoteVolumeOp {
                volume: "wslcr_shared".to_owned(),
                reason: "protected".to_owned(),
            },
        );
        let summary = analyzer
            .reclaim(
                &driver,
                ReclaimRequest {
                    session: SessionTarget::Default,
                    category: ReclaimCategory::All {
                        include_all_images: false,
                        include_all_volumes: true,
                    },
                    force: true,
                },
            )
            .await
            .expect("reclaim all returns per-category summary");
        assert!(!summary.all_succeeded);
        assert!(
            summary
                .results
                .iter()
                .any(|r| r.category == "volumes" && !r.ok)
        );
    });
}

#[test]
fn activity_store_serializes_concurrent_pushes_and_clear_without_lost_updates() {
    let tmp = TempDir::new().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().to_path_buf());
    let store = Arc::new(ActivityStore::from_paths(&paths));

    let mut handles = Vec::new();
    for worker in 0..4_i64 {
        let store = Arc::clone(&store);
        handles.push(thread::spawn(move || {
            for seq in 0..25_i64 {
                let id = worker * 100 + seq;
                store.push_engine_event(
                    SessionTarget::Default,
                    EngineEvent {
                        event_type: "container".to_owned(),
                        action: "start".to_owned(),
                        actor: EngineEventActor {
                            id: format!("c-{id}"),
                            attributes: BTreeMap::new(),
                        },
                        time_unix: Some(1_700_000_000 + id),
                        time_nano: Some(1_700_000_000_000_000_000 + id),
                        ..Default::default()
                    },
                );
            }
        }));
    }
    for handle in handles {
        handle.join().expect("push worker panicked");
    }

    let in_mem = store.query(&ActivityFilter::default());
    let reloaded = ActivityStore::from_paths(&paths).query(&ActivityFilter::default());
    assert_eq!(in_mem.len(), 100);
    assert_eq!(reloaded.len(), 100);

    // Concurrent clear and push must leave disk identical to in-memory state.
    let store_a = Arc::clone(&store);
    let store_b = Arc::clone(&store);
    let t_clear = thread::spawn(move || store_a.clear().expect("clear"));
    let t_push = thread::spawn(move || {
        for seq in 0..10_i64 {
            let id = 10_000 + seq;
            store_b.push_engine_event(
                SessionTarget::Default,
                EngineEvent {
                    event_type: "image".to_owned(),
                    action: "pull".to_owned(),
                    actor: EngineEventActor {
                        id: format!("after-{id}"),
                        attributes: BTreeMap::new(),
                    },
                    time_unix: Some(1_700_010_000 + seq),
                    time_nano: Some(1_700_010_000_000_000_000 + seq),
                    ..Default::default()
                },
            );
        }
    });
    t_clear.join().expect("clear thread panicked");
    t_push.join().expect("push thread panicked");

    let final_mem = store.query(&ActivityFilter::default());
    let final_disk = ActivityStore::from_paths(&paths).query(&ActivityFilter::default());
    assert_eq!(final_disk, final_mem);
}

#[test]
fn disk_usage_reports_consistent_empty_and_mixed_volume_size_exactness() {
    run_async(async {
        let driver = MockDriver::new();
        let analyzer = DiskUsageAnalyzer::new();

        // Empty session (0 volumes) -> Some(0) and exact on both session and aggregate reports.
        let empty = analyzer
            .analyze(&driver, &[SessionTarget::Default])
            .await
            .expect("empty analyze");
        assert_eq!(empty.sessions.len(), 1);
        assert_eq!(empty.sessions[0].volume_total_bytes, Some(0));
        assert!(empty.sessions[0].volume_sizes_exact);
        assert_eq!(empty.total_volume_bytes, Some(0));
        assert!(empty.volume_sizes_exact);
        assert!(!empty.has_unknown_usage);

        // Mixed known + unknown volume sizes -> partial sum flagged inexact.
        driver.state().volumes.insert(
            SessionTarget::Default,
            vec![
                VolumeSummary {
                    name: "vol-known".to_owned(),
                    driver: "local".to_owned(),
                    size_bytes: Some(400),
                    ..Default::default()
                },
                VolumeSummary {
                    name: "vol-unknown".to_owned(),
                    driver: "local".to_owned(),
                    size_bytes: None,
                    ..Default::default()
                },
            ],
        );
        let mixed = analyzer
            .analyze(&driver, &[SessionTarget::Default])
            .await
            .expect("mixed analyze");
        assert_eq!(mixed.sessions[0].volume_total_bytes, Some(400));
        assert!(!mixed.sessions[0].volume_sizes_exact);
        assert_eq!(mixed.total_volume_bytes, Some(400));
        assert!(!mixed.volume_sizes_exact);
        assert!(mixed.has_unknown_usage);
    });
}

#[test]
fn favicon_cache_enforces_opt_in_loopback_size_limit_and_ttl() {
    run_async(async {
        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::for_root(tmp.path().to_path_buf());
        let cache = FaviconCache::new(&paths).expect("create favicon cache");

        // Disabled by default -> returns Ok(None) without validating/fetching.
        let disabled_cfg = AppConfig::default();
        assert!(!disabled_cfg.favicon_enabled);
        assert_eq!(
            cache
                .fetch(&disabled_cfg, "https://example.com/favicon.ico")
                .await
                .expect("disabled returns None"),
            None
        );

        let enabled_cfg = AppConfig {
            favicon_enabled: true,
            ..Default::default()
        };

        // Non-loopback URLs rejected.
        for bad in [
            "https://example.com/favicon.ico",
            "http://192.168.1.1/favicon.ico",
            "http://169.254.169.254/latest/meta-data",
            "http://0.0.0.0:8080/favicon.ico",
            "file:///C:/Windows/win.ini",
        ] {
            let err = cache
                .fetch(&enabled_cfg, bad)
                .await
                .expect_err(&format!("expected non-loopback rejection for {bad}"));
            assert!(matches!(err, CoreError::Platform(_)));
        }

        // Start a tiny local HTTP server on 127.0.0.1:0.
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);
        let server = thread::spawn(move || {
            for stream in listener.incoming().take(2) {
                let mut stream = stream.expect("accept");
                let mut req_buf = [0_u8; 512];
                let n = stream.read(&mut req_buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&req_buf[..n]);
                hits_bg.fetch_add(1, Ordering::SeqCst);
                if req.contains("/big.ico") {
                    let body = vec![b'x'; 300 * 1024];
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(hdr.as_bytes());
                    let _ = stream.write_all(&body);
                } else {
                    let body = b"ICO-DATA";
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(hdr.as_bytes());
                    let _ = stream.write_all(body);
                }
            }
        });

        let ok_url = format!("http://{addr}/favicon.ico");
        let first = cache
            .fetch(&enabled_cfg, &ok_url)
            .await
            .expect("fetch loopback favicon")
            .expect("Some bytes");
        assert_eq!(first, b"ICO-DATA");
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Second fetch hits disk cache (still only 1 HTTP hit!).
        let second = cache
            .fetch(&enabled_cfg, &ok_url)
            .await
            .expect("cached fetch")
            .expect("Some bytes");
        assert_eq!(second, b"ICO-DATA");
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Oversized response (> 256 KiB) rejected cleanly.
        let big_url = format!("http://{addr}/big.ico");
        let big_err = cache
            .fetch(&enabled_cfg, &big_url)
            .await
            .expect_err("oversized favicon rejected");
        assert!(matches!(big_err, CoreError::Platform(_)));

        // Sanity check cached file mtime is fresh (within 7 days).
        let cache_file = cache.cache_path_for(&ok_url);
        let modified = std::fs::metadata(cache_file)
            .expect("cache metadata")
            .modified()
            .expect("mtime");
        assert!(
            SystemTime::now()
                .duration_since(modified)
                .unwrap_or_default()
                < Duration::from_secs(60)
        );

        let _ = server.join();
    });
}

#[test]
fn disk_usage_strips_localized_banner_from_container_inspect() {
    run_async(async {
        let driver = MockDriver::new();
        {
            let mut state = driver.state();
            state.containers.insert(
                SessionTarget::Default,
                vec![ContainerSummary {
                    id: "c-banner".to_owned(),
                    name: "web".to_owned(),
                    image: "nginx:alpine".to_owned(),
                    state: ContainerState::Running,
                    size_bytes: Some(128),
                    ..Default::default()
                }],
            );
            state.volumes.insert(
                SessionTarget::Default,
                vec![
                    VolumeSummary {
                        name: "vol-in-use".to_owned(),
                        driver: "local".to_owned(),
                        size_bytes: Some(256),
                        ..Default::default()
                    },
                    VolumeSummary {
                        name: "vol-free".to_owned(),
                        driver: "local".to_owned(),
                        size_bytes: Some(64),
                        ..Default::default()
                    },
                ],
            );
            state.container_inspects.insert(
                ResourceKey::new(SessionTarget::Default, "c-banner"),
                "版权所有 (c) Microsoft Corporation。保留所有权利。\r\n有关此产品的隐私信息，请访问 https://aka.ms/privacy。\r\n\r\n[{\"Image\":\"sha256:abc\",\"Mounts\":[{\"Type\":\"volume\",\"Name\":\"vol-in-use\"}]}]".to_owned(),
            );
        }

        let report = DiskUsageAnalyzer::new()
            .analyze(&driver, &[SessionTarget::Default])
            .await
            .expect("disk usage analyze with banner");
        assert_eq!(report.sessions[0].inspect_failures, 0);
        assert!(report.unknown_volumes.is_empty());
        assert_eq!(report.confirmed_unused_volumes.len(), 1);
        assert_eq!(report.confirmed_unused_volumes[0].name, "vol-free");
    });
}

#[test]
fn favicon_cache_resolves_origin_and_falls_back_to_favicon_png() {
    run_async(async {
        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::for_root(tmp.path().to_path_buf());
        let cache = FaviconCache::new(&paths).expect("create favicon cache");
        let enabled_cfg = AppConfig {
            favicon_enabled: true,
            ..Default::default()
        };

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let requested_paths = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
        let paths_bg = Arc::clone(&requested_paths);
        let server = thread::spawn(move || {
            for stream in listener.incoming().take(2) {
                let mut stream = stream.expect("accept");
                let mut buf = [0_u8; 512];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let req_path = req
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("")
                    .to_owned();
                paths_bg.lock().push(req_path.clone());
                if req_path == "/favicon.png" {
                    let body = b"PNG-FALLBACK";
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(hdr.as_bytes());
                    let _ = stream.write_all(body);
                } else {
                    let hdr =
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(hdr.as_bytes());
                }
            }
        });

        // Passing base origin URL must try `/favicon.ico` first, then fall back to `/favicon.png`.
        let origin_url = format!("http://{addr}");
        let bytes = cache
            .fetch(&enabled_cfg, &origin_url)
            .await
            .expect("fallback fetch")
            .expect("Some bytes");
        assert_eq!(bytes, b"PNG-FALLBACK");
        assert_eq!(
            *requested_paths.lock(),
            vec!["/favicon.ico".to_owned(), "/favicon.png".to_owned()]
        );

        let _ = server.join();
    });
}
