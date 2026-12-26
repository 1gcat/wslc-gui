use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use wslc_driver::{
    CapabilityProbe, CliWslcDriver, CommandSpec, DriverError, ExecCommandOptions, ExecResult,
    HelpRunner, ProcessExecutor, PruneOptions, REMOTE_PROBE_TIMEOUT, REMOTE_START_TIMEOUT,
    RemoteBridge, RemoteMode, RemoteRunner, RemoteStatus, RunContainerOptions, SessionTarget,
    WslcDriver, is_remote_volume, mode_from_env, shell_quote,
};

#[derive(Debug, Clone)]
struct RecordedSpec {
    program: PathBuf,
    args: Vec<String>,
    timeout: Duration,
}

type Responder = Box<dyn Fn(&CommandSpec) -> Result<ExecResult, DriverError> + Send + Sync>;

struct StubRunner {
    calls: Mutex<Vec<RecordedSpec>>,
    responses: Mutex<VecDeque<Result<ExecResult, DriverError>>>,
    responder: Mutex<Option<Responder>>,
    delay: Mutex<Duration>,
}

impl StubRunner {
    fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            responses: Mutex::new(VecDeque::new()),
            responder: Mutex::new(None),
            delay: Mutex::new(Duration::ZERO),
        }
    }

    fn push_ok(&self, stdout: &str) {
        self.responses.lock().push_back(Ok(ok_result(stdout)));
    }

    fn push_exit(&self, code: Option<i32>, stderr: &str) {
        self.responses.lock().push_back(Ok(ExecResult {
            exit_code: code,
            stdout: String::new(),
            stderr: stderr.to_owned(),
            stdout_truncated: false,
            stderr_truncated: false,
        }));
    }

    fn push_err(&self, err: DriverError) {
        self.responses.lock().push_back(Err(err));
    }

    fn set_responder<F>(&self, f: F)
    where
        F: Fn(&CommandSpec) -> Result<ExecResult, DriverError> + Send + Sync + 'static,
    {
        *self.responder.lock() = Some(Box::new(f));
    }

    fn set_delay(&self, delay: Duration) {
        *self.delay.lock() = delay;
    }

    fn calls(&self) -> Vec<RecordedSpec> {
        self.calls.lock().clone()
    }

    fn clear_calls(&self) {
        self.calls.lock().clear();
    }
}

#[async_trait]
impl RemoteRunner for StubRunner {
    async fn run(&self, spec: CommandSpec) -> Result<ExecResult, DriverError> {
        self.calls.lock().push(RecordedSpec {
            program: spec.program.clone(),
            args: spec.args.clone(),
            timeout: spec.timeout,
        });

        let delay = *self.delay.lock();
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }

        if let Some(next) = self.responses.lock().pop_front() {
            next
        } else if let Some(ref responder) = *self.responder.lock() {
            responder(&spec)
        } else {
            Ok(ok_result(""))
        }
    }
}

fn ok_result(stdout: &str) -> ExecResult {
    ExecResult {
        exit_code: Some(0),
        stdout: stdout.to_owned(),
        stderr: String::new(),
        stdout_truncated: false,
        stderr_truncated: false,
    }
}

fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

struct StaticHelpRunner;

#[async_trait]
impl HelpRunner for StaticHelpRunner {
    async fn run(&self, _exe: &Path, args: &[String]) -> Result<ExecResult, DriverError> {
        let stdout = if args == ["--version"] {
            "wslc 3.0.5.0"
        } else if args == ["container", "run", "--help"]
            || args == ["container", "create", "--help"]
        {
            "  -d  --detach  detach\n      --name  name\n"
        } else {
            ""
        };
        Ok(ok_result(stdout))
    }
}

/// Creates a fake Windows `.cmd` shim that appends its invocation args to `log_path`
/// and prints JSON `[]` for `volume list` (or custom JSON when `volumes_json` is set).
#[cfg(windows)]
fn create_fake_wslc_cmd(dir: &Path, log_path: &Path, volumes_json: &str) -> PathBuf {
    let script_path = dir.join("fake-wslc.cmd");
    let escaped_log = log_path.display().to_string();
    let script = format!(
        "@echo off\r\n\
echo %*>>\"{escaped_log}\"\r\n\
echo %* | findstr /C:\"volume list\" >nul\r\n\
if not errorlevel 1 (\r\n\
  echo {volumes_json}\r\n\
  exit /b 0\r\n\
)\r\n\
echo fake-ok\r\n\
exit /b 0\r\n"
    );
    std::fs::write(&script_path, script).unwrap();
    script_path
}

