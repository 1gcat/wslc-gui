use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use cpui::App;
use cpui_test::{Harness, Role, Setup};
use tempfile::tempdir;
use wslc_core::{AppPaths, AppSnapshot, COMPOSE_PROJECT_LABEL, EngineHealth};
use wslc_driver::{
    ContainerState, ContainerSummary, EngineCapabilities, ImageSummary, MockDriver, NetworkSummary,
    RemoteStatus, ResourceKey, RunContainerOptions, SessionInfo, SessionTarget, VolumeSummary,
};
use wslc_gui::i18n::build_translations;
use wslc_gui::shell::WslcGuiApp;
use wslc_gui::state::{AppCommand, NavPage};
use wslc_gui::views::container_dialogs::RunContainerFormState;

fn caps_with(subcommands: &[(&str, &[&str])], flags: &[(&str, &[&str])]) -> EngineCapabilities {
    let mut sub_map = BTreeMap::new();
    for &(parent, children) in subcommands {
        sub_map.insert(
            parent.to_owned(),
            children
                .iter()
                .map(|s| (*s).to_owned())
                .collect::<BTreeSet<_>>(),
        );
    }
    let mut flag_map = BTreeMap::new();
    for &(cmd, names) in flags {
        flag_map.insert(
            cmd.to_owned(),
            names
                .iter()
                .map(|s| (*s).to_owned())
                .collect::<BTreeSet<_>>(),
        );
    }
    EngineCapabilities {
        raw_version: "wslc 3.0.5.0".to_owned(),
        parsed_version: None,
        subcommands: sub_map,
        flags: flag_map,
    }
}

fn base_sessions() -> Vec<SessionInfo> {
    vec![
        SessionInfo {
            name: "default".to_owned(),
            state: "running".to_owned(),
            is_default: true,
            ..SessionInfo::default()
        },
        SessionInfo {
            name: "staging".to_owned(),
            state: "running".to_owned(),
            is_default: false,
            ..SessionInfo::default()
        },
    ]
}

fn make_harness(
    driver: Arc<MockDriver>,
    snapshot: AppSnapshot,
    remote_status: RemoteStatus,
    rt: &tokio::runtime::Runtime,
) -> Harness<WslcGuiApp> {
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().to_path_buf());
    let app = WslcGuiApp::new_for_test(driver, paths)
        .with_test_snapshot(snapshot)
        .with_test_remote_status(remote_status)
        .with_test_runtime(rt.handle().clone());
    // Keep tempdir alive via leaked Box? Better: store only paths; temp dirs are small and cleaned on process exit,
    // actually we don't write anything to `paths` during these tests, so dropping `tmp` is completely fine.
    Harness::with(Setup::new().size(1280, 900), app)
}

#[test]
fn container_detail_hides_changes_tab_when_diff_unsupported_and_shows_when_supported() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let c_key = ResourceKey::new(SessionTarget::Default, "cid-web-1");
    let mut containers = BTreeMap::new();
    containers.insert(
        c_key.clone(),
        ContainerSummary {
            id: "cid-web-1".to_owned(),
            name: "web_app".to_owned(),
            image: "nginx:alpine".to_owned(),
            state: ContainerState::Running,
            status: "Up 5m".to_owned(),
            ..ContainerSummary::default()
        },
    );

    // Case 1: diff unsupported -> Changes tab MUST NOT be rendered.
    let driver_no_diff = Arc::new(MockDriver::new());
    let snap_no_diff = AppSnapshot {
        engine_health: EngineHealth::Running,
        capabilities: EngineCapabilities::default(),
        sessions: vec![SessionInfo {
            name: "default".to_owned(),
            state: "running".to_owned(),
            is_default: true,
            ..SessionInfo::default()
        }],
        containers: containers.clone(),
        ..AppSnapshot::default()
    };
    let mut h_no_diff = make_harness(driver_no_diff, snap_no_diff, RemoteStatus::Unavailable, &rt);
    h_no_diff.click(Role::Link, "Containers");
    h_no_diff.click(Role::Button, "web_app");
    assert_eq!(
        h_no_diff.app.active_page(),
        &NavPage::ContainerDetail(c_key.clone())
    );
    assert!(h_no_diff.find(Role::Tab, "Logs").is_some());
    assert!(h_no_diff.find(Role::Tab, "Summary").is_some());
    assert!(h_no_diff.find(Role::Tab, "Stats").is_some());
    assert!(h_no_diff.find(Role::Tab, "Inspect").is_some());
    assert!(h_no_diff.find(Role::Tab, "Files").is_some());
    assert!(
        h_no_diff.find(Role::Tab, "Changes").is_none(),
        "Changes tab must be hidden when caps.supports_container_diff() is false"
    );

    // Case 2: diff supported -> Changes tab MUST be rendered.
    let driver_with_diff = Arc::new(MockDriver::new());
    let diff_caps = caps_with(&[("container", &["diff"])], &[]);
    assert!(diff_caps.supports_container_diff());
    driver_with_diff.state().capabilities = diff_caps.clone();
    let snap_with_diff = AppSnapshot {
        engine_health: EngineHealth::Running,
        capabilities: diff_caps,
        sessions: vec![SessionInfo {
            name: "default".to_owned(),
            state: "running".to_owned(),
            is_default: true,
            ..SessionInfo::default()
        }],
        containers,
        ..AppSnapshot::default()
    };
    let mut h_with_diff = make_harness(
        driver_with_diff,
        snap_with_diff,
        RemoteStatus::Unavailable,
        &rt,
    );
    h_with_diff.click(Role::Link, "Containers");
    h_with_diff.click(Role::Button, "web_app");
    assert!(
        h_with_diff.find(Role::Tab, "Changes").is_some(),
        "Changes tab must be shown when caps.supports_container_diff() is true"
    );
}

