use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{TimeZone, Utc};
use wslc_driver::codec::{parse_single_or_line, strip_banner_and_parse_list};
use wslc_driver::error::DriverError;
use wslc_driver::exec::{
    CommandSpec, ProcessExecutor, ProcessJobHook, SecretStdin, build_cmd_start_command_line,
    detect_declined_confirmation_prompt, escape_cmd_arg, escape_wt_arg, find_on_path_in,
    format_command_for_log,
};
use wslc_driver::model::{
    ContainerPort, ContainerState, ContainerSummary, EngineInfo, NetworkSummary, PortProtocol,
};

#[test]
fn strips_chinese_copyright_banner_and_parses_ndjson_and_array() {
    let banner = "版权所有 (c) Microsoft Corporation。保留所有权利。\r\n\r\n";

    let array_raw = format!(
        "{banner}[\
            {{\"ID\":\"c1\",\"Names\":[\"/web\"],\"Image\":\"nginx:alpine\",\"State\":\"running\",\"FutureFieldV4\":{{\"nested\":true}}}},\
            {{\"Id\":\"c2\",\"Name\":\"db\",\"Image\":\"postgres:16\",\"State\":\"exited\",\"FutureList\":[1,2,3]}}\
        ]"
    );
    let from_array: Vec<ContainerSummary> = strip_banner_and_parse_list(&array_raw).unwrap();
    assert_eq!(from_array.len(), 2);
    assert_eq!(from_array[0].id, "c1");
    assert_eq!(from_array[0].name, "web");
    assert_eq!(from_array[0].state, ContainerState::Running);
    assert_eq!(from_array[1].id, "c2");
    assert_eq!(from_array[1].name, "db");
    assert_eq!(from_array[1].state, ContainerState::Exited);

    let ndjson_raw = format!(
        "\u{feff}{banner}\
         {{\"ID\":\"c3\",\"Name\":\"/redis\",\"Image\":\"redis:7\",\"State\":\"running\",\"FutureFieldV4\":{{\"nested\":true}}}}\n\
         \n\
         {{\"Container\":\"c4\",\"Name\":\"worker\",\"Image\":\"alpine:3.20\",\"State\":\"created\",\"UnknownNum\":42}}\n"
    );
    let from_ndjson: Vec<ContainerSummary> = strip_banner_and_parse_list(&ndjson_raw).unwrap();
    assert_eq!(from_ndjson.len(), 2);
    assert_eq!(from_ndjson[0].id, "c3");
    assert_eq!(from_ndjson[0].name, "redis");
    assert_eq!(from_ndjson[1].id, "c4");
    assert_eq!(from_ndjson[1].state, ContainerState::Created);

    let single_raw =
        format!("{banner}{{\"ServerVersion\":\"3.0.5\",\"NCPU\":8,\"FutureInfoFlag\":true}}");
    let info: EngineInfo = parse_single_or_line(&single_raw).unwrap();
    assert_eq!(info.version.as_deref(), Some("3.0.5"));
    assert_eq!(info.cpu_count, Some(8));
}

#[test]
fn parses_real_wslc_3_0_5_network_list_string_booleans_and_go_timestamps() {
    let raw = r#"{"CreatedAt":"2026-12-25 00:14:52.576493354 +0000 UTC","Driver":"bridge","ID":"770a0998a4e6","IPv4":"true","IPv6":"false","Internal":"false","Labels":"","Name":"bridge","Scope":"local"}
{"CreatedAt":"2026-12-23 17:25:29.007609175 +0000 UTC","Driver":"host","ID":"4b40929ab87e","IPv4":"true","IPv6":"true","Internal":"true","Labels":"","Name":"host","Scope":"local"}
"#;

    let networks: Vec<NetworkSummary> = strip_banner_and_parse_list(raw).unwrap();
    assert_eq!(networks.len(), 2);
    assert_eq!(networks[0].id, "770a0998a4e6");
    assert_eq!(networks[0].name, "bridge");
    assert_eq!(networks[0].driver, "bridge");
    assert!(!networks[0].internal);
    assert!(!networks[0].ipv6);
    assert_eq!(
        networks[0].created_at,
        Some(
            Utc.with_ymd_and_hms(2026, 12, 25, 0, 14, 52)
                .unwrap()
                .checked_add_signed(chrono::Duration::nanoseconds(576_493_354))
                .unwrap()
        )
    );
    assert!(networks[1].internal);
    assert!(networks[1].ipv6);
}

