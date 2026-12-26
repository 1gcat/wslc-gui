use std::sync::Arc;

use cpui_test::{Harness, Role, Setup};
use tempfile::tempdir;
use wslc_core::{AppConfig, AppPaths, AppSnapshot, EngineHealth, LanguageMode, ThemeMode};
use wslc_driver::{
    EngineCapabilities, MockDriver, PullImageOptions, SessionInfo, SessionTarget, StreamChannel,
};
use wslc_gui::error_ux::OperationKind;
use wslc_gui::shell::WslcGuiApp;
use wslc_gui::state::{AppCommand, AppEvent};
use wslc_gui::tasks::{
    LayerStage, TaskClearScope, TaskManagerState, TaskOutcome, TaskStatus, parse_human_bytes,
    strip_ansi_sequences,
};

#[test]
fn strips_ansi_escape_sequences_and_parses_human_byte_units() {
    let raw = "\x1b[2K\x1b[1G\x1b[32mabc123def456: Downloading [===>   ] 12.5MB/50MB\x1b[0m";
    assert_eq!(
        strip_ansi_sequences(raw),
        "abc123def456: Downloading [===>   ] 12.5MB/50MB"
    );

    assert_eq!(parse_human_bytes("512 B"), Some(512));
    assert_eq!(parse_human_bytes("10kB"), Some(10_000));
    assert_eq!(parse_human_bytes("10 KiB"), Some(10 * 1024));
    assert_eq!(parse_human_bytes("12.5MB"), Some(12_500_000));
    assert_eq!(parse_human_bytes("1.5 MiB"), Some(1_572_864));
    assert_eq!(parse_human_bytes("2 GiB"), Some(2 * 1024 * 1024 * 1024));
}

#[test]
fn task_manager_tracks_docker_layer_progress_coalesces_cr_and_computes_ratio() {
    let mut mgr = TaskManagerState::default();
    let task_id = mgr.start_pull_task(
        SessionTarget::Default,
        PullImageOptions {
            image: "nginx:alpine".to_owned(),
            all_tags: false,
            quiet: false,
        },
        Some("docker.xuanyuan.me/library/nginx:alpine".to_owned()),
        true,
        false,
    );

    // Localized copyright banner lines must be ignored so logs stay clean.
    mgr.apply_output(
        task_id,
        StreamChannel::Stdout,
        "版权所有 (c) Microsoft Corporation。保留所有权利。",
        false,
    );
    mgr.apply_output(
        task_id,
        StreamChannel::Stdout,
        "有关此产品的隐私信息，请访问 https://aka.ms/privacy。",
        false,
    );
    assert!(
        mgr.selected().unwrap().logs.is_empty(),
        "copyright banner lines should be filtered from task logs"
    );

    // Layer 1 already exists; Layer 2 streams CR progress updates.
    mgr.apply_output(
        task_id,
        StreamChannel::Stdout,
        "a1b2c3d4e5f6: Already exists",
        false,
    );
    mgr.apply_output(
        task_id,
        StreamChannel::Stdout,
        "112233445566: Downloading [==>   ] 10MB/40MB",
        true,
    );
    mgr.apply_output(
        task_id,
        StreamChannel::Stdout,
        "112233445566: Downloading [====> ] 20MB/40MB",
        true,
    );

    let task = mgr.selected().unwrap();
    assert_eq!(task.status, TaskStatus::Running);
    assert_eq!(task.layers.len(), 2);
    assert_eq!(task.layers[0].stage, LayerStage::Exists);
    assert_eq!(task.layers[1].stage, LayerStage::Downloading);
    assert_eq!(task.layers[1].current_bytes, Some(20_000_000));
    assert_eq!(task.layers[1].total_bytes, Some(40_000_000));
    // CR updates for the same layer must coalesce in-place instead of spamming log rows.
    assert_eq!(
        task.logs.len(),
        2,
        "CR updates for the same layer should coalesce into one log line: {:?}",
        task.logs
    );
    assert!(task.logs[1].text.contains("20MB/40MB"));

    // Progress must reflect completed layer + half-downloaded layer (>0.5 and <1.0).
    let pct = task.progress.expect("expected determinate progress");
    assert!(
        pct > 0.45 && pct < 0.95,
        "expected combined progress between 45% and 95%, got {pct}"
    );

    // Finish layer 2 and complete the task.
    mgr.apply_output(
        task_id,
        StreamChannel::Stdout,
        "112233445566: Pull complete",
        false,
    );
    mgr.finish_task(task_id, TaskOutcome::Succeeded);

    let finished = mgr.selected().unwrap();
    assert_eq!(finished.status, TaskStatus::Succeeded);
    assert_eq!(finished.progress, Some(1.0));
    assert_eq!(mgr.running_count(), 0);
}

#[test]
fn task_manager_handles_sha256_and_generic_percent_output_and_cancellation() {
    let mut mgr = TaskManagerState::default();
    let task_id = mgr.start_pull_task(
        SessionTarget::Default,
        PullImageOptions {
            image: "redis:7".to_owned(),
            all_tags: false,
            quiet: false,
        },
        None,
        false,
        false,
    );

    mgr.apply_output(
        task_id,
        StreamChannel::Stderr,
        "sha256:9f8e7d6c5b4a3210  downloading  15.0 MiB / 30.0 MiB (50%)",
        true,
    );

    let task = mgr.selected().unwrap();
    assert_eq!(task.layers.len(), 1);
    assert_eq!(task.layers[0].id, "9f8e7d6c5b4a");
    let pct = task
        .progress
        .expect("expected determinate download progress");
    assert!(
        (0.40..=0.50).contains(&pct),
        "expected ~45% overall pull progress at 50% of download phase, got {pct}"
    );

    mgr.finish_task(task_id, TaskOutcome::Cancelled);
    assert_eq!(mgr.selected().unwrap().status, TaskStatus::Cancelled);
    assert_eq!(mgr.running_count(), 0);
}