#[test]
fn volumes_view_shows_nfs_badge_and_blocks_unsafe_wslcr_delete() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let driver = Arc::new(MockDriver::new());
    let vol_key = ResourceKey::new(SessionTarget::Default, "wslcr_a1b2c3");
    let mut volumes = BTreeMap::new();
    volumes.insert(
        vol_key,
        VolumeSummary {
            name: "wslcr_a1b2c3".to_owned(),
            driver: "guest".to_owned(),
            ..VolumeSummary::default()
        },
    );
    let snapshot = AppSnapshot {
        engine_health: EngineHealth::Running,
        sessions: vec![SessionInfo {
            name: "default".to_owned(),
            state: "running".to_owned(),
            is_default: true,
            ..SessionInfo::default()
        }],
        volumes,
        ..AppSnapshot::default()
    };

    let mut harness = make_harness(driver.clone(), snapshot, RemoteStatus::Unavailable, &rt);
    harness.click(Role::Link, "Volumes");
    assert_eq!(harness.app.active_page(), &NavPage::Volumes);
    assert!(harness.find(Role::Label, "wslcr_a1b2c3").is_some());
    assert!(
        harness
            .find(Role::Label, "NFS Share (wslc-remote)")
            .is_some(),
        "wslcr_* volume must show NFS Share (wslc-remote) badge"
    );

    // Clicking Remove must open an explicit host-data-loss danger confirmation dialog
    // and MUST NOT call driver.volume_remove without confirmation.
    harness.click(Role::Button, "Remove");
    assert!(
        harness.find(Role::Label, "host directory files").is_some()
            || harness
                .find(Role::Heading, "Unsafe Remote Volume Deletion")
                .is_some(),
        "expected explicit host-data-loss danger warning dialog"
    );
    assert!(
        driver
            .recorded_calls()
            .iter()
            .all(|call| call.op != "volume_remove"),
        "MockDriver::volume_remove must NOT be called before explicit danger confirmation"
    );

    // Cancel keeps volume untouched.
    harness.click(Role::Button, "Cancel");
    assert!(
        driver
            .recorded_calls()
            .iter()
            .all(|call| call.op != "volume_remove"),
        "MockDriver::volume_remove must NOT be called after cancelling danger warning"
    );
}

#[test]
fn networks_create_dialog_gates_ipv6_by_capabilities() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let mut networks = BTreeMap::new();
    networks.insert(
        ResourceKey::new(SessionTarget::Default, "net-bridge"),
        NetworkSummary {
            id: "net-bridge".to_owned(),
            name: "bridge".to_owned(),
            driver: "bridge".to_owned(),
            ..NetworkSummary::default()
        },
    );

    // Case 1: ipv6 unsupported -> Enable IPv6 switch must be absent or disabled.
    let driver_no_ipv6 = Arc::new(MockDriver::new());
    let snap_no_ipv6 = AppSnapshot {
        engine_health: EngineHealth::Running,
        capabilities: EngineCapabilities::default(),
        sessions: vec![SessionInfo {
            name: "default".to_owned(),
            state: "running".to_owned(),
            is_default: true,
            ..SessionInfo::default()
        }],
        networks: networks.clone(),
        ..AppSnapshot::default()
    };
    let mut h_no_ipv6 = make_harness(driver_no_ipv6, snap_no_ipv6, RemoteStatus::Unavailable, &rt);
    h_no_ipv6.click(Role::Link, "Networks");
    h_no_ipv6.click(Role::Button, "Create Network");
    let no_ipv6_switch = h_no_ipv6.find(Role::Switch, "Enable IPv6");
    assert!(
        no_ipv6_switch.is_none(),
        "Enable IPv6 switch must be hidden when caps.supports_network_ipv6() is false"
    );

    // Case 2: ipv6 supported -> Enable IPv6 switch must be visible and toggleable.
    let driver_ipv6 = Arc::new(MockDriver::new());
    let ipv6_caps = caps_with(&[], &[("network create", &["ipv6"])]);
    assert!(ipv6_caps.supports_network_ipv6());
    let snap_ipv6 = AppSnapshot {
        engine_health: EngineHealth::Running,
        capabilities: ipv6_caps,
        sessions: vec![SessionInfo {
            name: "default".to_owned(),
            state: "running".to_owned(),
            is_default: true,
            ..SessionInfo::default()
        }],
        networks,
        ..AppSnapshot::default()
    };
    let mut h_ipv6 = make_harness(driver_ipv6, snap_ipv6, RemoteStatus::Unavailable, &rt);
    h_ipv6.click(Role::Link, "Networks");
    h_ipv6.click(Role::Button, "Create Network");
    assert!(
        h_ipv6.find(Role::Switch, "Enable IPv6").is_some(),
        "Enable IPv6 switch must be present when caps.supports_network_ipv6() is true"
    );
}