fn read_cmd_log(log_path: &Path) -> Vec<String> {
    match std::fs::read_to_string(log_path) {
        Ok(content) => content
            .lines()
            .map(|l| l.trim().to_owned())
            .filter(|l| !l.is_empty())
            .collect(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(err) => panic!("failed reading fake wslc log: {err}"),
    }
}

fn make_bridge(remote: Arc<StubRunner>, native: Arc<StubRunner>, mode: RemoteMode) -> RemoteBridge {
    RemoteBridge::with_runners(
        PathBuf::from("wslc.exe"),
        PathBuf::from("wsl.exe"),
        remote,
        native,
        mode,
    )
}

#[tokio::test]
async fn blocks_raw_deletion_of_wslcr_volume_when_remote_unavailable() {
    let remote = Arc::new(StubRunner::new());
    let native = Arc::new(StubRunner::new());
    // Probe exits non-zero -> conclusive Unavailable.
    remote.push_exit(Some(1), "wslc not found in distro");

    let bridge = make_bridge(remote.clone(), native.clone(), RemoteMode::Auto);
    assert_eq!(bridge.status(), RemoteStatus::Unprobed);

    let err = bridge
        .remove_volume_safe(&SessionTarget::Default, "wslcr_deadbeef", false)
        .await
        .unwrap_err();
    assert!(
        matches!(err, DriverError::UnsafeRemoteVolumeOp { ref volume, .. } if volume == "wslcr_deadbeef"),
        "expected UnsafeRemoteVolumeOp, got {err:?}"
    );
    assert_eq!(bridge.status(), RemoteStatus::Unavailable);
    assert_eq!(remote.calls().len(), 1, "only probe should have run");
    assert!(
        native.calls().is_empty(),
        "zero native commands must run when blocking wslcr_* deletion"
    );

    // Subsequent attempt uses cached Unavailable status without re-probing.
    let err2 = bridge
        .remove_volume_safe(&SessionTarget::Default, "wslcr_cafebabe", false)
        .await
        .unwrap_err();
    assert!(matches!(err2, DriverError::UnsafeRemoteVolumeOp { .. }));
    assert_eq!(remote.calls().len(), 1);
    assert!(native.calls().is_empty());
}

#[tokio::test]
async fn blocks_raw_deletion_of_wslcr_volume_on_named_session() {
    let remote = Arc::new(StubRunner::new());
    let native = Arc::new(StubRunner::new());
    // First make wslc-remote conclusively Available on Default.
    remote.push_ok("");
    remote.push_ok("started");

    let bridge = make_bridge(remote.clone(), native.clone(), RemoteMode::Auto);
    bridge
        .run_lifecycle_aware(
            &SessionTarget::Default,
            &svec(&["container", "start", "c1"]),
        )
        .await
        .unwrap();
    assert_eq!(bridge.status(), RemoteStatus::Available { distro: None });

    remote.clear_calls();
    native.clear_calls();

    let err = bridge
        .remove_volume_safe(
            &SessionTarget::Named("work".to_owned()),
            "wslcr_deadbeef",
            false,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, DriverError::UnsafeRemoteVolumeOp { ref volume, ref reason }
            if volume == "wslcr_deadbeef" && reason.contains("--session")),
        "expected UnsafeRemoteVolumeOp mentioning --session, got {err:?}"
    );
    assert!(
        remote.calls().is_empty(),
        "must not route named session through wslc-remote"
    );
    assert!(
        native.calls().is_empty(),
        "must not run native deletion on wslcr_* volume"
    );
}

#[tokio::test]
async fn routes_wslcr_volume_removal_and_default_start_through_wslc_remote_when_available() {
    let remote = Arc::new(StubRunner::new());
    let native = Arc::new(StubRunner::new());
    remote.push_ok(""); // probe
    remote.push_ok("removed"); // volume remove
    remote.push_ok("started"); // container start

    let bridge = make_bridge(remote.clone(), native.clone(), RemoteMode::Auto);

    let rm_res = bridge
        .remove_volume_safe(&SessionTarget::Default, "wslcr_deadbeef", false)
        .await
        .unwrap();
    assert_eq!(rm_res.stdout, "removed");

    let start_res = bridge
        .run_lifecycle_aware(
            &SessionTarget::Default,
            &svec(&["container", "start", "web"]),
        )
        .await
        .unwrap();
    assert_eq!(start_res.stdout, "started");

    assert!(native.calls().is_empty());

    let calls = remote.calls();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].program, PathBuf::from("wsl.exe"));
    assert_eq!(calls[0].timeout, REMOTE_PROBE_TIMEOUT);
    assert_eq!(
        calls[0].args,
        svec(&[
            "--",
            "bash",
            "-lc",
            "command -v wslc >/dev/null 2>&1 && wslc _help >/dev/null 2>&1",
        ])
    );

    assert_eq!(calls[1].program, PathBuf::from("wsl.exe"));
    assert_eq!(calls[1].timeout, REMOTE_START_TIMEOUT);
    assert_eq!(
        calls[1].args,
        svec(&[
            "--",
            "bash",
            "-lc",
            "exec wslc 'volume' 'remove' 'wslcr_deadbeef'",
        ])
    );

    assert_eq!(calls[2].program, PathBuf::from("wsl.exe"));
    assert_eq!(calls[2].timeout, REMOTE_START_TIMEOUT);
    assert_eq!(
        calls[2].args,
        svec(&["--", "bash", "-lc", "exec wslc 'container' 'start' 'web'"])
    );

    // Verify explicit distro passes `-d <distro>` before `--`.
    let remote_d = Arc::new(StubRunner::new());
    let native_d = Arc::new(StubRunner::new());
    remote_d.push_ok("");
    remote_d.push_ok("restarted");
    let bridge_d = make_bridge(
        remote_d.clone(),
        native_d.clone(),
        RemoteMode::Distro("Ubuntu-24.04".to_owned()),
    );
    bridge_d
        .run_lifecycle_aware(
            &SessionTarget::Default,
            &svec(&["container", "restart", "--timeout", "10", "it's"]),
        )
        .await
        .unwrap();
    assert_eq!(
        bridge_d.status(),
        RemoteStatus::Available {
            distro: Some("Ubuntu-24.04".to_owned())
        }
    );
    let d_calls = remote_d.calls();
    assert_eq!(
        d_calls[0].args,
        svec(&[
            "-d",
            "Ubuntu-24.04",
            "--",
            "bash",
            "-lc",
            "command -v wslc >/dev/null 2>&1 && wslc _help >/dev/null 2>&1",
        ])
    );
    assert_eq!(
        d_calls[1].args,
        svec(&[
            "-d",
            "Ubuntu-24.04",
            "--",
            "bash",
            "-lc",
            "exec wslc 'container' 'restart' '--timeout' '10' 'it'\\''s'",
        ])
    );
}