#[test]
fn task_manager_parses_real_wslc_conpty_single_byte_progress_and_preserves_phase_logs() {
    let mut mgr = TaskManagerState::default();
    let task_id = mgr.start_pull_task(
        SessionTarget::Default,
        PullImageOptions {
            image: "busybox:latest".to_owned(),
            all_tags: false,
            quiet: false,
        },
        Some("docker.1ms.run/library/busybox:latest".to_owned()),
        true,
        false,
    );

    // Exact VT/ConPTY frames observed from real `wslc.exe image pull`.
    mgr.apply_output(
        task_id,
        StreamChannel::Stdout,
        "\x1b[2J\x1b[m\x1b]0;C:\\Program Files\\WSL\\wslc.exe\x07\x1b[?25l\x1b[Hlatest: Pulling from library/busybox\x1b[83X",
        false,
    );
    mgr.apply_output(
        task_id,
        StreamChannel::Stdout,
        "0fbb91084aa0: Pulling fs layer\x1b[89X",
        false,
    );
    mgr.apply_output(
        task_id,
        StreamChannel::Stdout,
        "\x1b[2;1H0fbb91084aa0: Downloading 528.4kB\x1b[86X",
        true,
    );
    let p_dl1 = mgr
        .selected()
        .unwrap()
        .progress
        .expect("single-byte Downloading must produce determinate live progress");
    assert!(p_dl1 > 0.1 && p_dl1 < 0.6, "unexpected p_dl1={p_dl1}");

    mgr.apply_output(
        task_id,
        StreamChannel::Stdout,
        "\x1b[2;1H0fbb91084aa0: Downloading 1.593MB\x1b[86X",
        true,
    );
    let task = mgr.selected().unwrap();
    let p_dl2 = task.progress.unwrap();
    assert!(
        p_dl2 > p_dl1,
        "progress must advance monotonically as downloaded bytes grow ({p_dl1} -> {p_dl2})"
    );
    assert_eq!(task.layers[0].current_bytes, Some(1_593_000));

    // Phase transitions with VT cursor moves MUST NOT overwrite previous phase log entries.
    mgr.apply_output(
        task_id,
        StreamChannel::Stdout,
        "\x1b[2;1H0fbb91084aa0: Download complete\x1b[88X",
        true,
    );
    mgr.apply_output(
        task_id,
        StreamChannel::Stdout,
        "\x1b[2;1H0fbb91084aa0: Extracting 557.1kB\x1b[87X",
        true,
    );
    mgr.apply_output(
        task_id,
        StreamChannel::Stdout,
        "\x1b[2;1H0fbb91084aa0: Pull complete\x1b[92X",
        true,
    );

    let task = mgr.selected().unwrap();
    assert_eq!(task.layers[0].stage, LayerStage::Complete);
    // While still running after all layers complete (commit/finalizing phase), cap below 100%.
    let p_finalizing = task.progress.unwrap();
    assert!(
        (0.90..1.0).contains(&p_finalizing),
        "running task finalizing manifest must stay below 100%, got {p_finalizing}"
    );
    assert!(
        task.finalizing,
        "expected finalizing flag once all layers complete"
    );

    // Same-phase Downloading updates coalesced (528.4kB -> 1.593MB), while distinct phases remained!
    let texts: Vec<&str> = task.logs.iter().map(|e| e.text.as_str()).collect();
    assert_eq!(
        texts,
        vec![
            "latest: Pulling from library/busybox",
            "0fbb91084aa0: Pulling fs layer",
            "0fbb91084aa0: Downloading 1.593MB",
            "0fbb91084aa0: Download complete",
            "0fbb91084aa0: Extracting 557.1kB",
            "0fbb91084aa0: Pull complete",
        ]
    );
    assert!(
        !texts.iter().any(|t| t.contains("wslc.exe")),
        "OSC window title must be stripped cleanly: {texts:?}"
    );
}

#[test]
fn task_manager_supports_clearing_by_status_inactive_or_all_with_cancel_ids() {
    let mut mgr = TaskManagerState::default();
    let opts = |img: &str| PullImageOptions {
        image: img.to_owned(),
        all_tags: false,
        quiet: false,
    };

    let t_ok = mgr.start_pull_task(SessionTarget::Default, opts("ok:1"), None, false, false);
    mgr.finish_task(t_ok, TaskOutcome::Succeeded);

    let t_fail = mgr.start_pull_task(SessionTarget::Default, opts("fail:1"), None, false, false);
    mgr.finish_task(t_fail, TaskOutcome::Failed("err".to_owned()));

    let t_cancel =
        mgr.start_pull_task(SessionTarget::Default, opts("cancel:1"), None, false, false);
    mgr.finish_task(t_cancel, TaskOutcome::Cancelled);

    let t_run = mgr.start_pull_task(SessionTarget::Default, opts("run:1"), None, false, false);

    assert_eq!(mgr.tasks.len(), 4);

    // Clear only Failed tasks.
    let cancelled = mgr.clear_tasks(TaskClearScope::ByStatus(TaskStatus::Failed));
    assert!(cancelled.is_empty());
    assert_eq!(mgr.tasks.len(), 3);
    assert!(mgr.tasks.iter().all(|t| t.id != t_fail));

    // Clear only Succeeded tasks.
    let cancelled = mgr.clear_tasks(TaskClearScope::ByStatus(TaskStatus::Succeeded));
    assert!(cancelled.is_empty());
    assert_eq!(mgr.tasks.len(), 2);
    assert!(mgr.tasks.iter().all(|t| t.id != t_ok));

    // Clear all remaining tasks (including Running) -> returns running IDs to cancel.
    let to_cancel = mgr.clear_tasks(TaskClearScope::All);
    assert_eq!(to_cancel, vec![t_run]);
    assert!(mgr.tasks.is_empty());
    assert!(mgr.selected().is_none());
}