#[test]
fn containers_view_groups_compose_vs_standalone_and_executes_bulk_stop() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let driver = Arc::new(MockDriver::new());

    let mut compose_labels = BTreeMap::new();
    compose_labels.insert(COMPOSE_PROJECT_LABEL.to_owned(), "blog-stack".to_owned());

    let mut containers = BTreeMap::new();
    containers.insert(
        ResourceKey::new(SessionTarget::Default, "cid-blog-web"),
        ContainerSummary {
            id: "cid-blog-web".to_owned(),
            name: "blog_web".to_owned(),
            image: "nginx:alpine".to_owned(),
            state: ContainerState::Running,
            status: "Up 2m".to_owned(),
            labels: compose_labels,
            ..ContainerSummary::default()
        },
    );
    containers.insert(
        ResourceKey::new(
            SessionTarget::Named("staging".to_owned()),
            "cid-redis-stage",
        ),
        ContainerSummary {
            id: "cid-redis-stage".to_owned(),
            name: "redis_stage".to_owned(),
            image: "redis:7".to_owned(),
            state: ContainerState::Running,
            status: "Up 1m".to_owned(),
            ..ContainerSummary::default()
        },
    );

    let snapshot = AppSnapshot {
        engine_health: EngineHealth::Running,
        sessions: base_sessions(),
        containers,
        ..AppSnapshot::default()
    };

    let mut harness = make_harness(driver.clone(), snapshot, RemoteStatus::Unavailable, &rt);
    harness.click(Role::Link, "Containers");
    assert_eq!(harness.app.active_page(), &NavPage::Containers);

    // Grouping headers must distinguish Compose project vs Standalone.
    assert!(
        harness.find(Role::Label, "blog-stack").is_some(),
        "expected Compose group header for blog-stack"
    );
    assert!(
        harness.find(Role::Label, "Standalone").is_some(),
        "expected Standalone group header"
    );

    // Enable Select mode, select both running containers across distinct sessions, click bulk Stop.
    harness.click(Role::Button, "Select");
    harness.click(Role::CheckBox, "Select blog_web");
    harness.click(Role::CheckBox, "Select redis_stage");
    harness.click(Role::Button, "Stop Selected");

    let stop_calls: Vec<_> = driver
        .recorded_calls()
        .into_iter()
        .filter(|c| c.op == "container_stop")
        .collect();
    assert_eq!(
        stop_calls.len(),
        2,
        "expected 2 container_stop calls, got {stop_calls:?}"
    );
    assert!(stop_calls.iter().any(|c| {
        c.session == SessionTarget::Default
            && c.args.first().map(String::as_str) == Some("cid-blog-web")
    }));
    assert!(stop_calls.iter().any(|c| {
        c.session == SessionTarget::Named("staging".to_owned())
            && c.args.first().map(String::as_str) == Some("cid-redis-stage")
    }));
}

#[test]
fn translations_remain_complete_after_adding_core_views() {
    let problems = build_translations().check();
    assert!(
        problems.is_empty(),
        "Fluent translation check failed:\n{}",
        problems.join("\n")
    );
}

#[test]
fn push_dialog_gates_all_tags_on_image_push_flag() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let mut images = BTreeMap::new();
    images.insert(
        ResourceKey::new(SessionTarget::Default, "sha256:abc123def456"),
        ImageSummary {
            id: "sha256:abc123def456".to_owned(),
            repository: "myrepo/app".to_owned(),
            tag: "v1".to_owned(),
            ..ImageSummary::default()
        },
    );

    // Case 1: pull supports --all-tags, push does NOT -> Push dialog must hide checkbox.
    let pull_only_caps = caps_with(&[], &[("image pull", &["all-tags"])]);
    let snap_pull_only = AppSnapshot {
        engine_health: EngineHealth::Running,
        capabilities: pull_only_caps,
        sessions: vec![SessionInfo {
            name: "default".to_owned(),
            state: "running".to_owned(),
            is_default: true,
            ..SessionInfo::default()
        }],
        images: images.clone(),
        ..AppSnapshot::default()
    };
    let mut h_pull_only = make_harness(
        Arc::new(MockDriver::new()),
        snap_pull_only,
        RemoteStatus::Unavailable,
        &rt,
    );
    h_pull_only.click(Role::Link, "Images");
    h_pull_only.click(Role::Button, "More actions");
    h_pull_only.click(Role::MenuItem, "Push");
    assert!(
        h_pull_only.find(Role::CheckBox, "--all-tags").is_none(),
        "Push dialog must NOT show --all-tags when only image pull advertises it"
    );

    // Case 2: push supports --all-tags, pull does NOT -> Push dialog must show checkbox.
    let push_only_caps = caps_with(&[], &[("image push", &["all-tags"])]);
    let snap_push_only = AppSnapshot {
        engine_health: EngineHealth::Running,
        capabilities: push_only_caps,
        sessions: vec![SessionInfo {
            name: "default".to_owned(),
            state: "running".to_owned(),
            is_default: true,
            ..SessionInfo::default()
        }],
        images,
        ..AppSnapshot::default()
    };
    let mut h_push_only = make_harness(
        Arc::new(MockDriver::new()),
        snap_push_only,
        RemoteStatus::Unavailable,
        &rt,
    );
    h_push_only.click(Role::Link, "Images");
    h_push_only.click(Role::Button, "More actions");
    h_push_only.click(Role::MenuItem, "Push");
    assert!(
        h_push_only.find(Role::CheckBox, "--all-tags").is_some(),
        "Push dialog must show --all-tags when image push advertises it"
    );
}