#[tokio::test]
async fn probe_timeout_refuses_silent_native_fallback() {
    let remote = Arc::new(StubRunner::new());
    let native = Arc::new(StubRunner::new());
    remote.push_err(DriverError::Timeout);

    let bridge = make_bridge(remote.clone(), native.clone(), RemoteMode::Auto);
    let err = bridge
        .run_lifecycle_aware(
            &SessionTarget::Default,
            &svec(&["container", "start", "c1"]),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, DriverError::RemoteProbeFailed(_)),
        "expected RemoteProbeFailed, got {err:?}"
    );
    assert_eq!(
        bridge.status(),
        RemoteStatus::Unprobed,
        "timeout must not be cached"
    );
    assert!(
        native.calls().is_empty(),
        "must never silently fall back to native wslc.exe on probe timeout"
    );

    // Next attempt retries the probe instead of hitting a stale cache.
    remote.push_ok("");
    remote.push_ok("started");
    let res = bridge
        .run_lifecycle_aware(
            &SessionTarget::Default,
            &svec(&["container", "start", "c1"]),
        )
        .await
        .unwrap();
    assert_eq!(res.stdout, "started");
    assert_eq!(bridge.status(), RemoteStatus::Available { distro: None });
    assert!(native.calls().is_empty());
}

#[tokio::test]
async fn spawn_error_and_missing_exit_code_do_not_cache_probe_and_refuse_fallback() {
    let remote = Arc::new(StubRunner::new());
    let native = Arc::new(StubRunner::new());
    remote.push_err(DriverError::Io(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "wsl.exe missing",
    )));
    remote.push_exit(None, "terminated by signal");
    remote.push_ok("");
    remote.push_ok("ok");

    let bridge = make_bridge(remote.clone(), native.clone(), RemoteMode::Auto);

    let err1 = bridge
        .remove_volume_safe(&SessionTarget::Default, "plain_vol", false)
        .await
        .unwrap_err();
    assert!(matches!(err1, DriverError::RemoteProbeFailed(_)));
    assert_eq!(bridge.status(), RemoteStatus::Unprobed);
    assert!(native.calls().is_empty());

    let err2 = bridge
        .remove_volume_safe(&SessionTarget::Default, "plain_vol", false)
        .await
        .unwrap_err();
    assert!(matches!(err2, DriverError::RemoteProbeFailed(_)));
    assert_eq!(bridge.status(), RemoteStatus::Unprobed);
    assert!(native.calls().is_empty());

    // Third attempt succeeds conclusively.
    let res = bridge
        .remove_volume_safe(&SessionTarget::Default, "plain_vol", false)
        .await
        .unwrap();
    assert_eq!(res.stdout, "ok");
    assert_eq!(bridge.status(), RemoteStatus::Available { distro: None });
    assert!(native.calls().is_empty());
}