fn running_snapshot() -> AppSnapshot {
    let mut caps = EngineCapabilities::default();
    caps.flags.insert(
        "container run".to_owned(),
        ["mount", "restart", "stop-timeout"]
            .into_iter()
            .map(ToOwned::to_owned)
            .collect(),
    );
    AppSnapshot {
        engine_health: EngineHealth::Running,
        capabilities: caps,
        sessions: vec![SessionInfo {
            name: "default".to_owned(),
            state: "running".to_owned(),
            is_default: true,
            ..SessionInfo::default()
        }],
        ..AppSnapshot::default()
    }
}

#[test]
fn image_pull_displays_inline_progress_banner_header_pill_live_drawer_and_cancel() {
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().to_path_buf());
    let dark_cfg = AppConfig {
        theme: ThemeMode::Dark,
        language: LanguageMode::EnUs,
        ..AppConfig::default()
    };
    let app = WslcGuiApp::new_for_test(Arc::new(MockDriver::new()), paths)
        .with_test_config(dark_cfg)
        .with_test_snapshot(running_snapshot());
    let mut harness = Harness::with(Setup::new().size(1180, 740), app);

    // Trigger Pull Image via UI without a test runtime so the task stays in Running state.
    harness.click(Role::Link, "Images");
    harness.click(Role::Button, "Pull");
    let pull_input = harness
        .all(Role::TextInput)
        .into_iter()
        .min_by(|a, b| a.rect().y.total_cmp(&b.rect().y))
        .expect("expected image input in Pull dialog")
        .center();
    harness.click_at(pull_input);
    harness.type_text("nginx:alpine");

    // Submit the Pull dialog button (the bottom-most "Pull" button inside the modal).
    let submit_btn = harness
        .all(Role::Button)
        .into_iter()
        .filter(|b| b.name() == Some("Pull"))
        .max_by(|a, b| a.rect().y.total_cmp(&b.rect().y))
        .expect("expected Pull submit button")
        .center();
    harness.click_at(submit_btn);
    harness.frame();
    harness.frame();

    let cmds = harness.app.drain_dispatched_commands();
    let task_id = cmds
        .iter()
        .find_map(|c| match c {
            AppCommand::PullImage { task_id, .. } => *task_id,
            _ => None,
        })
        .expect("PullImage command must carry an allocated task_id");

    // Inline banner on Images page + header pill must both be visible immediately.
    assert!(
        harness.find(Role::Label, "Pulling nginx:alpine").is_some(),
        "Images view must show live inline pull progress banner"
    );
    assert!(
        harness.find(Role::Button, "Pulling (1)").is_some(),
        "header bar must show active pulling indicator pill"
    );

    // Stream realistic layer progress into the active task.
    harness.app.push_test_event(AppEvent::TaskOutput {
        task_id,
        channel: StreamChannel::Stdout,
        text: "a1b2c3d4e5f6: Already exists".to_owned(),
        carriage_return: false,
    });
    harness.app.push_test_event(AppEvent::TaskOutput {
        task_id,
        channel: StreamChannel::Stdout,
        text: "112233445566: Downloading [===>  ] 20MB/40MB".to_owned(),
        carriage_return: true,
    });
    harness.frame();
    harness.frame();

    assert!(
        harness
            .all(Role::Button)
            .iter()
            .any(|b| b.name() == Some("Pulling (1) · 73%")),
        "header pill should reflect live aggregate pull percentage"
    );

    // Open the right-side live task log sheet via the banner's Logs button.
    harness.click(Role::Button, "Logs");
    harness.frame();
    harness.frame();

    assert!(
        harness.find(Role::Heading, "Image Pull & Tasks").is_some(),
        "live task log sheet must open"
    );
    assert!(
        harness.find(Role::Button, "Layers (1/2 done)").is_some(),
        "sheet must display collapsible per-layer progress breakdown"
    );
    assert!(
        harness
            .all(Role::Label)
            .iter()
            .any(|el| el.node.value() == Some("112233445566: Downloading [===>  ] 20MB/40MB")),
        "sheet must display live streamed log line"
    );

    // Click Cancel Pull inside the sheet -> must emit CancelTask for this task_id.
    harness.click(Role::Button, "Cancel Pull");
    let cancel_cmds = harness.app.drain_dispatched_commands();
    assert!(
        cancel_cmds.contains(&AppCommand::CancelTask { task_id }),
        "clicking Cancel Pull must emit AppCommand::CancelTask, got {cancel_cmds:?}"
    );

    // Simulate worker reporting cancellation -> Retry button becomes available.
    harness.app.push_test_event(AppEvent::TaskFinished {
        task_id,
        outcome: TaskOutcome::Cancelled,
    });
    harness.frame();
    harness.settle();
    assert!(
        harness.find(Role::Button, "Retry").is_some(),
        "cancelled pull in sheet must offer a Retry button"
    );
}