#[test]
fn run_container_form_round_trips_quoted_command_and_unmodeled_fields() {
    let mut labels = BTreeMap::new();
    labels.insert("com.example.role".to_owned(), "worker".to_owned());
    let original = RunContainerOptions {
        image: "alpine:3.20".to_owned(),
        name: Some("quoted-test".to_owned()),
        detach: true,
        networks: vec!["front".to_owned(), "back".to_owned()],
        labels: labels.clone(),
        user: Some("1000:1000".to_owned()),
        workdir: Some("/workspace".to_owned()),
        entrypoint: Some("/usr/bin/env".to_owned()),
        hostname: Some("worker-01".to_owned()),
        env_files: vec![".env".to_owned()],
        tmpfs: vec!["/tmp".to_owned()],
        command: vec![
            "sh".to_owned(),
            "-c".to_owned(),
            "echo hello world".to_owned(),
        ],
        extra_args: vec!["--future-flag".to_owned()],
        ..RunContainerOptions::default()
    };

    let mut form = RunContainerFormState::default();
    form.apply_options(&original);
    let round_tripped = form.to_options().expect("round-trip should succeed");

    assert_eq!(
        round_tripped.command,
        vec!["sh", "-c", "echo hello world"],
        "quoted command arguments must round-trip losslessly"
    );
    assert_eq!(round_tripped.networks, vec!["front", "back"]);
    assert_eq!(round_tripped.labels, labels);
    assert_eq!(round_tripped.user.as_deref(), Some("1000:1000"));
    assert_eq!(round_tripped.workdir.as_deref(), Some("/workspace"));
    assert_eq!(round_tripped.entrypoint.as_deref(), Some("/usr/bin/env"));
    assert_eq!(round_tripped.hostname.as_deref(), Some("worker-01"));
    assert_eq!(round_tripped.env_files, vec![".env"]);
    assert_eq!(round_tripped.tmpfs, vec!["/tmp"]);
    assert_eq!(round_tripped.extra_args, vec!["--future-flag"]);
}

#[test]
fn containers_bulk_remove_requires_confirmation_and_drops_hidden_selections() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let driver = Arc::new(MockDriver::new());
    let mut containers = BTreeMap::new();
    containers.insert(
        ResourceKey::new(SessionTarget::Default, "cid-run-1"),
        ContainerSummary {
            id: "cid-run-1".to_owned(),
            name: "api_live".to_owned(),
            image: "nginx:alpine".to_owned(),
            state: ContainerState::Running,
            status: "Up 2m".to_owned(),
            ..ContainerSummary::default()
        },
    );
    containers.insert(
        ResourceKey::new(SessionTarget::Default, "cid-stop-2"),
        ContainerSummary {
            id: "cid-stop-2".to_owned(),
            name: "old_job".to_owned(),
            image: "alpine:3.20".to_owned(),
            state: ContainerState::Exited,
            status: "Exited (0)".to_owned(),
            ..ContainerSummary::default()
        },
    );
    let snapshot = AppSnapshot {
        engine_health: EngineHealth::Running,
        sessions: vec![SessionInfo {
            name: "default".to_owned(),
            state: "running".to_owned(),
            is_default: true,
            ..SessionInfo::default()
        }],
        containers,
        ..AppSnapshot::default()
    };

    let mut harness = make_harness(driver.clone(), snapshot, RemoteStatus::Unavailable, &rt);
    harness.click(Role::Link, "Containers");
    harness.click(Role::Button, "Select");
    harness.click(Role::CheckBox, "Select api_live");
    harness.click(Role::CheckBox, "Select old_job");

    // Hide stopped containers: old_job must be pruned from bulk selection automatically.
    harness.click(Role::Switch, "Show stopped");
    assert!(
        harness.find(Role::Label, "1 selected").is_some(),
        "hiding stopped rows must drop hidden containers from bulk selection"
    );

    // Clicking Remove Selected must open confirmation dialog instead of removing immediately.
    harness.click(Role::Button, "Remove Selected");
    assert!(
        harness
            .find(Role::Heading, "Remove 1 selected container(s)?")
            .is_some(),
        "bulk remove must open danger confirmation dialog"
    );
    assert!(
        driver
            .recorded_calls()
            .iter()
            .all(|call| call.op != "container_remove"),
        "container_remove must NOT fire before confirmation"
    );

    harness.click(Role::Button, "Remove");
    let remove_calls: Vec<_> = driver
        .recorded_calls()
        .into_iter()
        .filter(|c| c.op == "container_remove")
        .collect();
    assert_eq!(remove_calls.len(), 1);
    assert_eq!(
        remove_calls[0].args.first().map(String::as_str),
        Some("cid-run-1")
    );
}