#[cfg(windows)]
#[tokio::test]
async fn container_run_and_create_never_route_through_remote_bridge() {
    let dir = tempfile::tempdir().unwrap();
    let log_path = dir.path().join("native.log");
    let fake_wslc = create_fake_wslc_cmd(dir.path(), &log_path, "[]");

    let remote = Arc::new(StubRunner::new());
    let native = Arc::new(StubRunner::new());
    // Seed Available status by running one start first.
    remote.push_ok("");
    remote.push_ok("started");

    let bridge = make_bridge(remote.clone(), native.clone(), RemoteMode::Auto);
    bridge
        .run_lifecycle_aware(
            &SessionTarget::Default,
            &svec(&["container", "start", "c0"]),
        )
        .await
        .unwrap();
    assert_eq!(bridge.status(), RemoteStatus::Available { distro: None });
    remote.clear_calls();

    // Direct RemoteBridge calls for run/create must bypass wslc-remote.
    bridge
        .run_lifecycle_aware(
            &SessionTarget::Default,
            &svec(&["container", "run", "-d", "alpine"]),
        )
        .await
        .unwrap();
    bridge
        .run_lifecycle_aware(
            &SessionTarget::Default,
            &svec(&["container", "create", "alpine"]),
        )
        .await
        .unwrap();
    assert!(remote.calls().is_empty());
    assert_eq!(native.calls().len(), 2);

    // CliWslcDriver container_run and container_create must always call native wslc_exe.
    let probe = CapabilityProbe::with_runner(Arc::new(StaticHelpRunner));
    let driver =
        CliWslcDriver::new(fake_wslc, ProcessExecutor::noop(), probe).with_remote_bridge(bridge);

    let opts = RunContainerOptions {
        image: "alpine:3.20".to_owned(),
        name: Some("web".to_owned()),
        detach: true,
        ..Default::default()
    };
    let _ = driver
        .container_run(&SessionTarget::Default, &opts)
        .await
        .unwrap();
    let _ = driver
        .container_create(&SessionTarget::Default, &opts)
        .await
        .unwrap();

    assert!(
        remote.calls().is_empty(),
        "container_run/container_create must NEVER touch wslc-remote"
    );
    let logged = read_cmd_log(&log_path);
    assert_eq!(logged.len(), 2);
    assert!(logged[0].contains("container run"));
    assert!(logged[1].contains("container create"));
}

#[test]
fn shell_quote_and_is_remote_volume_handle_edge_cases() {
    assert_eq!(shell_quote("volume"), "'volume'");
    assert_eq!(shell_quote("it's"), "'it'\\''s'");
    assert_eq!(shell_quote("a'b'c"), "'a'\\''b'\\''c'");
    assert_eq!(shell_quote(""), "''");
    assert_eq!(shell_quote("$(rm -rf /) `id`"), "'$(rm -rf /) `id`'");
    assert_eq!(shell_quote("path with spaces"), "'path with spaces'");

    assert!(is_remote_volume("wslcr_"));
    assert!(is_remote_volume("wslcr_deadbeef"));
    assert!(!is_remote_volume("wslc_deadbeef"));
    assert!(!is_remote_volume("my_wslcr_vol"));
    assert!(!is_remote_volume(""));
}

#[test]
fn env_overrides_disable_and_select_distro() {
    let empty = |_: &str| None;
    assert_eq!(mode_from_env(empty), RemoteMode::Auto);

    for disabled in ["0", "false", "FALSE", "off", "No", "  0  "] {
        let mode = mode_from_env(|key| match key {
            "WSLC_GUI_REMOTE" => Some(disabled.to_owned()),
            "WSLC_GUI_REMOTE_DISTRO" => Some("Ubuntu".to_owned()),
            _ => None,
        });
        assert_eq!(
            mode,
            RemoteMode::Disabled,
            "expected Disabled for {disabled:?}"
        );
    }

    let distro_mode = mode_from_env(|key| match key {
        "WSLC_GUI_REMOTE" => Some("1".to_owned()),
        "WSLC_GUI_REMOTE_DISTRO" => Some("  Ubuntu-24.04  ".to_owned()),
        _ => None,
    });
    assert_eq!(distro_mode, RemoteMode::Distro("Ubuntu-24.04".to_owned()));

    let blank_distro = mode_from_env(|key| match key {
        "WSLC_GUI_REMOTE_DISTRO" => Some("   ".to_owned()),
        _ => None,
    });
    assert_eq!(blank_distro, RemoteMode::Auto);
}

#[tokio::test]
async fn concurrent_probes_coalesce_into_single_invocation() {
    let remote = Arc::new(StubRunner::new());
    let native = Arc::new(StubRunner::new());
    remote.set_delay(Duration::from_millis(40));
    remote.set_responder(|spec| {
        if spec
            .args
            .last()
            .is_some_and(|arg| arg.contains("command -v wslc"))
        {
            Ok(ok_result(""))
        } else {
            Ok(ok_result("started"))
        }
    });

    let bridge = make_bridge(remote.clone(), native.clone(), RemoteMode::Auto);
    let mut handles = Vec::new();
    for i in 0..8 {
        let b = bridge.clone();
        handles.push(tokio::spawn(async move {
            b.run_lifecycle_aware(
                &SessionTarget::Default,
                &svec(&["container", "start", &format!("c{i}")]),
            )
            .await
        }));
    }

    for h in handles {
        h.await.unwrap().unwrap();
    }

    let probe_calls = remote
        .calls()
        .into_iter()
        .filter(|c| c.args.last().is_some_and(|a| a.contains("command -v wslc")))
        .count();
    assert_eq!(
        probe_calls, 1,
        "concurrent probes must coalesce into one probe"
    );
    assert!(native.calls().is_empty());
}