#[test]
fn run_container_sheet_has_wide_aligned_layout_and_collapsible_advanced_section() {
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().to_path_buf());
    let dark_cfg = AppConfig {
        theme: ThemeMode::Dark,
        language: LanguageMode::EnUs,
        ..AppConfig::default()
    };
    let app = WslcGuiApp::new_for_test(Arc::new(MockDriver::new()), paths)
        .with_test_config(dark_cfg)
        .with_test_snapshot(running_snapshot());
    let mut harness = Harness::with(Setup::new().size(1180, 740), app);

    harness.click(Role::Link, "Containers");
    harness.click(Role::Button, "Run Container");
    harness.settle();

    // 1. Sheet must be substantially wider than the cramped 512px Dialog.
    let dialog = harness
        .find(Role::Dialog, "Run Container")
        .expect("expected Run Container sheet/dialog");
    assert!(
        dialog.rect().w >= 620.0,
        "Run Container sheet must be comfortably wide (>= 620px), got w={}",
        dialog.rect().w
    );

    // 2. Primary sections must be organized cleanly without dumping advanced options open by default.
    assert!(
        harness.find(Role::Label, "Basic Configuration").is_some(),
        "expected Basic Configuration section heading"
    );
    assert!(
        harness
            .find(Role::Label, "Ports, Environment & Storage")
            .is_some(),
        "expected Ports, Environment & Storage section heading"
    );
    assert!(
        harness.find(Role::Label, "Stop timeout").is_none(),
        "advanced options should start collapsed so core fields fit cleanly without scrolling"
    );

    // 3. Image & Name inputs sit side-by-side on the same row with zero overlap.
    let inputs = harness.all(Role::TextInput);
    assert!(
        inputs.len() >= 2,
        "expected Image and Name inputs visible at top"
    );
    let image_rect = inputs[0].rect();
    let name_rect = inputs[1].rect();
    assert!(
        (image_rect.y - name_rect.y).abs() < 4.0,
        "Image (y={}) and Name (y={}) should align horizontally in a 2-column grid",
        image_rect.y,
        name_rect.y
    );
    assert!(
        image_rect.right() < name_rect.x,
        "Image (right={}) and Name (x={}) must not overlap",
        image_rect.right(),
        name_rect.x
    );

    // Network input & Restart policy dropdown must sit aligned on the same row.
    let network_rect = inputs[2].rect();
    let restart_rect = harness
        .all(Role::ComboBox)
        .into_iter()
        .max_by(|a, b| a.rect().y.total_cmp(&b.rect().y))
        .expect("expected Restart policy select")
        .rect();
    assert!(
        (network_rect.y - restart_rect.y).abs() < 3.0,
        "Network (y={}) and Restart policy (y={}) controls must align vertically",
        network_rect.y,
        restart_rect.y
    );

    // 4. Expanding Advanced Options reveals resource & capability fields cleanly aligned.
    harness.click(
        Role::Button,
        "Advanced Options (Resources, Mounts, Capabilities & Command)",
    );
    harness.settle();

    assert!(
        harness.find(Role::Label, "Stop timeout").is_some(),
        "Stop timeout must appear after expanding Advanced Options"
    );
    assert!(
        harness.find(Role::Label, "CPUs").is_some(),
        "CPUs must appear after expanding Advanced Options"
    );
    assert!(
        harness.find(Role::Label, "Memory").is_some(),
        "Memory must appear after expanding Advanced Options"
    );
    assert!(
        harness.find(Role::Label, "Command").is_some(),
        "Command must appear after expanding Advanced Options"
    );

    // 5. Verify no text input overflows past the right boundary of the sheet.
    for input in harness.all(Role::TextInput) {
        assert!(
            input.rect().right() <= dialog.rect().right() - 8.0,
            "input right edge ({}) must stay cleanly inside sheet right edge ({}) without scrollbar overlap",
            input.rect().right(),
            dialog.rect().right()
        );
    }
}

#[test]
fn importing_docker_run_with_advanced_flags_auto_expands_advanced_section() {
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().to_path_buf());
    let app = WslcGuiApp::new_for_test(Arc::new(MockDriver::new()), paths)
        .with_test_snapshot(running_snapshot());
    let mut harness = Harness::with(Setup::new().size(1180, 740), app);

    harness.click(Role::Link, "Containers");
    harness.click(Role::Button, "Import docker run");
    harness.settle();

    let cmd_input = harness
        .all(Role::MultilineTextInput)
        .into_iter()
        .min_by(|a, b| a.rect().y.total_cmp(&b.rect().y))
        .expect("expected docker run command textarea")
        .center();
    harness.click_at(cmd_input);
    harness.type_text("docker run -d --cpus 2 --memory 512m -p 8080:80 nginx:alpine");
    harness.click(Role::Button, "Parse into form");
    harness.settle();

    assert!(
        harness.find(Role::Label, "CPUs").is_some(),
        "importing advanced flags must automatically expand Advanced Options"
    );
    assert!(
        harness.find(Role::Label, "Memory").is_some(),
        "Memory field must be visible after importing --memory"
    );
}

