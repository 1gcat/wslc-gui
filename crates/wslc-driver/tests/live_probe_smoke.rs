use std::path::PathBuf;

use wslc_driver::{CapabilityProbe, ProcessExecutor};

fn find_wslc_on_path() -> Option<PathBuf> {
    let exe_name = if cfg!(windows) { "wslc.exe" } else { "wslc" };
    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var)
        .map(|dir| dir.join(exe_name))
        .find(|candidate| candidate.is_file())
}

/// Read-only smoke test verifying live `CapabilityProbe` discovery against an installed
/// `wslc.exe` (`--version` and `--help` never boot a WSL VM). Silently skips when `wslc.exe`
/// is not present on `PATH`.
#[tokio::test]
async fn live_wslc_capability_probe_smoke_read_only() {
    let Some(wslc_path) = find_wslc_on_path() else {
        eprintln!("skipping live capability probe smoke test: wslc executable not found on PATH");
        return;
    };

    let probe = CapabilityProbe::new(ProcessExecutor::noop());
    let caps = probe
        .probe(&wslc_path)
        .await
        .expect("read-only CapabilityProbe against local wslc must succeed");

    assert!(
        !caps.raw_version.trim().is_empty(),
        "expected non-empty raw_version from wslc --version"
    );
    assert!(
        !caps.flags.is_empty(),
        "expected discovered flags from wslc --help"
    );
    assert!(
        !caps.subcommands.is_empty(),
        "expected discovered subcommands from wslc --help"
    );

    println!("wslc path: {}", wslc_path.display());
    println!("raw_version: {}", caps.raw_version);
    println!("parsed_version: {:?}", caps.parsed_version);
    println!("subcommands: {:?}", caps.subcommands);
    println!("supports_run_restart: {}", caps.supports_run_restart());
    println!("supports_run_mount: {}", caps.supports_run_mount());
    println!(
        "supports_run_stop_timeout: {}",
        caps.supports_run_stop_timeout()
    );
    println!(
        "supports_run_health_start_interval: {}",
        caps.supports_run_health_start_interval()
    );
    println!("supports_list_size: {}", caps.supports_list_size());
    println!("supports_image_digests: {}", caps.supports_image_digests());
    println!(
        "supports_image_all_tags: {}",
        caps.supports_image_all_tags()
    );
    println!("supports_network_ipv6: {}", caps.supports_network_ipv6());
    println!("supports_events_json: {}", caps.supports_events_json());
    println!(
        "supports_cp_follow_link: {}",
        caps.supports_cp_follow_link()
    );
    println!(
        "supports_container_diff: {}",
        caps.supports_container_diff()
    );
}

/// Live end-to-end read-only check against an already-running `wslc.exe` session.
/// Run manually with: `cargo test -p wslc-driver --test live_probe_smoke -- --ignored --nocapture`
#[tokio::test]
#[ignore = "requires live WSLC daemon outside sandbox"]
async fn live_wslc_session_and_inventory_read_only() {
    use wslc_driver::{
        CliWslcDriver, ListContainersOptions, ListImagesOptions, SessionTarget, WslcDriver,
    };

    let Some(wslc_path) = find_wslc_on_path() else {
        eprintln!("skipping: wslc executable not found on PATH");
        return;
    };

    let executor = ProcessExecutor::noop();
    let probe = CapabilityProbe::new(executor.clone());
    let driver = CliWslcDriver::new(wslc_path, executor, probe);

    let sessions = driver
        .session_list()
        .await
        .expect("live session_list must succeed");
    println!("live sessions: {sessions:?}");
    if sessions.is_empty() {
        println!("no active sessions; stopping without waking idle VM");
        return;
    }

    for session in &sessions {
        let target = if session.is_default {
            SessionTarget::Default
        } else {
            SessionTarget::Named(session.name.clone())
        };
        let containers = driver
            .container_list(
                &target,
                &ListContainersOptions {
                    all: true,
                    size: false,
                    filters: Vec::new(),
                },
            )
            .await
            .expect("live container_list must succeed");
        let images = driver
            .image_list(
                &target,
                &ListImagesOptions {
                    all: false,
                    digests: false,
                    filters: Vec::new(),
                },
            )
            .await
            .expect("live image_list must succeed");
        let volumes = driver
            .volume_list(&target)
            .await
            .expect("live volume_list must succeed");
        let networks = driver
            .network_list(&target)
            .await
            .expect("live network_list must succeed");
        let info = driver
            .info(&target)
            .await
            .expect("live system info must succeed");
        println!(
            "target={target}: containers={} images={} volumes={} networks={} info={info:?}",
            containers.len(),
            images.len(),
            volumes.len(),
            networks.len()
        );
        assert!(
            info.version.is_some(),
            "expected non-empty EngineInfo.version from live wslc"
        );
    }
}