#[tokio::test]
async fn set_mode_resets_cache_and_disables_probing() {
    let remote = Arc::new(StubRunner::new());
    let native = Arc::new(StubRunner::new());
    remote.push_ok("");
    remote.push_ok("started");

    let bridge = make_bridge(remote.clone(), native.clone(), RemoteMode::Auto);
    bridge
        .run_lifecycle_aware(
            &SessionTarget::Default,
            &svec(&["container", "start", "c1"]),
        )
        .await
        .unwrap();
    assert_eq!(bridge.status(), RemoteStatus::Available { distro: None });

    // Switching to Disabled clears availability and routes lifecycle ops natively without probing.
    bridge.set_mode(RemoteMode::Disabled);
    assert_eq!(bridge.status(), RemoteStatus::Disabled);
    remote.clear_calls();
    bridge
        .run_lifecycle_aware(
            &SessionTarget::Default,
            &svec(&["container", "start", "c1"]),
        )
        .await
        .unwrap();
    assert!(remote.calls().is_empty());
    assert_eq!(native.calls().len(), 1);

    // Switching to explicit distro resets status to Unprobed and triggers fresh probe.
    bridge.set_mode(RemoteMode::Distro("Debian".to_owned()));
    assert_eq!(bridge.status(), RemoteStatus::Unprobed);
    remote.push_ok("");
    remote.push_ok("started");
    bridge
        .run_lifecycle_aware(
            &SessionTarget::Default,
            &svec(&["container", "start", "c1"]),
        )
        .await
        .unwrap();
    assert_eq!(
        bridge.status(),
        RemoteStatus::Available {
            distro: Some("Debian".to_owned())
        }
    );
    assert_eq!(remote.calls().len(), 2);
}

#[tokio::test]
async fn prune_volumes_safe_and_force_unsafe_raw_enforce_wslcr_guards() {
    let remote = Arc::new(StubRunner::new());
    let native = Arc::new(StubRunner::new());
    remote.push_exit(Some(1), "not installed");

    let bridge = make_bridge(remote.clone(), native.clone(), RemoteMode::Auto);

    // all=true with wslcr_* volumes and unavailable remote -> blocked.
    let err = bridge
        .prune_volumes_safe(&SessionTarget::Default, true, true, false)
        .await
        .unwrap_err();
    assert!(matches!(err, DriverError::UnsafeRemoteVolumeOp { .. }));
    assert!(native.calls().is_empty());

    // force_unsafe_raw=true overrides block explicitly.
    let _ = bridge
        .prune_volumes_safe(&SessionTarget::Default, true, true, true)
        .await
        .unwrap();
    assert_eq!(native.calls().len(), 1);
    assert_eq!(native.calls()[0].args, svec(&["volume", "prune", "--all"]));

    // all=false never routes through wslc-remote and runs native directly.
    remote.clear_calls();
    native.clear_calls();
    let _ = bridge
        .prune_volumes_safe(&SessionTarget::Default, false, true, false)
        .await
        .unwrap();
    assert!(remote.calls().is_empty());
    assert_eq!(native.calls().len(), 1);
    assert_eq!(native.calls()[0].args, svec(&["volume", "prune"]));

    // Named session with force_unsafe_raw=true passes --session prefix to native wslc.
    native.clear_calls();
    let _ = bridge
        .remove_volume_safe(
            &SessionTarget::Named("work".to_owned()),
            "wslcr_deadbeef",
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        native.calls()[0].args,
        svec(&["--session", "work", "volume", "remove", "wslcr_deadbeef"])
    );

    // Available remote routes default `volume prune --all` through wslc-remote.
    let remote2 = Arc::new(StubRunner::new());
    let native2 = Arc::new(StubRunner::new());
    remote2.push_ok("");
    remote2.push_ok("pruned");
    let bridge2 = make_bridge(remote2.clone(), native2.clone(), RemoteMode::Auto);
    let res = bridge2
        .prune_volumes_safe(&SessionTarget::Default, true, true, false)
        .await
        .unwrap();
    assert_eq!(res.stdout, "pruned");
    assert!(native2.calls().is_empty());
    assert_eq!(
        remote2.calls()[1].args,
        svec(&["--", "bash", "-lc", "exec wslc 'volume' 'prune' '--all'"])
    );

    // Named session with wslcr_* volumes blocks prune --all even when remote is Available.
    let err_named = bridge2
        .prune_volumes_safe(&SessionTarget::Named("work".to_owned()), true, true, false)
        .await
        .unwrap_err();
    assert!(matches!(
        err_named,
        DriverError::UnsafeRemoteVolumeOp { .. }
    ));
    assert!(native2.calls().is_empty());
}