#[test]
fn parses_real_wslc_3_0_5_nested_system_info_json() {
    let raw = r#"{"Client":{"Direct3DVersion":"1.611.1-81528511","DxCoreVersion":"10.0.26100.1-240331-1435.ge-release","KernelVersion":"6.18.58.1-1","SettingsFile":"C:\\Users\\jy317\\AppData\\Local\\wslc\\settings.yaml","Version":"3.0.5.0","WindowsVersion":"10.0.26300.10253"},"Server":{"SessionManagerVersion":"3.0.5","Sessions":[{"CreatorPid":3992,"ID":1,"Name":"wslc-cli-jy317"}]}}"#;

    let info: EngineInfo = parse_single_or_line(raw).unwrap();
    assert_eq!(info.version.as_deref(), Some("3.0.5.0"));
    assert_eq!(info.kernel_version.as_deref(), Some("6.18.58.1-1"));
    assert_eq!(
        info.operating_system.as_deref(),
        Some("Windows 10.0.26300.10253")
    );
}

#[test]
fn tolerates_legacy_and_string_container_states_and_ports() {
    let legacy_raw = r#"{
        "Id": "abc123",
        "Name": "/api",
        "Image": "myapi:1",
        "State": 2,
        "CreatedAt": 1735000000,
        "Ports": [
            {"HostIP": "0.0.0.0", "HostPort": 8080, "ContainerPort": 80, "Protocol": 6},
            {"HostIp": "127.0.0.1", "HostPort": "5353", "ContainerPort": "53", "Protocol": 17}
        ],
        "Size": "1.5 MiB"
    }"#;
    let legacy: ContainerSummary = parse_single_or_line(legacy_raw).unwrap();
    assert_eq!(legacy.id, "abc123");
    assert_eq!(legacy.name, "api");
    assert_eq!(legacy.state, ContainerState::Running);
    assert_eq!(
        legacy.created_at,
        Some(Utc.timestamp_opt(1_735_000_000, 0).unwrap())
    );
    assert_eq!(legacy.ports.len(), 2);
    assert_eq!(legacy.ports[0].host_port, Some(8080));
    assert_eq!(legacy.ports[0].container_port, Some(80));
    assert_eq!(legacy.ports[0].protocol, PortProtocol::Tcp);
    assert_eq!(legacy.ports[1].protocol, PortProtocol::Udp);
    assert_eq!(legacy.size_bytes, Some(1_572_864));

    let modern_raw = r#"{
        "ID": "def456",
        "Names": ["/web"],
        "Image": "nginx:alpine",
        "State": "running",
        "Created": "2026-12-24T12:00:00Z",
        "Ports": [
            {"host_ip": "0.0.0.0", "host_port": 8443, "container_port": 443, "protocol": "tcp"}
        ],
        "Labels": {"com.wslc-gui.compose.project": "blog"}
    }"#;
    let modern: ContainerSummary = parse_single_or_line(modern_raw).unwrap();
    assert_eq!(modern.id, "def456");
    assert_eq!(modern.name, "web");
    assert_eq!(modern.state, ContainerState::Running);
    assert_eq!(
        modern.created_at,
        Some(Utc.with_ymd_and_hms(2026, 12, 24, 12, 0, 0).unwrap())
    );
    assert_eq!(modern.ports[0].protocol, PortProtocol::Tcp);
    assert_eq!(
        modern
            .labels
            .get("com.wslc-gui.compose.project")
            .map(String::as_str),
        Some("blog")
    );

    let nanos_raw = r#"{
        "ID": "ghi789",
        "State": 4,
        "CreatedAt": 1735000000123456789
    }"#;
    let nanos: ContainerSummary = parse_single_or_line(nanos_raw).unwrap();
    assert_eq!(nanos.state, ContainerState::Exited);
    assert_eq!(
        nanos.created_at.map(|dt| dt.timestamp()),
        Some(1_735_000_000)
    );
}