#[test]
fn task_panel_places_clear_menu_in_queue_header_and_supports_status_and_all_clearing() {
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().to_path_buf());
    let dark_cfg = AppConfig {
        theme: ThemeMode::Dark,
        language: LanguageMode::EnUs,
        ..AppConfig::default()
    };
    let app = WslcGuiApp::new_for_test(Arc::new(MockDriver::new()), paths)
        .with_test_config(dark_cfg)
        .with_test_snapshot(running_snapshot());
    let mut harness = Harness::with(Setup::new().size(1180, 740), app);

    // Trigger two pulls: one finishes Failed, one stays Running.
    harness.click(Role::Link, "Images");
    for img in ["fail-img:1", "live-img:2"] {
        harness.click(Role::Button, "Pull");
        let input = harness
            .all(Role::TextInput)
            .into_iter()
            .min_by(|a, b| a.rect().y.total_cmp(&b.rect().y))
            .expect("image input")
            .center();
        harness.click_at(input);
        harness.type_text(img);
        let submit = harness
            .all(Role::Button)
            .into_iter()
            .filter(|b| b.name() == Some("Pull"))
            .max_by(|a, b| a.rect().y.total_cmp(&b.rect().y))
            .expect("Pull submit")
            .center();
        harness.click_at(submit);
        harness.frame();
        harness.frame();
    }

    let dispatched = harness.app.drain_dispatched_commands();
    let task_ids: Vec<u64> = dispatched
        .iter()
        .filter_map(|c| match c {
            AppCommand::PullImage { task_id, .. } => *task_id,
            _ => None,
        })
        .collect();
    assert_eq!(task_ids.len(), 2);
    let (fail_id, live_id) = (task_ids[0], task_ids[1]);

    harness.app.push_test_event(AppEvent::TaskFinished {
        task_id: fail_id,
        outcome: TaskOutcome::Failed("manifest unknown".to_owned()),
    });
    harness.frame();
    harness.frame();

    // Open the Task Center drawer from the header pill.
    harness.click(Role::Button, "Pulling (1)");
    harness.frame();
    harness.frame();

    // Task Queue heading + Clear button must sit ABOVE the Live Output header (not in footer!).
    let queue_heading = harness
        .find(Role::Label, "Task Queue")
        .expect("expected Task Queue panel heading")
        .rect();
    let clear_btn = harness
        .find(Role::Button, "Clear")
        .expect("expected Clear menu button in Task Queue header")
        .rect();
    let logs_heading = harness
        .find(Role::Label, "Live Output")
        .expect("expected Live Output header")
        .rect();
    assert!(
        (clear_btn.y - queue_heading.y).abs() < 24.0 && clear_btn.bottom() < logs_heading.y,
        "Clear control (y={}) must sit in the Task Queue panel header (y={}) above Live Output (y={})",
        clear_btn.y,
        queue_heading.y,
        logs_heading.y
    );

    // Open Clear menu -> clear ONLY failed tasks first.
    harness.click(Role::Button, "Clear");
    harness.frame();
    harness.frame();
    assert!(harness.find(Role::MenuItem, "Clear Failed (1)").is_some());
    assert!(harness.find(Role::MenuItem, "Clear All Tasks").is_some());

    harness.click(Role::MenuItem, "Clear Failed (1)");
    harness.frame();
    harness.frame();
    assert!(
        harness.find(Role::Button, "fail-img:1").is_none(),
        "failed task should be removed after Clear Failed"
    );

    // Open Clear menu again -> Clear All Tasks cancels the live task and empties the queue.
    harness.click(Role::Button, "Clear");
    harness.frame();
    harness.frame();
    harness.click(Role::MenuItem, "Clear All Tasks");
    harness.frame();
    harness.frame();

    let cmds = harness.app.drain_dispatched_commands();
    assert!(
        cmds.contains(&AppCommand::CancelTask { task_id: live_id }),
        "Clear All Tasks must cancel running tasks: {cmds:?}"
    );
}