/// Live end-to-end ConPTY streaming smoke test verifying `CliWslcDriver::image_pull_stream`
/// emits live progress chunks BEFORE `wslc.exe image pull` exits.
/// Run manually with: `cargo test -p wslc-driver --test live_probe_smoke live_wslc_conpty_image_pull_streams_progress -- --ignored --nocapture`
#[tokio::test]
#[ignore = "requires live WSLC daemon and network outside sandbox"]
async fn live_wslc_conpty_image_pull_streams_progress() {
    use std::time::Instant;
    use wslc_driver::{CliWslcDriver, PullImageOptions, SessionTarget, WslcDriver};

    let Some(wslc_path) = find_wslc_on_path() else {
        eprintln!("skipping: wslc executable not found on PATH");
        return;
    };

    let image = std::env::var("WSLC_SMOKE_PULL_IMAGE")
        .unwrap_or_else(|_| "docker.1ms.run/library/busybox:latest".to_owned());

    let executor = ProcessExecutor::noop();
    let probe = CapabilityProbe::new(executor.clone());
    let driver = CliWslcDriver::new(wslc_path, executor, probe);

    // Best-effort cleanup before pull so download layers actually stream.
    let _ = driver
        .image_remove(&SessionTarget::Default, &image, true, false)
        .await;

    let started = Instant::now();
    let mut stream = driver
        .image_pull_stream(
            &SessionTarget::Default,
            &PullImageOptions {
                image: image.clone(),
                all_tags: false,
                quiet: false,
            },
        )
        .await
        .expect("image_pull_stream must spawn");

    let mut chunk_count = 0usize;
    let mut first_ms = None;
    let mut saw_downloading = false;
    while let Some(chunk) = stream.next_chunk().await {
        let elapsed_ms = started.elapsed().as_millis();
        if !chunk.text.trim().is_empty() {
            chunk_count += 1;
            if first_ms.is_none() {
                first_ms = Some(elapsed_ms);
            }
            if chunk.text.contains("Downloading") || chunk.text.contains("Pulling") {
                saw_downloading = true;
            }
            println!(
                "[+{elapsed_ms}ms cr={}] {}",
                chunk.carriage_return, chunk.text
            );
        }
    }
    let total_ms = started.elapsed().as_millis();
    let res = stream.finish().await.expect("live pull must succeed");
    println!(
        "FINISHED exit={:?} total={total_ms}ms chunks={chunk_count}",
        res.exit_code
    );

    // Clean up test image afterward.
    let _ = driver
        .image_remove(&SessionTarget::Default, &image, true, false)
        .await;

    assert!(res.success());
    assert!(saw_downloading, "expected live Downloading/Pulling lines");
    let first = first_ms.expect("expected streamed chunks");
    assert!(
        total_ms.saturating_sub(first) >= 200,
        "chunks must stream live BEFORE process exit (first={first}ms, total={total_ms}ms)"
    );
}

/// Live end-to-end smoke test verifying that terminating the default session and
/// calling `CliWslcDriver::session_start(&SessionTarget::Default)` reliably boots
/// the default session back into `session_list()`.
/// Run manually with: `cargo test -p wslc-driver --test live_probe_smoke live_wslc_session_terminate_and_start_roundtrip -- --ignored --nocapture`
#[tokio::test]
#[ignore = "mutates live default WSLC session outside sandbox"]
async fn live_wslc_session_terminate_and_start_roundtrip() {
    use wslc_driver::{CliWslcDriver, SessionTarget, WslcDriver};

    let Some(wslc_path) = find_wslc_on_path() else {
        eprintln!("skipping: wslc executable not found on PATH");
        return;
    };

    let executor = ProcessExecutor::noop();
    let probe = CapabilityProbe::new(executor.clone());
    let driver = CliWslcDriver::new(wslc_path, executor, probe);

    // Ensure default session is active, then terminate it, then restart it.
    driver
        .session_start(&SessionTarget::Default)
        .await
        .expect("initial session_start must succeed");
    let before = driver
        .session_list()
        .await
        .expect("session_list before terminate");
    assert!(
        before.iter().any(|s| s.is_default),
        "expected default session active before terminate, got: {before:?}"
    );

    driver
        .session_terminate(&SessionTarget::Default)
        .await
        .expect("session_terminate must succeed");
    let idle = driver
        .session_list()
        .await
        .expect("session_list while idle");
    assert!(
        !idle.iter().any(|s| s.is_default),
        "expected default session absent after terminate, got: {idle:?}"
    );

    driver
        .session_start(&SessionTarget::Default)
        .await
        .expect("session_start after terminate must succeed");
    let restarted = driver
        .session_list()
        .await
        .expect("session_list after restart");
    assert!(
        restarted.iter().any(|s| s.is_default),
        "expected default session active after restart, got: {restarted:?}"
    );
}