#[test]
fn volumes_bulk_remove_blocks_unsafe_wslcr_until_confirmed() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let driver = Arc::new(MockDriver::new());
    let mut volumes = BTreeMap::new();
    volumes.insert(
        ResourceKey::new(SessionTarget::Default, "wslcr_bulk1"),
        VolumeSummary {
            name: "wslcr_bulk1".to_owned(),
            driver: "guest".to_owned(),
            ..VolumeSummary::default()
        },
    );
    volumes.insert(
        ResourceKey::new(SessionTarget::Default, "data_safe"),
        VolumeSummary {
            name: "data_safe".to_owned(),
            driver: "guest".to_owned(),
            ..VolumeSummary::default()
        },
    );
    let snapshot = AppSnapshot {
        engine_health: EngineHealth::Running,
        sessions: vec![SessionInfo {
            name: "default".to_owned(),
            state: "running".to_owned(),
            is_default: true,
            ..SessionInfo::default()
        }],
        volumes,
        ..AppSnapshot::default()
    };

    let mut harness = make_harness(driver.clone(), snapshot, RemoteStatus::Unavailable, &rt);
    harness.click(Role::Link, "Volumes");
    harness.click(Role::Button, "Select");
    harness.click(Role::CheckBox, "Select wslcr_bulk1");
    harness.click(Role::CheckBox, "Select data_safe");
    harness.click(Role::Button, "Remove Selected");

    assert!(
        harness
            .find(Role::Heading, "Unsafe Remote Volume Deletion")
            .is_some(),
        "bulk remove including an unsafe wslcr_* volume must open host-data-loss dialog"
    );
    assert!(
        driver
            .recorded_calls()
            .iter()
            .all(|call| call.op != "volume_remove"),
        "neither safe nor unsafe volumes may be deleted before explicit confirmation"
    );
}

#[test]
fn close_requested_and_detail_remove_emit_stop_container_logs() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let c_key = ResourceKey::new(SessionTarget::Default, "cid-log-stop");
    let mut containers = BTreeMap::new();
    containers.insert(
        c_key,
        ContainerSummary {
            id: "cid-log-stop".to_owned(),
            name: "log_worker".to_owned(),
            image: "nginx:alpine".to_owned(),
            state: ContainerState::Running,
            status: "Up 1m".to_owned(),
            ..ContainerSummary::default()
        },
    );
    let snapshot = AppSnapshot {
        engine_health: EngineHealth::Running,
        sessions: vec![SessionInfo {
            name: "default".to_owned(),
            state: "running".to_owned(),
            is_default: true,
            ..SessionInfo::default()
        }],
        containers,
        ..AppSnapshot::default()
    };

    let mut harness = make_harness(
        Arc::new(MockDriver::new()),
        snapshot,
        RemoteStatus::Unavailable,
        &rt,
    );
    harness.click(Role::Link, "Containers");
    harness.click(Role::Button, "log_worker");
    let _ = harness.app.drain_dispatched_commands();

    harness.click(Role::Button, "Remove");
    // Confirm the remove alert dialog button inside the modal.
    harness.click(Role::Button, "Remove");
    let cmds = harness.app.drain_dispatched_commands();
    assert!(
        cmds.contains(&AppCommand::StopContainerLogs),
        "confirming container removal in detail view must emit StopContainerLogs, got {cmds:?}"
    );

    assert!(harness.app.close_requested(cpui::Window::MAIN));
    let close_cmds = harness.app.drain_dispatched_commands();
    assert!(
        close_cmds.contains(&AppCommand::StopContainerLogs),
        "closing Window::MAIN must emit StopContainerLogs, got {close_cmds:?}"
    );
}

#[test]
fn volumes_cancel_bulk_then_confirm_single_unsafe_does_not_delete_safe_volume() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let driver = Arc::new(MockDriver::new());
    let mut volumes = BTreeMap::new();
    // Named so `wslcr_leak1` sorts before `zzz_safe_keep` in BTreeMap order,
    // ensuring single-row `Remove` targets `wslcr_leak1`.
    volumes.insert(
        ResourceKey::new(SessionTarget::Default, "wslcr_leak1"),
        VolumeSummary {
            name: "wslcr_leak1".to_owned(),
            driver: "guest".to_owned(),
            ..VolumeSummary::default()
        },
    );
    volumes.insert(
        ResourceKey::new(SessionTarget::Default, "zzz_safe_keep"),
        VolumeSummary {
            name: "zzz_safe_keep".to_owned(),
            driver: "guest".to_owned(),
            ..VolumeSummary::default()
        },
    );
    let snapshot = AppSnapshot {
        engine_health: EngineHealth::Running,
        sessions: vec![SessionInfo {
            name: "default".to_owned(),
            state: "running".to_owned(),
            is_default: true,
            ..SessionInfo::default()
        }],
        volumes,
        ..AppSnapshot::default()
    };

    let mut harness = make_harness(driver.clone(), snapshot, RemoteStatus::Unavailable, &rt);
    harness.click(Role::Link, "Volumes");
    harness.click(Role::Button, "Select");
    harness.click(Role::CheckBox, "Select wslcr_leak1");
    harness.click(Role::CheckBox, "Select zzz_safe_keep");
    harness.click(Role::Button, "Remove Selected");

    assert!(
        harness
            .find(Role::Heading, "Unsafe Remote Volume Deletion")
            .is_some(),
        "expected unsafe remote volume dialog for bulk delete"
    );
    harness.click(Role::Button, "Cancel");
    assert!(
        driver
            .recorded_calls()
            .iter()
            .all(|call| call.op != "volume_remove"),
        "cancelling bulk delete must not remove any volume"
    );

    // Exit Select mode and trigger single-row Remove on `wslcr_leak1` (first row by y).
    harness.click(Role::Button, "Done");
    let first_remove_center = harness
        .all(Role::Button)
        .into_iter()
        .filter(|el| el.name() == Some("Remove"))
        .min_by(|a, b| a.rect().y.total_cmp(&b.rect().y))
        .expect("expected Remove button for wslcr_leak1")
        .center();
    harness.click_at(first_remove_center);
    assert!(
        harness
            .find(Role::Heading, "Unsafe Remote Volume Deletion")
            .is_some(),
        "expected unsafe remote volume dialog for single-row delete"
    );
    harness.click(Role::Button, "Delete anyway (unsafe)");

    let remove_calls: Vec<_> = driver
        .recorded_calls()
        .into_iter()
        .filter(|c| c.op == "volume_remove")
        .collect();
    assert_eq!(
        remove_calls.len(),
        1,
        "confirming single-row unsafe delete must NOT drain stale bulk safe volumes: {remove_calls:?}"
    );
    assert_eq!(
        remove_calls[0].args.first().map(String::as_str),
        Some("wslcr_leak1")
    );
}