#[test]
fn redis_multi_layer_pull_advances_smoothly_without_tiny_layer_jumps_or_extract_regression() {
    let mut mgr = TaskManagerState::default();
    let task_id = mgr.start_pull_task(
        SessionTarget::Default,
        PullImageOptions {
            image: "docker.1panel.live/library/redis:latest".to_owned(),
            all_tags: false,
            quiet: false,
        },
        None,
        false,
        false,
    );

    // Exact initial 7 layers from real `wslc image pull docker.1panel.live/library/redis:latest`.
    for line in [
        "latest: Pulling from library/redis",
        "95e67d9a68c4: Pulling fs layer",
        "950bdbea42bb: Pulling fs layer",
        "9a4e1ad9185f: Pulling fs layer",
        "11ce85efd65c: Waiting",
        "418502f07e21: Waiting",
        "4f4fb700ef54: Waiting",
        "56e4631888c8: Waiting",
    ] {
        mgr.apply_output(task_id, StreamChannel::Stdout, line, false);
    }

    // 4 tiny layers jump straight to Download complete (no Downloading ticks) before big layers finish.
    for line in [
        "950bdbea42bb: Download complete",
        "9a4e1ad9185f: Download complete",
        "418502f07e21: Download complete",
        "4f4fb700ef54: Download complete",
        "56e4631888c8: Download complete",
    ] {
        mgr.apply_output(task_id, StreamChannel::Stdout, line, true);
    }

    // First big layer starts downloading 310.1kB / 29.93MB (second big layer 11ce85efd65c still Waiting).
    mgr.apply_output(
        task_id,
        StreamChannel::Stdout,
        "95e67d9a68c4: Downloading [>                             ] 310.1kB/29.93MB",
        true,
    );
    let p_after_tiny = mgr.selected().unwrap().progress.unwrap();
    assert!(
        p_after_tiny < 0.15,
        "5 tiny instant layers must NOT inflate overall progress to ~50% when two ~29MB layers remain; got {p_after_tiny:.3}"
    );

    // Stream smooth ~300kB..29.93MB ticks across both large layers and transition layer 1 into Extracting.
    let mut prev_progress = p_after_tiny;
    let mut prev_downloaded = mgr.selected().unwrap().downloaded_bytes;
    let steps = [
        "95e67d9a68c4: Downloading [>                             ] 932.7kB/29.93MB",
        "11ce85efd65c: Downloading [>                             ] 302.7kB/29.03MB",
        "95e67d9a68c4: Downloading [=====>                        ] 5.291MB/29.93MB",
        "95e67d9a68c4: Downloading [===============>              ] 15.56MB/29.93MB",
        "95e67d9a68c4: Downloading [============================> ] 28.33MB/29.93MB",
        "95e67d9a68c4: Download complete",
        "95e67d9a68c4: Extracting [>                             ] 327.7kB/29.93MB",
        "95e67d9a68c4: Extracting [============>                 ] 12.78MB/29.93MB",
        "95e67d9a68c4: Extracting [==============================] 29.93MB/29.93MB",
        "95e67d9a68c4: Pull complete",
        "11ce85efd65c: Downloading [===============>              ] 15.06MB/29.03MB",
        "11ce85efd65c: Downloading [=============================>] 28.63MB/29.03MB",
        "11ce85efd65c: Download complete",
        "11ce85efd65c: Extracting [>                             ] 294.9kB/29.03MB",
        "11ce85efd65c: Extracting [========================>     ] 23.59MB/29.03MB",
        "11ce85efd65c: Pull complete",
    ];
    let mut progress_after_dl_complete = 0.0_f64;
    let mut progress_during_extract_start = 0.0_f64;
    for line in steps {
        mgr.apply_output(task_id, StreamChannel::Stdout, line, true);
        let task = mgr.selected().unwrap();
        let cur_p = task.progress.unwrap();
        assert!(
            cur_p + 1e-6 >= prev_progress,
            "overall progress must NEVER regress backwards (at '{line}': {prev_progress:.4} -> {cur_p:.4})"
        );
        assert!(
            task.downloaded_bytes >= prev_downloaded,
            "cumulative downloaded_bytes must NEVER regress when a layer switches to Extracting (at '{line}': {prev_downloaded} -> {})",
            task.downloaded_bytes
        );
        if line == "95e67d9a68c4: Download complete" {
            progress_after_dl_complete = cur_p;
        }
        if line.starts_with("95e67d9a68c4: Extracting [>") {
            progress_during_extract_start = cur_p;
        }
        prev_progress = cur_p;
        prev_downloaded = task.downloaded_bytes;
    }

    assert!(
        progress_during_extract_start >= progress_after_dl_complete,
        "starting Extracting must continue forward from Download complete ({progress_after_dl_complete:.4} -> {progress_during_extract_start:.4})"
    );
    assert!(
        prev_progress > 0.90 && prev_progress < 1.0,
        "after both 29MB layers complete while waiting for tiny layers/status, progress should sit smoothly near 95-99%, got {prev_progress:.4}"
    );
}