#[test]
fn non_interactive_rejects_exit_zero_confirmation_prompt() {
    let err = detect_declined_confirmation_prompt("Are you sure? [y/N] ").unwrap_err();
    assert!(matches!(err, DriverError::ConfirmationPromptBlocked));

    let err_lower = detect_declined_confirmation_prompt("Proceed? [y/n]:").unwrap_err();
    assert!(matches!(err_lower, DriverError::ConfirmationPromptBlocked));

    assert!(detect_declined_confirmation_prompt("Removed 2 containers").is_ok());
}

#[test]
fn command_log_redacts_secrets_and_never_echoes_stdin() {
    let secret_arg = "super-secret-token-value";
    let secret_pw = "hunter2-registry-password";
    let stdin = SecretStdin::from_string(secret_pw.to_owned());
    assert_eq!(format!("{stdin:?}"), "[REDACTED]");

    let spec = CommandSpec::new(
        PathBuf::from("wslc.exe"),
        vec![
            "login".into(),
            "ghcr.io".into(),
            "--username".into(),
            "alice".into(),
            "--token".into(),
            secret_arg.into(),
            "--password-stdin".into(),
        ],
    )
    .with_stdin(stdin)
    .with_redact_arg_indices(vec![5]);

    let logged = format_command_for_log(&spec);
    assert!(logged.contains("login"));
    assert!(logged.contains("ghcr.io"));
    assert!(logged.contains("alice"));
    assert!(logged.contains("[REDACTED]"));
    assert!(!logged.contains(secret_arg));
    assert!(!logged.contains(secret_pw));
}

#[test]
fn registry_credentials_debug_redacts_password_without_quotes() {
    let secret = "registry-pass-xyz-123";
    let creds = wslc_driver::RegistryCredentials {
        server: Some("ghcr.io".to_owned()),
        username: "octocat".to_owned(),
        password: SecretStdin::from_string(secret.to_owned()),
    };
    let rendered = format!("{creds:?}");
    assert!(!rendered.contains(secret), "leaked password: {rendered}");
    assert!(
        rendered.contains("password: [REDACTED]"),
        "expected unquoted [REDACTED] in {rendered}"
    );
    assert!(
        !rendered.contains("\"[REDACTED]\""),
        "unexpected quoted [REDACTED] in {rendered}"
    );
}

#[derive(Default)]
struct RecordingJobHook {
    pids: Mutex<Vec<u32>>,
}

impl ProcessJobHook for RecordingJobHook {
    fn attach(&self, pid: u32) -> Result<(), std::io::Error> {
        self.pids.lock().unwrap().push(pid);
        Ok(())
    }
}