#[test]
fn format_json_pretty_strips_localized_banner_and_preserves_plain_text() {
    let raw = "版权所有 (c) Microsoft Corporation。保留所有权利。\r\n有关此产品的隐私信息，请访问 https://aka.ms/privacy。\r\n\r\n[{\"Id\":\"c1\",\"Config\":{\"Env\":[\"APP_ENV=prod\"]}}]";
    let formatted = wslc_gui::views::format_json_pretty(raw);
    assert!(
        !formatted.contains("Microsoft Corporation"),
        "banner must be stripped: {formatted}"
    );
    let parsed: serde_json::Value =
        serde_json::from_str(&formatted).expect("formatted output must be valid JSON");
    assert_eq!(parsed[0]["Id"], "c1");
    assert_eq!(parsed[0]["Config"]["Env"][0], "APP_ENV=prod");

    let plain = "not json output";
    assert_eq!(wslc_gui::views::format_json_pretty(plain), plain);
}

#[test]
fn keyboard_shortcuts_escape_and_ctrl_digits_stop_container_logs() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let c_key = ResourceKey::new(SessionTarget::Default, "cid-shortcut-1");
    let mut containers = BTreeMap::new();
    containers.insert(
        c_key.clone(),
        ContainerSummary {
            id: "cid-shortcut-1".to_owned(),
            name: "shortcut_web".to_owned(),
            image: "nginx:alpine".to_owned(),
            state: ContainerState::Running,
            status: "Up 1m".to_owned(),
            ..ContainerSummary::default()
        },
    );
    let snapshot = AppSnapshot {
        engine_health: EngineHealth::Running,
        sessions: vec![SessionInfo {
            name: "default".to_owned(),
            state: "running".to_owned(),
            is_default: true,
            ..SessionInfo::default()
        }],
        containers,
        ..AppSnapshot::default()
    };

    let mut harness = make_harness(
        Arc::new(MockDriver::new()),
        snapshot,
        RemoteStatus::Unavailable,
        &rt,
    );

    // Enter ContainerDetail and press Escape -> must return to Containers and stop logs.
    harness.click(Role::Link, "Containers");
    harness.click(Role::Button, "shortcut_web");
    assert_eq!(
        harness.app.active_page(),
        &NavPage::ContainerDetail(c_key.clone())
    );
    let _ = harness.app.drain_dispatched_commands();

    harness.key(cpui::Key::Escape);
    assert_eq!(harness.app.active_page(), &NavPage::Containers);
    let esc_cmds = harness.app.drain_dispatched_commands();
    assert!(
        esc_cmds.contains(&AppCommand::StopContainerLogs),
        "pressing Esc in ContainerDetail must emit StopContainerLogs, got {esc_cmds:?}"
    );

    // Re-enter ContainerDetail and press Ctrl+1 (Dashboard) -> must navigate and stop logs.
    harness.click(Role::Button, "shortcut_web");
    assert_eq!(harness.app.active_page(), &NavPage::ContainerDetail(c_key));
    let _ = harness.app.drain_dispatched_commands();

    harness.shortcut(cpui::Shortcut::new('1').ctrl());
    assert_eq!(harness.app.active_page(), &NavPage::Dashboard);
    let ctrl_cmds = harness.app.drain_dispatched_commands();
    assert!(
        ctrl_cmds.contains(&AppCommand::StopContainerLogs),
        "pressing Ctrl+1 in ContainerDetail must emit StopContainerLogs, got {ctrl_cmds:?}"
    );
}