#[cfg(windows)]
#[tokio::test]
async fn cli_driver_volume_prune_checks_volumes_and_guards_wslcr() {
    let dir = tempfile::tempdir().unwrap();
    let log_path = dir.path().join("native.log");
    let fake_wslc = create_fake_wslc_cmd(dir.path(), &log_path, r#"[{"Name":"wslcr_shared"}]"#);

    let remote = Arc::new(StubRunner::new());
    let native = Arc::new(StubRunner::new());
    remote.push_exit(Some(1), "missing");
    let bridge = make_bridge(remote.clone(), native, RemoteMode::Auto);

    let probe = CapabilityProbe::with_runner(Arc::new(StaticHelpRunner));
    let driver =
        CliWslcDriver::new(fake_wslc, ProcessExecutor::noop(), probe).with_remote_bridge(bridge);

    // Default session with wslcr_shared present and remote unavailable -> blocked.
    let err = driver
        .volume_prune(
            &SessionTarget::Default,
            &PruneOptions {
                all: true,
                filters: Vec::new(),
                force: true,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, DriverError::UnsafeRemoteVolumeOp { .. }));

    // Only `volume list --format json` ran; `volume prune` must NOT have executed.
    let logged = read_cmd_log(&log_path);
    assert_eq!(logged.len(), 1);
    assert!(logged[0].contains("volume list"));

    // Non-`--all` prune runs native directly without calling `volume list`.
    let _ = driver
        .volume_prune(
            &SessionTarget::Default,
            &PruneOptions {
                all: false,
                filters: Vec::new(),
                force: true,
            },
        )
        .await
        .unwrap();
    let logged = read_cmd_log(&log_path);
    assert_eq!(logged.len(), 2);
    assert!(logged[1].contains("volume prune"));
    assert!(!logged[1].contains("--all"));

    // Named session with wslcr_shared present blocks prune --all even when remote is Available.
    let remote2 = Arc::new(StubRunner::new());
    let native2 = Arc::new(StubRunner::new());
    remote2.push_ok(""); // probe
    remote2.push_ok("pruned via remote"); // default volume prune --all --force
    let bridge2 = make_bridge(remote2.clone(), native2, RemoteMode::Auto);
    let probe2 = CapabilityProbe::with_runner(Arc::new(StaticHelpRunner));
    let fake_wslc2 = dir.path().join("fake-wslc.cmd");
    let driver2 =
        CliWslcDriver::new(fake_wslc2, ProcessExecutor::noop(), probe2).with_remote_bridge(bridge2);

    let pruned = driver2
        .volume_prune(
            &SessionTarget::Default,
            &PruneOptions {
                all: true,
                filters: Vec::new(),
                force: true,
            },
        )
        .await
        .unwrap();
    assert_eq!(pruned.stdout, "pruned via remote");
    assert_eq!(
        remote2.calls()[1].args,
        svec(&[
            "--",
            "bash",
            "-lc",
            "exec wslc 'volume' 'prune' '--all' '--force'",
        ])
    );

    let err_named = driver2
        .volume_prune(
            &SessionTarget::Named("work".to_owned()),
            &PruneOptions {
                all: true,
                filters: Vec::new(),
                force: true,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err_named,
        DriverError::UnsafeRemoteVolumeOp { .. }
    ));
    let logged_after = read_cmd_log(&log_path);
    assert_eq!(
        logged_after.len(),
        4,
        "only volume list calls may run natively"
    );
    assert!(logged_after[2].contains("volume list"));
    assert!(logged_after[3].contains("volume list"));
}

#[cfg(windows)]
#[tokio::test]
async fn restore_shares_for_exec_routes_on_default_and_gates_cli_exec_variants() {
    let dir = tempfile::tempdir().unwrap();
    let log_path = dir.path().join("native.log");
    let fake_wslc = create_fake_wslc_cmd(dir.path(), &log_path, "[]");

    let remote = Arc::new(StubRunner::new());
    let native = Arc::new(StubRunner::new());
    remote.push_ok(""); // probe
    remote.push_ok("revived"); // restore_shares_for_exec for container_exec
    let bridge = make_bridge(remote.clone(), native, RemoteMode::Auto);

    let probe = CapabilityProbe::with_runner(Arc::new(StaticHelpRunner));
    let driver = CliWslcDriver::new(fake_wslc, ProcessExecutor::noop(), probe)
        .with_remote_bridge(bridge.clone());

    let exec_opts = ExecCommandOptions {
        container: "app".to_owned(),
        command: svec(&["echo", "hi"]),
        ..Default::default()
    };
    let _ = driver
        .container_exec(&SessionTarget::Default, &exec_opts)
        .await
        .unwrap();
    let calls = remote.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[1].args,
        svec(&["--", "bash", "-lc", "exec wslc 'container' 'start' 'app'"])
    );
    let logged = read_cmd_log(&log_path);
    assert_eq!(logged.len(), 1);
    assert!(logged[0].contains("container exec"));

    // Named session skips remote share revival completely.
    remote.clear_calls();
    let _ = driver
        .container_exec(&SessionTarget::Named("work".to_owned()), &exec_opts)
        .await
        .unwrap();
    assert!(remote.calls().is_empty());

    // container_exec_interactive invokes restore_shares_for_exec before launching terminal.
    // Failing the remote revival confirms it ran on Default without popping a real terminal.
    remote.push_exit(Some(1), "revival failed");
    let err = driver
        .container_exec_interactive(&SessionTarget::Default, "app", &svec(&["sh"]))
        .unwrap_err();
    assert!(matches!(err, DriverError::NonZeroExit { .. }));
    assert_eq!(remote.calls().len(), 1);
    assert_eq!(
        remote.calls()[0].args,
        svec(&["--", "bash", "-lc", "exec wslc 'container' 'start' 'app'"])
    );

    // Probe timeout on restore_shares_for_exec propagates RemoteProbeFailed.
    bridge.set_mode(RemoteMode::Distro("Ubuntu".to_owned()));
    remote.push_err(DriverError::Timeout);
    let err = bridge
        .restore_shares_for_exec(&SessionTarget::Default, "app")
        .await
        .unwrap_err();
    assert!(matches!(err, DriverError::RemoteProbeFailed(_)));
}