#[cfg(windows)]
#[tokio::test]
async fn executor_attaches_job_hook_caps_output_and_blocks_prompt() {
    let hook = Arc::new(RecordingJobHook::default());
    let exec = ProcessExecutor::new(hook.clone());

    let prompt_spec = CommandSpec::new(
        PathBuf::from("cmd.exe"),
        vec!["/c".into(), "echo Are you sure? [y/N]".into()],
    );
    let err = exec.run_non_interactive(prompt_spec).await.unwrap_err();
    assert!(matches!(err, DriverError::ConfirmationPromptBlocked));
    assert!(!hook.pids.lock().unwrap().is_empty());

    let cap_spec = CommandSpec::new(
        PathBuf::from("cmd.exe"),
        vec!["/c".into(), "echo abcdefghijklmnopqrstuvwxyz".into()],
    )
    .with_max_output_bytes(10);
    let out = exec.run(cap_spec).await.unwrap();
    assert!(out.success());
    assert!(out.stdout_truncated);
    assert_eq!(out.stdout.len(), 10);

    let timeout_spec = CommandSpec::new(
        PathBuf::from("powershell.exe"),
        vec![
            "-NoProfile".into(),
            "-Command".into(),
            "Start-Sleep -Seconds 5".into(),
        ],
    )
    .with_timeout(Duration::from_millis(200));
    let timeout_err = exec.run(timeout_spec).await.unwrap_err();
    assert!(matches!(timeout_err, DriverError::Timeout));

    let stdin_spec = CommandSpec::new(
        PathBuf::from("powershell.exe"),
        vec![
            "-NoProfile".into(),
            "-Command".into(),
            "[Console]::In.ReadToEnd()".into(),
        ],
    )
    .with_stdin(SecretStdin::from_string("piped-secret\n".into()));
    let stdin_out = exec.run(stdin_spec).await.unwrap();
    assert!(stdin_out.success());
    assert!(stdin_out.stdout.contains("piped-secret"));

    let stream_spec = CommandSpec::new(
        PathBuf::from("cmd.exe"),
        vec!["/c".into(), "echo line-1 & echo line-2".into()],
    );
    let mut stream = exec.spawn_line_stream(stream_spec).unwrap();
    let mut lines = Vec::new();
    while let Some(line) = stream.next_line().await {
        lines.push(line.trim().to_owned());
    }
    assert_eq!(lines, vec!["line-1", "line-2"]);
}