#[test]
fn endpoints_requests_favicon_ico_and_decodes_ico_bitmaps() {
    // 1. Endpoints view requests `/favicon.ico` (not root HTML) when favicon_enabled = true.
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().to_path_buf());
    let snapshot = AppSnapshot {
        engine_health: EngineHealth::Running,
        sessions: vec![SessionInfo {
            name: "default".to_owned(),
            state: "running".to_owned(),
            is_default: true,
            ..SessionInfo::default()
        }],
        endpoints: vec![wslc_core::EndpointEntry {
            key: ResourceKey::new(SessionTarget::Default, "cid-ep-1"),
            container_name: "web_ep".to_owned(),
            image: "nginx:alpine".to_owned(),
            host_ip: Some("127.0.0.1".to_owned()),
            host_port: 8080,
            container_port: Some(80),
            protocol: wslc_driver::PortProtocol::Tcp,
        }],
        ..AppSnapshot::default()
    };
    let cfg = wslc_core::AppConfig {
        favicon_enabled: true,
        language: wslc_core::LanguageMode::EnUs,
        theme: wslc_core::ThemeMode::Light,
        ..wslc_core::AppConfig::default()
    };
    let app = WslcGuiApp::new_for_test(Arc::new(MockDriver::new()), paths)
        .with_test_config(cfg)
        .with_test_snapshot(snapshot)
        .with_test_runtime(rt.handle().clone());
    let mut harness = Harness::with(Setup::new().size(1280, 900), app);
    harness.click(Role::Link, "Endpoints");
    let cmds = harness.app.drain_dispatched_commands();
    assert!(
        cmds.contains(&AppCommand::ResolveFavicon {
            url: "http://127.0.0.1:8080/favicon.ico".to_owned()
        }),
        "Endpoints must request /favicon.ico instead of root HTML, got {cmds:?}"
    );

    // 2. PNG-framed `.ico` decodes into a valid Bitmap.
    let png_bytes: &[u8] = include_bytes!("../../assets/generated/tray-healthy.png");
    let mut png_ico = Vec::new();
    // ICONDIR: reserved=0, type=1, count=1
    png_ico.extend_from_slice(&[0, 0, 1, 0, 1, 0]);
    // ICONDIRENTRY: 32x32, color_count=0, reserved=0, planes=1, bpp=32, size, offset=22
    png_ico.extend_from_slice(&[32, 32, 0, 0, 1, 0, 32, 0]);
    png_ico.extend_from_slice(&(png_bytes.len() as u32).to_le_bytes());
    png_ico.extend_from_slice(&22u32.to_le_bytes());
    png_ico.extend_from_slice(png_bytes);
    assert!(
        wslc_gui::views::decode_favicon_bitmap(&png_ico).is_some(),
        "PNG-framed .ico must decode cleanly"
    );

    // 3. 32-bit uncompressed DIB `.ico` (2x2 BGRA) decodes into a valid Bitmap.
    let mut dib32_payload = Vec::new();
    dib32_payload.extend_from_slice(&40u32.to_le_bytes()); // biSize
    dib32_payload.extend_from_slice(&2i32.to_le_bytes()); // biWidth = 2
    dib32_payload.extend_from_slice(&4i32.to_le_bytes()); // biHeight = 2*2 (XOR+AND)
    dib32_payload.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    dib32_payload.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    dib32_payload.extend_from_slice(&[0u8; 24]); // compression=0 + remaining header fields
    // 2x2 BGRA pixels (16 bytes) + 2 rows of 4-byte aligned AND mask (8 bytes)
    dib32_payload.extend_from_slice(&[
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
    ]);
    dib32_payload.extend_from_slice(&[0u8; 8]);
    let mut dib32_ico = Vec::new();
    dib32_ico.extend_from_slice(&[0, 0, 1, 0, 1, 0]);
    dib32_ico.extend_from_slice(&[2, 2, 0, 0, 1, 0, 32, 0]);
    dib32_ico.extend_from_slice(&(dib32_payload.len() as u32).to_le_bytes());
    dib32_ico.extend_from_slice(&22u32.to_le_bytes());
    dib32_ico.extend_from_slice(&dib32_payload);
    assert!(
        wslc_gui::views::decode_favicon_bitmap(&dib32_ico).is_some(),
        "32-bit DIB .ico must decode cleanly"
    );

    // 4. 24-bit DIB + AND mask `.ico` decodes into a valid Bitmap.
    let mut dib24_payload = Vec::new();
    dib24_payload.extend_from_slice(&40u32.to_le_bytes());
    dib24_payload.extend_from_slice(&2i32.to_le_bytes());
    dib24_payload.extend_from_slice(&4i32.to_le_bytes());
    dib24_payload.extend_from_slice(&1u16.to_le_bytes());
    dib24_payload.extend_from_slice(&24u16.to_le_bytes());
    dib24_payload.extend_from_slice(&[0u8; 24]);
    // Each 2px 24-bit row = 6 bytes padded to 8 bytes (2 rows = 16 bytes) + 8-byte AND mask
    dib24_payload.extend_from_slice(&[
        10, 20, 30, 40, 50, 60, 0, 0, 70, 80, 90, 100, 110, 120, 0, 0,
    ]);
    dib24_payload.extend_from_slice(&[0u8; 8]);
    let mut dib24_ico = Vec::new();
    dib24_ico.extend_from_slice(&[0, 0, 1, 0, 1, 0]);
    dib24_ico.extend_from_slice(&[2, 2, 0, 0, 1, 0, 24, 0]);
    dib24_ico.extend_from_slice(&(dib24_payload.len() as u32).to_le_bytes());
    dib24_ico.extend_from_slice(&22u32.to_le_bytes());
    dib24_ico.extend_from_slice(&dib24_payload);
    assert!(
        wslc_gui::views::decode_favicon_bitmap(&dib24_ico).is_some(),
        "24-bit DIB .ico must decode cleanly"
    );

    // 5. Raw HTML returns None cleanly.
    assert!(wslc_gui::views::decode_favicon_bitmap(b"<!doctype html><html></html>").is_none());
}