#[tokio::test]
async fn run_lifecycle_aware_defensive_rules_and_non_remote_volume_fallback() {
    let remote = Arc::new(StubRunner::new());
    let native = Arc::new(StubRunner::new());
    remote.push_exit(Some(1), "unavailable");
    let bridge = make_bridge(remote.clone(), native.clone(), RemoteMode::Auto);

    // Non-wslcr volume falls back cleanly to native when remote is unavailable.
    bridge
        .remove_volume_safe(&SessionTarget::Default, "app_data", false)
        .await
        .unwrap();
    assert_eq!(native.calls().len(), 1);
    assert_eq!(
        native.calls()[0].args,
        svec(&["volume", "remove", "app_data"])
    );

    // Direct run_lifecycle_aware with --force on wslcr_* volume is still blocked.
    native.clear_calls();
    let err = bridge
        .run_lifecycle_aware(
            &SessionTarget::Default,
            &svec(&["volume", "remove", "--force", "wslcr_xyz"]),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, DriverError::UnsafeRemoteVolumeOp { .. }));
    assert!(native.calls().is_empty());

    // Caller-supplied --session arg bypasses wslc-remote.
    remote.clear_calls();
    bridge
        .run_lifecycle_aware(
            &SessionTarget::Default,
            &svec(&["--session", "alt", "container", "start", "c1"]),
        )
        .await
        .unwrap();
    assert!(remote.calls().is_empty());
    assert_eq!(native.calls().len(), 1);

    // Caller-supplied --session arg on wslcr_* removal is still blocked.
    native.clear_calls();
    let err_session_rm = bridge
        .run_lifecycle_aware(
            &SessionTarget::Default,
            &svec(&["--session", "alt", "volume", "remove", "wslcr_xyz"]),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err_session_rm,
        DriverError::UnsafeRemoteVolumeOp { .. }
    ));
    assert!(native.calls().is_empty());
}

struct CustomHelpRunner {
    restart_help: String,
}

#[async_trait]
impl HelpRunner for CustomHelpRunner {
    async fn run(&self, _exe: &Path, args: &[String]) -> Result<ExecResult, DriverError> {
        let stdout = if args == ["--version"] {
            "wslc 3.1.0.0"
        } else if args == ["container", "restart", "--help"] {
            &self.restart_help
        } else {
            ""
        };
        Ok(ok_result(stdout))
    }
}