#[test]
fn dynamic_content_growth_in_task_center_and_sheets_never_clips_controls() {
    for (win_w, win_h) in [(1180_u32, 740_u32), (860_u32, 560_u32)] {
        let tmp = tempdir().expect("tempdir");
        let paths = AppPaths::for_root(tmp.path().to_path_buf());
        let cfg = AppConfig {
            theme: ThemeMode::Dark,
            language: LanguageMode::EnUs,
            registry_mirror: Some("docker.1panel.live".to_owned()),
            ..AppConfig::default()
        };
        let app = WslcGuiApp::new_for_test(Arc::new(MockDriver::new()), paths)
            .with_test_config(cfg)
            .with_test_snapshot(running_snapshot());
        let mut harness = Harness::with(Setup::new().size(win_w, win_h), app);

        harness.click(Role::Link, "Images");
        // Enqueue 3 tasks including a long registry-qualified name.
        for img in [
            "nginx:alpine",
            "postgres:16-alpine",
            "docker.1panel.live/library/redis:latest",
        ] {
            harness.click(Role::Button, "Pull");
            let input = harness
                .all(Role::TextInput)
                .into_iter()
                .min_by(|a, b| a.rect().y.total_cmp(&b.rect().y))
                .expect("image input")
                .center();
            harness.click_at(input);
            harness.type_text(img);
            let submit = harness
                .all(Role::Button)
                .into_iter()
                .filter(|b| b.name() == Some("Pull"))
                .max_by(|a, b| a.rect().y.total_cmp(&b.rect().y))
                .expect("Pull submit")
                .center();
            harness.click_at(submit);
            harness.frame();
            harness.frame();
        }

        let dispatched = harness.app.drain_dispatched_commands();
        let ids: Vec<u64> = dispatched
            .iter()
            .filter_map(|c| match c {
                AppCommand::PullImage { task_id, .. } => *task_id,
                _ => None,
            })
            .collect();
        let redis_id = *ids.last().expect("redis task id");

        // Feed 7 layers + 20 log lines into the active redis task (triggers major dynamic height growth!).
        for line in [
            "latest: Pulling from library/redis",
            "95e67d9a68c4: Downloading [======>   ] 14.01MB/29.93MB",
            "950bdbea42bb: Download complete",
            "9a4e1ad9185f: Download complete",
            "11ce85efd65c: Downloading [==>       ] 6.213MB/29.03MB",
            "418502f07e21: Download complete",
            "4f4fb700ef54: Download complete",
            "56e4631888c8: Download complete",
        ] {
            harness.app.push_test_event(AppEvent::TaskOutput {
                task_id: redis_id,
                channel: StreamChannel::Stdout,
                text: line.to_owned(),
                carriage_return: true,
            });
        }
        for i in 0..20 {
            harness.app.push_test_event(AppEvent::TaskOutput {
                task_id: redis_id,
                channel: StreamChannel::Stdout,
                text: format!("streamed log line #{i} with additional payload text"),
                carriage_return: false,
            });
        }
        harness.frame();
        harness.frame();

        // Open Task Center sheet.
        let header_pill = harness
            .all(Role::Button)
            .into_iter()
            .find(|b| b.name().is_some_and(|n| n.starts_with("Pulling (")))
            .expect("header pill")
            .center();
        harness.click_at(header_pill);
        harness.frame();
        harness.frame();

        let sheet = harness
            .find(Role::Dialog, "Image Pull & Tasks")
            .expect("Task Center sheet")
            .rect();
        let close_btn = harness
            .all(Role::Button)
            .into_iter()
            .filter(|b| b.name() == Some("Close") && b.rect().x >= sheet.x)
            .max_by(|a, b| a.rect().y.total_cmp(&b.rect().y))
            .expect("Close button in Task Center footer")
            .rect();
        assert!(
            close_btn.bottom() <= sheet.bottom() - 4.0 && close_btn.y >= sheet.y,
            "at {win_w}x{win_h}, Task Center footer Close button (y={}..{}) must NOT be clipped past sheet bottom ({})",
            close_btn.y,
            close_btn.bottom(),
            sheet.bottom()
        );

        // Every Cancel button in Task Queue / detail must stay strictly within sheet right edge.
        for btn in harness.all(Role::Button) {
            if btn
                .name()
                .is_some_and(|n| n.starts_with("Cancel ") || n == "Cancel Pull")
            {
                let r = btn.rect();
                assert!(
                    r.right() <= sheet.right() - 4.0,
                    "at {win_w}x{win_h}, button {:?} right ({}) overflowed sheet right ({})",
                    btn.name(),
                    r.right(),
                    sheet.right()
                );
            }
        }

        // Also verify Run Container sheet never clips its footer when Advanced Options + error expand!
        harness.click_at((
            close_btn.x + close_btn.w * 0.5,
            close_btn.y + close_btn.h * 0.5,
        ));
        harness.advance(std::time::Duration::from_millis(350));
        harness.frame();
        harness.click(Role::Link, "Containers");
        harness.click(Role::Button, "Run Container");
        harness.advance(std::time::Duration::from_millis(350));
        let run_sheet = harness
            .find(Role::Dialog, "Run Container")
            .expect("Run Container sheet")
            .rect();
        if let Some(adv) = harness.find(
            Role::Button,
            "Advanced Options (Resources, Mounts, Capabilities & Command)",
        ) && adv.rect().bottom() > run_sheet.bottom() - 120.0
        {
            harness.scroll_at(
                (
                    run_sheet.x + run_sheet.w * 0.5,
                    run_sheet.y + run_sheet.h * 0.45,
                ),
                0.0,
                260.0,
            );
            harness.frame();
            harness.frame();
        }
        harness.click(
            Role::Button,
            "Advanced Options (Resources, Mounts, Capabilities & Command)",
        );
        harness.frame();
        harness.frame();
        let run_submit = harness
            .all(Role::Button)
            .into_iter()
            .filter(|b| b.name() == Some("Run Container") && b.rect().x >= run_sheet.x)
            .max_by(|a, b| a.rect().y.total_cmp(&b.rect().y))
            .expect("Run Container submit button")
            .rect();
        // Trigger validation error (empty image) while Advanced Options is open.
        harness.click_at((
            run_submit.x + run_submit.w * 0.5,
            run_submit.y + run_submit.h * 0.5,
        ));
        harness.frame();
        harness.frame();
        let run_submit_after = harness
            .all(Role::Button)
            .into_iter()
            .filter(|b| b.name() == Some("Run Container") && b.rect().x >= run_sheet.x)
            .max_by(|a, b| a.rect().y.total_cmp(&b.rect().y))
            .expect("Run Container submit button after error")
            .rect();
        assert!(
            run_submit_after.bottom() <= run_sheet.bottom() - 4.0,
            "at {win_w}x{win_h}, Run Container footer ({}) must not be clipped past sheet bottom ({}) after expanding Advanced Options + error",
            run_submit_after.bottom(),
            run_sheet.bottom()
        );

        // Close Run Container, open Pull Image dialog, type `redis:latest` so mirror preview appears,
        // and verify the dialog grows cleanly without clipping its Pull / Cancel footer buttons.
        harness.click(Role::Button, "Cancel");
        harness.advance(std::time::Duration::from_millis(350));
        harness.frame();
        harness.click(Role::Link, "Images");
        harness.click(Role::Button, "Pull");
        harness.advance(std::time::Duration::from_millis(350));
        let pull_dialog_before = harness
            .find(Role::Dialog, "Pull Image")
            .expect("Pull Image dialog before typing")
            .rect();
        let img_input = harness
            .all(Role::TextInput)
            .into_iter()
            .min_by(|a, b| a.rect().y.total_cmp(&b.rect().y))
            .expect("Pull image input")
            .center();
        harness.click_at(img_input);
        harness.type_text("redis:latest");
        harness.frame();
        harness.frame();
        let pull_dialog_after = harness
            .find(Role::Dialog, "Pull Image")
            .expect("Pull Image dialog after mirror preview appears")
            .rect();
        let pull_submit = harness
            .all(Role::Button)
            .into_iter()
            .filter(|b| b.name() == Some("Pull"))
            .max_by(|a, b| a.rect().y.total_cmp(&b.rect().y))
            .expect("Pull submit button")
            .rect();
        assert!(
            pull_dialog_after.h >= pull_dialog_before.h,
            "at {win_w}x{win_h}, Pull Image dialog should expand when mirror preview appears ({} -> {})",
            pull_dialog_before.h,
            pull_dialog_after.h
        );
        assert!(
            pull_submit.bottom() <= pull_dialog_after.bottom() - 4.0,
            "at {win_w}x{win_h}, Pull submit button ({}) must stay inside Pull Image dialog ({})",
            pull_submit.bottom(),
            pull_dialog_after.bottom()
        );

        // Close Pull Image dialog and verify Error Inspector sheet never clips its footer even
        // with multiple errors + suggestion quick-action + command + raw output.
        harness.click(Role::Button, "Cancel");
        harness.advance(std::time::Duration::from_millis(350));
        harness.frame();
        for img in ["bad-a:1", "bad-b:2"] {
            harness.app.push_test_event(AppEvent::OperationFailed {
                op: OperationKind::PullImage,
                target: Some(img.to_owned()),
                raw_error: "Command `wslc image pull bad` exited with code 1: <html><body>502 Bad Gateway</body></html>".to_owned(),
                mirror_used: true,
                replace_toast_key: None,
            });
        }
        harness.frame();
        harness.advance(std::time::Duration::from_millis(350));
        harness.frame();
        let details_btn = harness
            .all(Role::Button)
            .into_iter()
            .find(|b| b.name() == Some("View Details"))
            .expect("toast View Details button")
            .center();
        harness.click_at(details_btn);
        harness.frame();
        harness.advance(std::time::Duration::from_millis(350));
        harness.frame();
        let err_sheet = harness
            .find(Role::Dialog, "Failed to pull image")
            .expect("Error Inspector sheet")
            .rect();
        let copy_full = harness
            .find(Role::Button, "Copy Full Error")
            .expect("Error Inspector Copy Full Error button")
            .rect();
        assert!(
            copy_full.bottom() <= err_sheet.bottom() - 4.0,
            "at {win_w}x{win_h}, Error Inspector footer ({}) must not be clipped past sheet bottom ({})",
            copy_full.bottom(),
            err_sheet.bottom()
        );
    }
}