#[test]
fn mirror_preview_wraps_full_address_above_bypass_checkbox_in_pull_and_run_dialogs() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().to_path_buf());
    let snapshot = AppSnapshot {
        engine_health: EngineHealth::Running,
        sessions: vec![SessionInfo {
            name: "default".to_owned(),
            state: "running".to_owned(),
            is_default: true,
            ..SessionInfo::default()
        }],
        ..AppSnapshot::default()
    };
    let cfg = wslc_core::AppConfig {
        registry_mirror: Some("docker.xuanyuan.me".to_owned()),
        language: wslc_core::LanguageMode::EnUs,
        theme: wslc_core::ThemeMode::Light,
        ..wslc_core::AppConfig::default()
    };
    let app = WslcGuiApp::new_for_test(Arc::new(MockDriver::new()), paths)
        .with_test_config(cfg)
        .with_test_snapshot(snapshot)
        .with_test_runtime(rt.handle().clone());
    let mut harness = Harness::with(Setup::new().size(1280, 900), app);

    let long_image = "my-very-long-namespace/my-very-long-repository-name:2026.12.25-alpine-slim";
    let expected_resolved = format!("docker.xuanyuan.me/{long_image}");

    // 1. Pull Image dialog: full resolved ref wraps cleanly and Bypass mirror sits below it.
    harness.click(Role::Link, "Images");
    harness.click(Role::Button, "Pull");
    let pull_input = harness
        .all(Role::TextInput)
        .into_iter()
        .min_by(|a, b| a.rect().y.total_cmp(&b.rect().y))
        .expect("expected image text input in Pull dialog")
        .center();
    harness.click_at(pull_input);
    harness.type_text(long_image);

    let resolved_el = harness
        .find(Role::Label, &expected_resolved)
        .expect("expected full resolved mirror ref in Pull dialog");
    let bypass_el = harness
        .find(Role::CheckBox, "Bypass mirror")
        .expect("expected Bypass mirror checkbox in Pull dialog");
    assert!(
        bypass_el.rect().y >= resolved_el.rect().bottom(),
        "Bypass mirror checkbox (y={}) must sit below the resolved ref block (bottom={}) so it never squeezes the URL",
        bypass_el.rect().y,
        resolved_el.rect().bottom(),
    );
    assert!(
        resolved_el.rect().h > 26.0,
        "long resolved ref must wrap across multiple lines instead of single-line truncation (h={})",
        resolved_el.rect().h
    );
    assert!(
        harness.find(Role::Button, "Copy").is_some(),
        "expected Copy button next to resolved mirror ref"
    );

    // Close Pull dialog and check Run Container dialog as well.
    harness.click(Role::Button, "Cancel");
    harness.click(Role::Link, "Containers");
    harness.click(Role::Button, "Run Container");
    let run_input = harness
        .all(Role::TextInput)
        .into_iter()
        .min_by(|a, b| a.rect().y.total_cmp(&b.rect().y))
        .expect("expected image text input in Run Container dialog")
        .center();
    harness.click_at(run_input);
    harness.type_text(long_image);

    let run_resolved = harness
        .find(Role::Label, &expected_resolved)
        .expect("expected full resolved mirror ref in Run Container dialog");
    let run_bypass = harness
        .find(Role::CheckBox, "Bypass mirror")
        .expect("expected Bypass mirror checkbox in Run Container dialog");
    assert!(
        run_bypass.rect().y >= run_resolved.rect().bottom(),
        "Bypass mirror checkbox in Run dialog (y={}) must sit below the resolved ref block (bottom={})",
        run_bypass.rect().y,
        run_resolved.rect().bottom(),
    );
    assert!(
        run_resolved.rect().h > 26.0,
        "long resolved ref in Run dialog must wrap across multiple lines instead of truncating (h={})",
        run_resolved.rect().h
    );
}

#[test]
fn image_import_dialog_shows_validation_error_instead_of_silent_noop() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let snapshot = AppSnapshot {
        engine_health: EngineHealth::Running,
        sessions: vec![SessionInfo {
            name: "default".to_owned(),
            state: "running".to_owned(),
            is_default: true,
            ..SessionInfo::default()
        }],
        ..AppSnapshot::default()
    };
    let mut harness = make_harness(
        Arc::new(MockDriver::new()),
        snapshot,
        RemoteStatus::Unavailable,
        &rt,
    );
    harness.click(Role::Link, "Images");
    harness.click(Role::Button, "Import");
    // Submit empty tarball path inside Import Image dialog.
    let submit_center = harness
        .all(Role::Button)
        .into_iter()
        .filter(|b| b.name() == Some("Import"))
        .max_by(|a, b| a.rect().y.total_cmp(&b.rect().y))
        .expect("expected Import submit button in dialog")
        .center();
    harness.click_at(submit_center);
    assert!(
        harness
            .find(Role::Label, "Archive file path is required.")
            .is_some(),
        "submitting Import dialog with empty tarball path must show inline validation error"
    );
}