#[test]
fn port_protocol_other_round_trips_identically() {
    let proto = PortProtocol::Other("sctp2".to_owned());
    let serialized = serde_json::to_string(&proto).unwrap();
    assert_eq!(serialized, r#""sctp2""#);
    let round_tripped: PortProtocol = serde_json::from_str(&serialized).unwrap();
    assert_eq!(round_tripped, proto);

    let port = ContainerPort {
        host_ip: Some("127.0.0.1".to_owned()),
        host_port: Some(9000),
        container_port: Some(9000),
        protocol: proto.clone(),
    };
    let port_json = serde_json::to_string(&port).unwrap();
    let decoded_port: ContainerPort = serde_json::from_str(&port_json).unwrap();
    assert_eq!(decoded_port, port);

    let legacy_tagged: PortProtocol = serde_json::from_str(r#"{"other":"sctp2"}"#).unwrap();
    assert_eq!(legacy_tagged, proto);
}

#[test]
fn terminal_escaping_and_absolute_path_filtering() {
    let tricky = r#"a&b|c^d%TEMP%!FOO!"q" (x)"#;
    let escaped = escape_cmd_arg(tricky);
    assert!(escaped.contains("^&"));
    assert!(escaped.contains("^|"));
    assert!(escaped.contains("^^"));
    assert!(escaped.contains("^%"));
    assert!(escaped.contains("^!"));
    assert!(escaped.contains("^("));
    assert!(escaped.contains("^)"));
    assert!(escaped.contains("^\""));

    let cmd_line = build_cmd_start_command_line(
        std::path::Path::new(r"C:\Program Files\wslc\wslc.exe"),
        &["exec".into(), "-it".into(), "a&b".into()],
    );
    assert!(cmd_line.starts_with(r#"^"C:\Program Files\wslc\wslc.exe^""#));
    assert!(cmd_line.contains("^&"));

    assert_eq!(escape_wt_arg("a;b;c"), r"a\;b\;c");
    assert_eq!(escape_wt_arg("plain"), "plain");

    // Empty and relative PATH entries must never match files in the current directory.
    struct RestoreGuard {
        prev_cwd: PathBuf,
        dir: PathBuf,
    }
    impl Drop for RestoreGuard {
        fn drop(&mut self) {
            let _ = std::env::set_current_dir(&self.prev_cwd);
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    let rel_dir =
        std::env::temp_dir().join(format!("wslc-driver-path-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&rel_dir);
    std::fs::create_dir_all(&rel_dir).unwrap();
    let fake_exe = rel_dir.join("fake-wt-test.exe");
    std::fs::write(&fake_exe, b"stub").unwrap();
    let guard = RestoreGuard {
        prev_cwd: std::env::current_dir().unwrap(),
        dir: rel_dir.clone(),
    };

    std::env::set_current_dir(&rel_dir).unwrap();
    let relative_only = std::env::join_paths(["", ".", "subdir"]).unwrap();
    let found_rel = find_on_path_in("fake-wt-test.exe", Some(&relative_only));
    let absolute_list =
        std::env::join_paths([std::path::Path::new(""), rel_dir.as_path()]).unwrap();
    let found_abs = find_on_path_in("fake-wt-test.exe", Some(&absolute_list));
    drop(guard);

    assert_eq!(found_rel, None);
    assert_eq!(found_abs, Some(fake_exe));
}

#[cfg(windows)]
#[tokio::test]
async fn non_interactive_detects_confirmation_prompt_past_output_cap() {
    let exec = ProcessExecutor::noop();
    let spec = CommandSpec::new(
        PathBuf::from("cmd.exe"),
        vec![
            "/c".into(),
            "echo 0123456789012345678901234567890123456789 & echo Are you sure? [y/N]".into(),
        ],
    )
    .with_max_output_bytes(10);
    let err = exec.run_non_interactive(spec).await.unwrap_err();
    assert!(matches!(err, DriverError::ConfirmationPromptBlocked));
}

#[cfg(windows)]
#[tokio::test]
async fn run_cancellation_and_stream_drop_do_not_hang() {
    let exec = ProcessExecutor::noop();
    let run_spec = CommandSpec::new(
        PathBuf::from("powershell.exe"),
        vec![
            "-NoProfile".into(),
            "-Command".into(),
            "Start-Sleep -Seconds 30".into(),
        ],
    )
    .with_stdin(SecretStdin::from_string("secret-to-drop".into()))
    .with_timeout(Duration::from_secs(60));

    let cancelled = tokio::select! {
        _ = exec.run(run_spec) => false,
        () = tokio::time::sleep(Duration::from_millis(200)) => true,
    };
    assert!(cancelled);

    let stream_spec = CommandSpec::new(
        PathBuf::from("powershell.exe"),
        vec![
            "-NoProfile".into(),
            "-Command".into(),
            "Write-Output 'ready'; Start-Sleep -Seconds 30".into(),
        ],
    )
    .with_stdin(SecretStdin::from_string("stream-secret".into()));
    let mut stream = exec.spawn_line_stream(stream_spec).unwrap();
    let first = tokio::time::timeout(Duration::from_secs(5), stream.next_line())
        .await
        .unwrap();
    assert_eq!(first.as_deref(), Some("ready"));
    drop(stream);
}

#[cfg(windows)]
#[tokio::test]
async fn cmd_escape_neutralizes_metacharacters_in_real_cmd() {
    use std::os::windows::process::CommandExt;

    let marker =
        std::env::temp_dir().join(format!("wslc-cmd-escape-marker-{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&marker);
    let payload = format!("a&echo PWNED>{}|b^c%TEMP%!FOO!", marker.display());
    let escaped = escape_cmd_arg(&payload);
    let raw = format!(r#"/d /s /c "echo {escaped}""#);

    let output = tokio::task::spawn_blocking(move || {
        std::process::Command::new("cmd.exe")
            .raw_arg(&raw)
            .creation_flags(wslc_driver::exec::CREATE_NO_WINDOW)
            .output()
            .unwrap()
    })
    .await
    .unwrap();

    assert!(output.status.success());
    assert!(!marker.exists(), "cmd.exe interpreted injected redirection");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("%TEMP%"),
        "stdout expanded %TEMP%: {stdout:?}"
    );
    let _ = std::fs::remove_file(&marker);
}

#[cfg(windows)]
#[tokio::test]
async fn merged_line_stream_captures_stdout_and_stderr_while_default_stream_is_stdout_only() {
    let exec = ProcessExecutor::noop();

    let script = "[Console]::Out.WriteLine('stdout-line-1'); [Console]::Error.WriteLine('stderr-line-1'); [Console]::Out.WriteLine('stdout-line-2'); [Console]::Error.WriteLine('stderr-line-2')";

    let merged_spec = CommandSpec::new(
        PathBuf::from("powershell.exe"),
        vec!["-NoProfile".into(), "-Command".into(), script.into()],
    );
    let mut merged = exec.spawn_merged_line_stream(merged_spec).unwrap();
    let mut merged_lines = Vec::new();
    while let Some(line) = merged.next_line().await {
        merged_lines.push(line.trim().to_owned());
    }
    let exit_code = merged.wait().await.unwrap();
    assert_eq!(exit_code, Some(0));
    assert!(
        merged_lines.contains(&"stdout-line-1".to_owned()),
        "expected stdout-line-1 in {merged_lines:?}"
    );
    assert!(
        merged_lines.contains(&"stdout-line-2".to_owned()),
        "expected stdout-line-2 in {merged_lines:?}"
    );
    assert!(
        merged_lines.contains(&"stderr-line-1".to_owned()),
        "expected stderr-line-1 in {merged_lines:?}"
    );
    assert!(
        merged_lines.contains(&"stderr-line-2".to_owned()),
        "expected stderr-line-2 in {merged_lines:?}"
    );

    // Default `spawn_line_stream` (used by `events_stream`) must remain strictly stdout-only.
    let stdout_only_spec = CommandSpec::new(
        PathBuf::from("powershell.exe"),
        vec!["-NoProfile".into(), "-Command".into(), script.into()],
    );
    let mut stdout_only = exec.spawn_line_stream(stdout_only_spec).unwrap();
    let mut stdout_lines = Vec::new();
    while let Some(line) = stdout_only.next_line().await {
        stdout_lines.push(line.trim().to_owned());
    }
    assert_eq!(stdout_lines, vec!["stdout-line-1", "stdout-line-2"]);
    assert!(
        !stdout_lines.iter().any(|l| l.contains("stderr-line")),
        "stdout-only stream must never emit stderr lines: {stdout_lines:?}"
    );
}

#[cfg(windows)]
#[tokio::test]
async fn output_stream_splits_cr_and_lf_captures_stderr_on_failure_and_supports_cancel() {
    use wslc_driver::{OutputChunk, StreamChannel};

    let exec = ProcessExecutor::noop();

    // 1. Streams both `\r` in-place progress updates and `\n` lines across stdout + stderr.
    let progress_script = "[Console]::Out.Write(\"layer1: 25%`rlayer1: 100%`n\"); [Console]::Error.WriteLine('status-err')";
    let spec = CommandSpec::new(
        PathBuf::from("powershell.exe"),
        vec![
            "-NoProfile".into(),
            "-Command".into(),
            progress_script.into(),
        ],
    );
    let mut stream = exec.spawn_output_stream(spec).unwrap();
    let mut chunks: Vec<OutputChunk> = Vec::new();
    while let Some(chunk) = stream.next_chunk().await {
        chunks.push(chunk);
    }
    let res = stream.finish().await.unwrap();
    assert!(res.success());
    assert!(
        chunks.iter().any(|c| {
            c.channel == StreamChannel::Stdout && c.text == "layer1: 25%" && c.carriage_return
        }),
        "expected CR progress chunk in {chunks:?}"
    );
    assert!(
        chunks.iter().any(|c| {
            c.channel == StreamChannel::Stdout && c.text == "layer1: 100%" && !c.carriage_return
        }),
        "expected LF final chunk in {chunks:?}"
    );
    assert!(
        chunks.iter().any(|c| {
            c.channel == StreamChannel::Stderr
                && c.text.trim() == "status-err"
                && !c.carriage_return
        }),
        "expected stderr chunk in {chunks:?}"
    );

    // 2. Non-zero exit surfaces DriverError::NonZeroExit with captured stderr intact.
    let fail_script = "[Console]::Error.WriteLine('pull failed: manifest unknown'); exit 1";
    let fail_spec = CommandSpec::new(
        PathBuf::from("powershell.exe"),
        vec!["-NoProfile".into(), "-Command".into(), fail_script.into()],
    );
    let mut fail_stream = exec.spawn_output_stream(fail_spec).unwrap();
    while fail_stream.next_chunk().await.is_some() {}
    let err = fail_stream.finish().await.unwrap_err();
    match err {
        DriverError::NonZeroExit { code, stderr, .. } => {
            assert_eq!(code, Some(1));
            assert!(
                stderr.contains("manifest unknown"),
                "stderr must be preserved for diagnostics: {stderr:?}"
            );
        }
        other => panic!("expected DriverError::NonZeroExit, got {other:?}"),
    }

    // 3. Explicit kill cancels a long-running child immediately.
    let slow_spec = CommandSpec::new(
        PathBuf::from("powershell.exe"),
        vec![
            "-NoProfile".into(),
            "-Command".into(),
            "Start-Sleep -Seconds 10".into(),
        ],
    );
    let mut slow_stream = exec.spawn_output_stream(slow_spec).unwrap();
    slow_stream.kill();
    assert!(slow_stream.next_chunk().await.is_none());
}

#[cfg(windows)]
#[tokio::test]
async fn pty_output_stream_delivers_live_output_before_exit_attaches_job_and_cancels() {
    let hook = Arc::new(RecordingJobHook::default());
    let exec = ProcessExecutor::new(hook.clone());

    // 1. Live streaming: first line must arrive BEFORE the child finishes its 600ms sleep.
    let live_script = "[Console]::WriteLine('pty-first-line'); Start-Sleep -Milliseconds 600; [Console]::WriteLine('pty-second-line')";
    let spec = CommandSpec::new(
        PathBuf::from("powershell.exe"),
        vec!["-NoProfile".into(), "-Command".into(), live_script.into()],
    );
    let started = std::time::Instant::now();
    let mut stream = exec.spawn_pty_output_stream(spec).unwrap();
    let mut first_seen_at: Option<Duration> = None;
    let mut saw_second = false;
    while let Some(chunk) = stream.next_chunk().await {
        if chunk.text.contains("pty-first-line") && first_seen_at.is_none() {
            first_seen_at = Some(started.elapsed());
        }
        if chunk.text.contains("pty-second-line") {
            saw_second = true;
        }
    }
    let total_elapsed = started.elapsed();
    let res = stream.finish().await.unwrap();
    assert!(res.success());
    let first_at = first_seen_at.expect("expected pty-first-line in ConPTY stream");
    assert!(saw_second, "expected pty-second-line in ConPTY stream");
    assert!(
        total_elapsed.saturating_sub(first_at) >= Duration::from_millis(200),
        "first line must stream live before process exits (first={first_at:?}, total={total_elapsed:?})"
    );
    assert!(
        !hook.pids.lock().unwrap().is_empty(),
        "ConPTY child PID must be attached to ProcessJobHook"
    );

    // 2. Non-zero exit surfaces DriverError::NonZeroExit with captured output.
    let fail_spec = CommandSpec::new(
        PathBuf::from("powershell.exe"),
        vec![
            "-NoProfile".into(),
            "-Command".into(),
            "[Console]::WriteLine('pty-error-payload'); exit 2".into(),
        ],
    );
    let mut fail_stream = exec.spawn_pty_output_stream(fail_spec).unwrap();
    while fail_stream.next_chunk().await.is_some() {}
    let err = fail_stream.finish().await.unwrap_err();
    match err {
        DriverError::NonZeroExit { code, stderr, .. } => {
            assert_eq!(code, Some(2));
            assert!(
                stderr.contains("pty-error-payload"),
                "ConPTY failure must retain output for ErrorDiagnosis: {stderr:?}"
            );
        }
        other => panic!("expected DriverError::NonZeroExit, got {other:?}"),
    }

    // 3. Explicit kill cancels a long-running ConPTY child promptly.
    let slow_spec = CommandSpec::new(
        PathBuf::from("powershell.exe"),
        vec![
            "-NoProfile".into(),
            "-Command".into(),
            "Start-Sleep -Seconds 15".into(),
        ],
    );
    let cancel_start = std::time::Instant::now();
    let mut slow_stream = exec.spawn_pty_output_stream(slow_spec).unwrap();
    slow_stream.kill();
    assert!(slow_stream.next_chunk().await.is_none());
    assert!(
        cancel_start.elapsed() < Duration::from_secs(3),
        "killing ConPTY stream must terminate promptly"
    );
}

#[cfg(windows)]
#[tokio::test]
async fn pty_output_stream_flushes_cursor_positioned_updates_without_newlines_in_real_time() {
    let exec = ProcessExecutor::new(Arc::new(RecordingJobHook::default()));
    // Emulates `wslc.exe` pulling a multi-layer image (`redis:latest`): writes two
    // cursor-positioned layer updates in one burst with NO \r or \n, then waits 1.5s.
    let ps = r#"$e=[char]27; [Console]::Write("$e[2;1H95e67d9a68c4: Downloading [>   ] 310.1kB/29.93MB$e[85X$e[5;1H11ce85efd65c: Downloading [>   ] 302.7kB/29.03MB$e[85X$e[9;1H$e[?25h"); Start-Sleep -Milliseconds 1500"#;
    let spec = CommandSpec::new(
        PathBuf::from("powershell.exe"),
        vec!["-NoProfile".into(), "-Command".into(), ps.into()],
    );

    let start = std::time::Instant::now();
    let mut stream = exec.spawn_pty_output_stream(spec).unwrap();
    let mut layer1_arrival: Option<Duration> = None;
    let mut layer2_arrival: Option<Duration> = None;
    let mut chunks = Vec::new();

    while let Some(chunk) = stream.next_chunk().await {
        let elapsed = start.elapsed();
        if chunk.text.contains("95e67d9a68c4") && !chunk.text.contains("11ce85efd65c") {
            layer1_arrival.get_or_insert(elapsed);
        }
        if chunk.text.contains("11ce85efd65c") && !chunk.text.contains("95e67d9a68c4") {
            layer2_arrival.get_or_insert(elapsed);
        }
        chunks.push(chunk);
    }
    let _ = stream.finish().await;

    let t1 = layer1_arrival.unwrap_or_else(|| {
        panic!("expected 95e67d9a68c4 in its own separate chunk (not merged with 11ce85efd65c), got chunks: {chunks:?}")
    });
    let t2 = layer2_arrival.unwrap_or_else(|| {
        panic!("expected 11ce85efd65c in its own separate chunk, got chunks: {chunks:?}")
    });
    assert!(
        t1 < Duration::from_millis(1200) && t2 < Duration::from_millis(1200),
        "both cursor-positioned layer updates must stream BEFORE the 1.5s sleep finishes (got t1={t1:?}, t2={t2:?})"
    );
}