#[tokio::test]
async fn run_lifecycle_aware_fails_closed_on_volume_prune_all() {
    // Unavailable remote on Default blocks --all, -a, and combined short flags (-af).
    let remote = Arc::new(StubRunner::new());
    let native = Arc::new(StubRunner::new());
    remote.push_exit(Some(1), "unavailable");
    let bridge = make_bridge(remote.clone(), native.clone(), RemoteMode::Auto);

    for args in [
        svec(&["volume", "prune", "--all"]),
        svec(&["volume", "prune", "-a"]),
        svec(&["volume", "prune", "-af"]),
        svec(&["volume", "prune", "-fa"]),
    ] {
        let err = bridge
            .run_lifecycle_aware(&SessionTarget::Default, &args)
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                DriverError::UnsafeRemoteVolumeOp { ref volume, ref reason }
                    if volume == "wslcr_*" && reason.contains("prune_volumes_safe")
            ),
            "expected fail-closed UnsafeRemoteVolumeOp for {args:?}, got {err:?}"
        );
    }
    assert!(native.calls().is_empty());

    // `--filter -a` must not false-positive as `--all`; non-`--all` prune runs natively.
    bridge
        .run_lifecycle_aware(
            &SessionTarget::Default,
            &svec(&["volume", "prune", "--filter", "-a"]),
        )
        .await
        .unwrap();
    bridge
        .run_lifecycle_aware(
            &SessionTarget::Default,
            &svec(&["volume", "prune", "--force"]),
        )
        .await
        .unwrap();
    assert_eq!(native.calls().len(), 2);

    // Disabled remote also fails closed on `volume prune --all`.
    bridge.set_mode(RemoteMode::Disabled);
    native.clear_calls();
    let err_disabled = bridge
        .run_lifecycle_aware(
            &SessionTarget::Default,
            &svec(&["volume", "prune", "--all"]),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err_disabled,
        DriverError::UnsafeRemoteVolumeOp { ref volume, .. } if volume == "wslcr_*"
    ));
    assert!(native.calls().is_empty());

    // Available remote routes default `volume prune -af` through wslc-remote.
    let remote_ok = Arc::new(StubRunner::new());
    let native_ok = Arc::new(StubRunner::new());
    remote_ok.push_ok(""); // probe
    remote_ok.push_ok("pruned"); // volume prune -af
    let bridge_ok = make_bridge(remote_ok.clone(), native_ok.clone(), RemoteMode::Auto);
    let res = bridge_ok
        .run_lifecycle_aware(&SessionTarget::Default, &svec(&["volume", "prune", "-af"]))
        .await
        .unwrap();
    assert_eq!(res.stdout, "pruned");
    assert!(native_ok.calls().is_empty());
    assert_eq!(
        remote_ok.calls()[1].args,
        svec(&["--", "bash", "-lc", "exec wslc 'volume' 'prune' '-af'"])
    );

    // Named session and leading `--session` args fail closed even when remote is Available.
    remote_ok.clear_calls();
    for (session, args) in [
        (
            SessionTarget::Named("work".to_owned()),
            svec(&["volume", "prune", "--all"]),
        ),
        (
            SessionTarget::Default,
            svec(&["--session", "alt", "volume", "prune", "--all"]),
        ),
        (
            SessionTarget::Default,
            svec(&["--session=alt", "volume", "prune", "-fa"]),
        ),
    ] {
        let err = bridge_ok
            .run_lifecycle_aware(&session, &args)
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                DriverError::UnsafeRemoteVolumeOp { ref volume, ref reason }
                    if volume == "wslcr_*"
                        && reason.contains("--session")
                        && reason.contains("prune_volumes_safe")
            ),
            "expected named-session UnsafeRemoteVolumeOp for {args:?}, got {err:?}"
        );
    }
    assert!(remote_ok.calls().is_empty());
    assert!(native_ok.calls().is_empty());
}

#[tokio::test]
async fn container_restart_forwards_capability_resolved_time_flag_via_remote() {
    let remote = Arc::new(StubRunner::new());
    let native = Arc::new(StubRunner::new());
    remote.push_ok(""); // probe
    remote.push_ok("restarted");
    let bridge = make_bridge(remote.clone(), native.clone(), RemoteMode::Auto);

    let probe = CapabilityProbe::with_runner(Arc::new(CustomHelpRunner {
        restart_help: "  -t  --time  seconds\n".to_owned(),
    }));
    let driver = CliWslcDriver::new(PathBuf::from("wslc.exe"), ProcessExecutor::noop(), probe)
        .with_remote_bridge(bridge);

    driver
        .container_restart(&SessionTarget::Default, "web", Some(15))
        .await
        .unwrap();

    assert!(native.calls().is_empty());
    assert_eq!(remote.calls().len(), 2);
    assert_eq!(
        remote.calls()[1].args,
        svec(&[
            "--",
            "bash",
            "-lc",
            "exec wslc 'container' 'restart' '--time' '15' 'web'",
        ])
    );

    // When neither --timeout nor --time is advertised, omit the flag on the remote call.
    let remote_none = Arc::new(StubRunner::new());
    let native_none = Arc::new(StubRunner::new());
    remote_none.push_ok(""); // probe
    remote_none.push_ok("restarted");
    let bridge_none = make_bridge(remote_none.clone(), native_none.clone(), RemoteMode::Auto);
    let probe_none = CapabilityProbe::with_runner(Arc::new(CustomHelpRunner {
        restart_help: "  -?  --help  help\n".to_owned(),
    }));
    let driver_none = CliWslcDriver::new(
        PathBuf::from("wslc.exe"),
        ProcessExecutor::noop(),
        probe_none,
    )
    .with_remote_bridge(bridge_none);

    driver_none
        .container_restart(&SessionTarget::Default, "web", Some(15))
        .await
        .unwrap();
    assert!(native_none.calls().is_empty());
    assert_eq!(
        remote_none.calls()[1].args,
        svec(&["--", "bash", "-lc", "exec wslc 'container' 'restart' 'web'"])
    );
}