#[test]
#[ignore = "requires live WSLC daemon and network outside sandbox"]
fn live_redis_pull_streams_smooth_monotonic_percentages() {
    use std::time::Instant;
    use wslc_driver::{CapabilityProbe, CliWslcDriver, ProcessExecutor, WslcDriver};

    let exe_name = if cfg!(windows) { "wslc.exe" } else { "wslc" };
    let wslc_path = std::env::var_os("PATH")
        .and_then(|p| {
            std::env::split_paths(&p)
                .map(|d| d.join(exe_name))
                .find(|c| c.is_file())
        })
        .expect("wslc.exe must be on PATH");

    let image = std::env::var("WSLC_SMOKE_PULL_IMAGE")
        .unwrap_or_else(|_| "docker.1panel.live/library/redis:latest".to_owned());

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async move {
        let executor = ProcessExecutor::noop();
        let probe = CapabilityProbe::new(executor.clone());
        let driver = CliWslcDriver::new(wslc_path, executor, probe);

        let _ = driver
            .image_remove(&SessionTarget::Default, &image, true, false)
            .await;

        let mut mgr = TaskManagerState::default();
        let task_id = mgr.start_pull_task(
            SessionTarget::Default,
            PullImageOptions {
                image: image.clone(),
                all_tags: false,
                quiet: false,
            },
            None,
            false,
            false,
        );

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

        let mut chunks = 0usize;
        let mut progress_steps = 0usize;
        let mut last_pct: Option<f64> = None;
        let mut last_dl: u64 = 0;

        while let Some(chunk) = stream.next_chunk().await {
            chunks += 1;
            mgr.apply_output(task_id, chunk.channel, &chunk.text, chunk.carriage_return);
            let task = mgr.selected().unwrap();
            if let Some(p) = task.progress {
                if let Some(prev) = last_pct {
                    assert!(
                        p + 1e-6 >= prev,
                        "progress regressed at chunk #{chunks} ({:?}): {prev:.4} -> {p:.4}",
                        chunk.text
                    );
                    if (p - prev).abs() >= 0.002 {
                        progress_steps += 1;
                        println!(
                            "[+{:>6}ms] {:5.1}%  ({}/{})  layers={}  line={}",
                            started.elapsed().as_millis(),
                            p * 100.0,
                            task.downloaded_bytes,
                            task.total_bytes,
                            task.layers.len(),
                            chunk.text
                        );
                    }
                } else {
                    progress_steps += 1;
                    println!(
                        "[+{:>6}ms] {:5.1}%  ({}/{})  layers={}  line={}",
                        started.elapsed().as_millis(),
                        p * 100.0,
                        task.downloaded_bytes,
                        task.total_bytes,
                        task.layers.len(),
                        chunk.text
                    );
                }
                last_pct = Some(p);
            }
            assert!(
                task.downloaded_bytes >= last_dl,
                "downloaded_bytes regressed: {last_dl} -> {}",
                task.downloaded_bytes
            );
            last_dl = task.downloaded_bytes;
        }

        let res = stream.finish().await.expect("live redis pull must succeed");
        mgr.finish_task(task_id, TaskOutcome::Succeeded);

        let _ = driver
            .image_remove(&SessionTarget::Default, &image, true, false)
            .await;

        println!(
            "DONE exit={:?} total={}ms chunks={chunks} distinct_progress_steps={progress_steps}",
            res.exit_code,
            started.elapsed().as_millis()
        );
        assert!(res.success());
        assert!(
            chunks >= 30,
            "expected rich real-time ConPTY stream (>=30 chunks), got {chunks}"
        );
        assert!(
            progress_steps >= 20,
            "expected smooth incremental percentage movement (>=20 distinct steps), got {progress_steps}"
        );
    });
}
