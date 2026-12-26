use std::path::PathBuf;
use std::sync::Arc;

use cpui_test::{Harness, Role, Setup};
use tempfile::tempdir;
use wslc_core::{
    AppConfig, AppPaths, AppSnapshot, CompatibilityReview, ComposeProjectRecord,
    ComposeProjectSpec, ConfigStore, ContainerSizeEntry, DiskUsageReport, EngineHealth,
    ImageUsageEntry, ImageUsageStatus, InstallKind, InstallerAsset, RegistryEntry, RegistryStore,
    ReleaseInfo, ReviewItem, ReviewSeverity, UpdateManager, UpdateState,
};
use wslc_driver::{
    ContainerState, MockDriver, RemoteStatus, ResourceKey, SessionInfo, SessionTarget,
};
use wslc_gui::i18n::build_translations;
use wslc_gui::shell::WslcGuiApp;
use wslc_gui::state::NavPage;
use wslc_gui::views::disk_usage::reclaim_refresh_sessions;
use wslc_gui::views::registries::{RegistriesViewState, clear_registry_username};

fn sample_release(with_installer: bool) -> ReleaseInfo {
    ReleaseInfo {
        version: "0.2.0".to_owned(),
        tag_name: "v0.2.0".to_owned(),
        release_url: "https://github.com/1gcat/wslc-gui/releases/tag/v0.2.0".to_owned(),
        published_at: Some("2026-12-24T00:00:00Z".to_owned()),
        notes: "Improved Compose review and diagnostics export.".to_owned(),
        installer_asset: with_installer.then(|| InstallerAsset {
            name: "wslc-gui-0.2.0-windows-x64-setup.exe".to_owned(),
            download_url: "https://github.com/1gcat/wslc-gui/releases/download/v0.2.0/wslc-gui-0.2.0-windows-x64-setup.exe".to_owned(),
            size: 12_345_678,
            sha256: "0".repeat(64),
        }),
    }
}

fn make_harness(
    driver: Arc<MockDriver>,
    paths: AppPaths,
    snapshot: AppSnapshot,
    rt: &tokio::runtime::Runtime,
) -> Harness<WslcGuiApp> {
    let app = WslcGuiApp::new_for_test(driver, paths)
        .with_test_snapshot(snapshot)
        .with_test_remote_status(RemoteStatus::Unavailable)
        .with_test_runtime(rt.handle().clone());
    Harness::with(Setup::new().size(1280, 900), app)
}

#[test]
fn compose_review_modal_disables_apply_when_blockers_present() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().to_path_buf());
    let driver = Arc::new(MockDriver::new());

    let project = ComposeProjectRecord {
        name: "demo-stack".to_owned(),
        source_path: PathBuf::from("C:\\proj\\docker-compose.yml"),
        session: SessionTarget::Default,
        spec: ComposeProjectSpec::default(),
        applied_fingerprints: Default::default(),
    };
    let review = CompatibilityReview {
        has_blockers: true,
        items: vec![
            ReviewItem {
                severity: ReviewSeverity::Supported,
                scope: "services.web".to_owned(),
                key: "image".to_owned(),
                message: "image reference configured".to_owned(),
            },
            ReviewItem {
                severity: ReviewSeverity::Blocked,
                scope: "services.web".to_owned(),
                key: "networks".to_owned(),
                message: "service `web` references undefined network `missing_net`".to_owned(),
            },
        ],
    };
    let snapshot = AppSnapshot {
        engine_health: EngineHealth::Running,
        sessions: vec![SessionInfo {
            name: "default".to_owned(),
            state: "running".to_owned(),
            is_default: true,
            ..SessionInfo::default()
        }],
        compose_projects: vec![project],
        ..AppSnapshot::default()
    };

    let app = WslcGuiApp::new_for_test(driver, paths)
        .with_test_snapshot(snapshot)
        .with_test_compose_review(SessionTarget::Default, "demo-stack", review)
        .with_test_runtime(rt.handle().clone());
    let mut harness = Harness::with(Setup::new().size(1280, 900), app);

    harness.click(Role::Link, "Compose");
    assert_eq!(harness.app.active_page(), &NavPage::Compose);
    harness.click(Role::Button, "Review & Up");

    assert!(
        harness
            .find(Role::Heading, "Compatibility Review")
            .is_some(),
        "expected Compatibility Review modal heading"
    );
    let apply_btn = harness
        .find(Role::Button, "Apply & Up")
        .expect("expected Apply & Up button in Compatibility Review modal");
    assert!(
        apply_btn.node.is_disabled(),
        "Apply & Up button must be disabled when review.has_blockers is true"
    );
    harness.click_at(apply_btn.center());
    let cmds = harness.app.drain_dispatched_commands();
    assert!(
        !cmds
            .iter()
            .any(|c| matches!(c, wslc_gui::state::AppCommand::ComposeUp { .. })),
        "clicking disabled Apply & Up must not dispatch ComposeUp, got {cmds:?}"
    );
}

#[test]
fn settings_toggles_startup_update_check_and_renders_installer_vs_portable_update_actions() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().to_path_buf());
    let store = ConfigStore::from_paths(&paths);
    store
        .save(&AppConfig {
            language: wslc_core::LanguageMode::EnUs,
            theme: wslc_core::ThemeMode::Light,
            check_update_on_startup: true,
            ..AppConfig::default()
        })
        .expect("save initial config");

    // Case 1: WindowsInstaller with installer_asset -> shows "Download & Install"
    // and persists check_update_on_startup = false when toggled off.
    let installer_updater = Arc::new(UpdateManager::with_initial_state(
        InstallKind::WindowsInstaller,
        UpdateState::Available(sample_release(true)),
    ));
    let app_installer = WslcGuiApp::new_for_test(Arc::new(MockDriver::new()), paths.clone())
        .with_test_config(store.load().config)
        .with_test_config_store(store.clone())
        .with_test_updater(installer_updater)
        .with_test_runtime(rt.handle().clone());
    let mut h_installer = Harness::with(Setup::new().size(1280, 900), app_installer);

    h_installer.click(Role::Link, "Settings");
    assert_eq!(h_installer.app.active_page(), &NavPage::Settings);
    assert!(
        h_installer
            .find(Role::Button, "Download & Install")
            .is_some(),
        "WindowsInstaller with installer asset must show Download & Install"
    );
    assert!(
        h_installer
            .find(Role::Button, "Open Release Page")
            .is_none(),
        "WindowsInstaller with installer asset should prefer Download & Install"
    );

    h_installer.scroll_at((700.0, 450.0), 0.0, 400.0);
    h_installer.click(Role::Switch, "Check for updates on startup");
    assert!(
        !h_installer.app.config().check_update_on_startup,
        "in-memory config must flip check_update_on_startup to false"
    );
    assert!(
        !store.load().config.check_update_on_startup,
        "ConfigStore must persist check_update_on_startup = false"
    );

    // Case 2: WindowsPortable -> shows "Open Release Page" and hides "Download & Install".
    let portable_updater = Arc::new(UpdateManager::with_initial_state(
        InstallKind::WindowsPortable,
        UpdateState::Available(sample_release(true)),
    ));
    let app_portable = WslcGuiApp::new_for_test(Arc::new(MockDriver::new()), paths)
        .with_test_updater(portable_updater)
        .with_test_runtime(rt.handle().clone());
    let mut h_portable = Harness::with(Setup::new().size(1280, 900), app_portable);

    h_portable.click(Role::Link, "Settings");
    assert!(
        h_portable.find(Role::Button, "Open Release Page").is_some(),
        "WindowsPortable must show Open Release Page"
    );
    assert!(
        h_portable
            .find(Role::Button, "Download & Install")
            .is_none(),
        "WindowsPortable must not show Download & Install"
    );
}

#[test]
fn wsl_engine_separates_terminate_session_from_shutdown_all_wsl() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().to_path_buf());
    let driver = Arc::new(MockDriver::new());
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

    let mut harness = make_harness(driver.clone(), paths, snapshot, &rt);
    harness.click(Role::Link, "WSL Engine");
    assert_eq!(harness.app.active_page(), &NavPage::Engine);

    // Clicking "Shut Down All WSL" must open an explicit warning dialog and MUST NOT
    // invoke driver.wsl_shutdown_all before confirmation.
    harness.click(Role::Button, "Shut Down All WSL");
    assert!(
        harness
            .find(Role::Heading, "Shut Down All WSL Distributions?")
            .is_some(),
        "expected explicit confirmation dialog heading for Shut Down All WSL"
    );
    assert!(
        driver
            .recorded_calls()
            .iter()
            .all(|call| call.op != "wsl_shutdown_all"),
        "wsl_shutdown_all must NOT fire before explicit danger confirmation"
    );

    // Cancelling leaves WSL untouched.
    harness.click(Role::Button, "Cancel");
    assert!(
        driver
            .recorded_calls()
            .iter()
            .all(|call| call.op != "wsl_shutdown_all"),
        "wsl_shutdown_all must NOT fire after cancelling confirmation"
    );

    // Confirming fires wsl_shutdown_all explicitly.
    harness.click(Role::Button, "Shut Down All WSL");
    harness.click(Role::Button, "Shut Down Everything");
    assert!(
        driver
            .recorded_calls()
            .iter()
            .any(|call| call.op == "wsl_shutdown_all"),
        "wsl_shutdown_all must fire after confirming the danger dialog"
    );
}

#[test]
fn translations_remain_complete_for_entire_app() {
    let problems = build_translations().check();
    assert!(
        problems.is_empty(),
        "Fluent translation check failed:\n{}",
        problems.join("\n")
    );
}

#[test]
fn registries_view_state_debug_redacts_login_password() {
    let state = RegistriesViewState {
        login_host: "ghcr.io".to_owned(),
        login_username: "octocat".to_owned(),
        login_password: "super-secret-password-987".to_owned(),
        ..RegistriesViewState::default()
    };
    let rendered = format!("{state:?}");
    assert!(
        !rendered.contains("super-secret-password-987"),
        "RegistriesViewState Debug output leaked plaintext password: {rendered}"
    );
    assert!(
        rendered.contains("login_password: [REDACTED]"),
        "RegistriesViewState Debug output must redact login_password without quotes: {rendered}"
    );
    assert!(
        !rendered.contains("\"[REDACTED]\""),
        "RegistriesViewState Debug output must not double-quote [REDACTED]: {rendered}"
    );
}

#[test]
fn clear_registry_username_clears_saved_user_and_preserves_default_flag() {
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().to_path_buf());
    let store = RegistryStore::from_paths(&paths);
    store
        .add(RegistryEntry {
            host: "ghcr.io".to_owned(),
            username: Some("octocat".to_owned()),
            is_default: true,
            signed_in: Some(true),
        })
        .expect("seed registry");

    let updated = clear_registry_username(&store, "ghcr.io").expect("clear username");
    let ghcr = updated
        .iter()
        .find(|entry| entry.host == "ghcr.io")
        .expect("ghcr entry must remain");
    assert_eq!(ghcr.username, None);
    assert!(
        !ghcr.is_signed_in(),
        "clearing username on logout must mark registry signed out"
    );
    assert!(
        ghcr.is_default,
        "clearing username on logout must preserve is_default"
    );
}

#[test]
fn reclaim_refresh_sessions_preserves_active_sessions_and_dialog_shows_target_session() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().to_path_buf());
    let driver = Arc::new(MockDriver::new());
    let snapshot = AppSnapshot {
        engine_health: EngineHealth::Running,
        sessions: vec![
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
        ],
        ..AppSnapshot::default()
    };

    let refreshed = reclaim_refresh_sessions(&snapshot, &SessionTarget::Default);
    assert_eq!(
        refreshed,
        vec![
            SessionTarget::Default,
            SessionTarget::Named("staging".to_owned())
        ]
    );

    let idle_snap = AppSnapshot {
        sessions: vec![SessionInfo {
            name: "staging".to_owned(),
            state: "stopped".to_owned(),
            is_default: false,
            ..SessionInfo::default()
        }],
        ..AppSnapshot::default()
    };
    assert_eq!(
        reclaim_refresh_sessions(&idle_snap, &SessionTarget::Named("staging".to_owned())),
        vec![SessionTarget::Named("staging".to_owned())]
    );

    let report = DiskUsageReport {
        image_sizes_exact: true,
        container_sizes_exact: true,
        volume_sizes_exact: true,
        total_volume_bytes: Some(0),
        ..DiskUsageReport::default()
    };
    let app = WslcGuiApp::new_for_test(driver, paths)
        .with_test_snapshot(snapshot)
        .with_test_disk_report(report)
        .with_test_runtime(rt.handle().clone());
    let mut harness = Harness::with(Setup::new().size(1280, 900), app);

    harness.click(Role::Link, "Disk Usage");
    harness.click(Role::Button, "Reclaim All");
    assert!(
        harness
            .find(
                Role::Label,
                "Permanently removes unused resources in session “default”."
            )
            .is_some(),
        "reclaim confirmation dialog must display the target session name"
    );
}

#[test]
fn disk_usage_renders_unknown_instead_of_zero_bytes_when_all_sizes_none() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().to_path_buf());
    let driver = Arc::new(MockDriver::new());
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
    let report = DiskUsageReport {
        images: vec![ImageUsageEntry {
            key: ResourceKey::new(SessionTarget::Default, "img-1"),
            id: "img-1".to_owned(),
            repo_tags: vec!["alpine:latest".to_owned()],
            size_bytes: None,
            is_dangling: false,
            usage: ImageUsageStatus::Unused,
        }],
        containers: vec![ContainerSizeEntry {
            key: ResourceKey::new(SessionTarget::Default, "ctr-1"),
            name: "worker".to_owned(),
            image: "alpine:latest".to_owned(),
            size_bytes: None,
            state: ContainerState::Running,
        }],
        total_image_bytes: 0,
        image_sizes_exact: false,
        total_container_writable_bytes: 0,
        container_sizes_exact: false,
        total_volume_bytes: None,
        volume_sizes_exact: false,
        has_unknown_usage: true,
        ..DiskUsageReport::default()
    };

    let app = WslcGuiApp::new_for_test(driver, paths)
        .with_test_snapshot(snapshot)
        .with_test_disk_report(report)
        .with_test_runtime(rt.handle().clone());
    let mut harness = Harness::with(Setup::new().size(1280, 900), app);

    harness.click(Role::Link, "Disk Usage");
    let unknown_count = harness
        .all(Role::Label)
        .into_iter()
        .filter(|el| el.name() == Some("Unknown"))
        .count();
    assert!(
        unknown_count >= 3,
        "expected Unknown value/badges for Images, Containers, and Volumes when all sizes are None, got {unknown_count}"
    );
    assert!(
        harness.find(Role::Label, "0 B").is_none(),
        "must NOT render 0 B when size metrics are completely unknown"
    );
    assert!(
        harness.find(Role::Label, "Partial").is_none(),
        "must NOT render Partial badge when no entry has a known size"
    );
}

#[test]
fn wsl_engine_settings_yaml_preserves_absent_host_loopback_as_none() {
    use wslc_core::{SessionSettings, WslcSettingsFile};
    use wslc_gui::views::engine::{EngineViewState, HostLoopbackChoice};

    // Absent hostLoopback in settings.yaml maps to Default and round-trips back to None.
    let mut state = EngineViewState::default();
    let absent_file = WslcSettingsFile {
        session: SessionSettings {
            cpu_count: Some("4".to_owned()),
            host_loopback: None,
            ..SessionSettings::default()
        },
        credential_store: None,
    };
    state.apply_settings_file(&absent_file);
    assert_eq!(state.host_loopback, HostLoopbackChoice::Default);
    let saved_absent = state.to_settings_file();
    assert_eq!(
        saved_absent.session.host_loopback, None,
        "untouched absent hostLoopback must remain None instead of injecting false"
    );

    // Explicit true/false values round-trip faithfully.
    let enabled_file = WslcSettingsFile {
        session: SessionSettings {
            host_loopback: Some(true),
            ..SessionSettings::default()
        },
        credential_store: None,
    };
    state.apply_settings_file(&enabled_file);
    assert_eq!(state.host_loopback, HostLoopbackChoice::Enabled);
    assert_eq!(state.to_settings_file().session.host_loopback, Some(true));

    let disabled_file = WslcSettingsFile {
        session: SessionSettings {
            host_loopback: Some(false),
            ..SessionSettings::default()
        },
        credential_store: None,
    };
    state.apply_settings_file(&disabled_file);
    assert_eq!(state.host_loopback, HostLoopbackChoice::Disabled);
    assert_eq!(state.to_settings_file().session.host_loopback, Some(false));

    // UI check: navigating to WSL Engine renders the 3-way selector (`Default`/`Enabled`/`Disabled`)
    // and saving without touching `hostLoopback` dispatches `host_loopback: None`.
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().to_path_buf());
    let driver = Arc::new(MockDriver::new());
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
    let mut harness = make_harness(driver, paths, snapshot, &rt);
    harness.click(Role::Link, "WSL Engine");
    harness.scroll_at((700.0, 500.0), 0.0, 600.0);

    assert!(harness.find(Role::RadioButton, "Default").is_some());
    assert!(harness.find(Role::RadioButton, "Enabled").is_some());
    assert!(harness.find(Role::RadioButton, "Disabled").is_some());

    let _ = harness.app.drain_dispatched_commands();
    // First Save button in the settings.yaml card (sorted by y above Mirror card's Save).
    let yaml_save_center = harness
        .all(Role::Button)
        .into_iter()
        .filter(|el| el.name() == Some("Save"))
        .min_by(|a, b| a.rect().y.total_cmp(&b.rect().y))
        .expect("expected Save button in settings.yaml card")
        .center();
    harness.click_at(yaml_save_center);
    let cmds = harness.app.drain_dispatched_commands();
    let saved_yaml = cmds
        .iter()
        .find_map(|c| match c {
            wslc_gui::state::AppCommand::SaveSettingsYaml(file) => Some(file),
            _ => None,
        })
        .expect("expected SaveSettingsYaml command");
    assert_eq!(
        saved_yaml.session.host_loopback, None,
        "saving settings.yaml with Default hostLoopback must emit None"
    );
}

#[test]
fn registries_view_shows_mutually_exclusive_sign_in_and_sign_out_buttons() {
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

    // Case 1: Default anonymous docker.io + custom registry with preset username (not signed in).
    let unsigned_app = WslcGuiApp::new_for_test(Arc::new(MockDriver::new()), paths.clone())
        .with_test_snapshot(snapshot.clone())
        .with_test_registries(vec![
            RegistryEntry {
                host: "docker.io".to_owned(),
                username: None,
                is_default: true,
                signed_in: Some(false),
            },
            RegistryEntry {
                host: "ghcr.io".to_owned(),
                username: Some("octocat".to_owned()),
                is_default: false,
                signed_in: Some(false),
            },
        ])
        .with_test_runtime(rt.handle().clone());
    let mut h_unsigned = Harness::with(Setup::new().size(1280, 900), unsigned_app);
    h_unsigned.click(Role::Link, "Registries");

    let sign_in_count = h_unsigned
        .all(Role::Button)
        .into_iter()
        .filter(|b| b.name() == Some("Sign In"))
        .count();
    let sign_out_count = h_unsigned
        .all(Role::Button)
        .into_iter()
        .filter(|b| b.name() == Some("Sign Out"))
        .count();
    let remove_count = h_unsigned
        .all(Role::Button)
        .into_iter()
        .filter(|b| b.name() == Some("Remove"))
        .count();
    assert_eq!(
        sign_in_count, 2,
        "both unsigned registries should show Sign In"
    );
    assert_eq!(
        sign_out_count, 0,
        "unsigned registries must NOT show Sign Out"
    );
    assert_eq!(
        remove_count, 1,
        "only custom ghcr.io (not built-in docker.io) should show Remove"
    );
    assert!(
        h_unsigned
            .find(Role::Label, "Not signed in · Default user: octocat")
            .is_some(),
        "custom registry with preset username must show preset hint, not signed-in status"
    );

    // Case 2: Authenticated docker.io shows ONLY Sign Out (not Sign In) + Signed in badge.
    let signed_app = WslcGuiApp::new_for_test(Arc::new(MockDriver::new()), paths)
        .with_test_snapshot(snapshot)
        .with_test_registries(vec![RegistryEntry {
            host: "docker.io".to_owned(),
            username: Some("alice".to_owned()),
            is_default: true,
            signed_in: Some(true),
        }])
        .with_test_runtime(rt.handle().clone());
    let mut h_signed = Harness::with(Setup::new().size(1280, 900), signed_app);
    h_signed.click(Role::Link, "Registries");

    assert!(
        h_signed.find(Role::Button, "Sign Out").is_some(),
        "authenticated registry must show Sign Out"
    );
    assert!(
        h_signed.find(Role::Button, "Sign In").is_none(),
        "authenticated registry must NOT also show Sign In"
    );
    assert!(
        h_signed.find(Role::Label, "Signed in").is_some(),
        "authenticated registry must display Signed in badge"
    );
}

#[test]
fn save_buttons_emit_localized_feedback_toasts_in_engine_and_settings() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().to_path_buf());
    let store = ConfigStore::from_paths(&paths);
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

    let app = WslcGuiApp::new_for_test(Arc::new(MockDriver::new()), paths)
        .with_test_config_store(store)
        .with_test_snapshot(snapshot)
        .with_test_runtime(rt.handle().clone());
    let mut harness = Harness::with(Setup::new().size(1280, 900), app);

    // 1. WSL Engine -> Mirror Save button emits feedback toast.
    harness.click(Role::Link, "WSL Engine");
    harness.scroll_at((700.0, 500.0), 0.0, 900.0);
    let mirror_save_center = harness
        .all(Role::Button)
        .into_iter()
        .filter(|el| el.name() == Some("Save"))
        .max_by(|a, b| a.rect().y.total_cmp(&b.rect().y))
        .expect("expected Mirror Save button on WSL Engine page")
        .center();
    harness.click_at(mirror_save_center);
    harness.frame();
    harness.frame();
    harness.frame();
    assert!(
        harness
            .find(Role::Status, "Registry mirror cleared")
            .is_some(),
        "clicking Save on empty Registry Mirror must show localized feedback toast"
    );

    // 2. Settings -> wslc.exe path Save button emits feedback toast with restart hint.
    harness.click(Role::Link, "Settings");
    let path_save_center = harness
        .all(Role::Button)
        .into_iter()
        .filter(|el| el.name() == Some("Save"))
        .min_by(|a, b| a.rect().y.total_cmp(&b.rect().y))
        .expect("expected Save button for wslc.exe path in Settings")
        .center();
    harness.click_at(path_save_center);
    harness.frame();
    harness.frame();
    harness.frame();
    assert!(
        harness
            .find(Role::Status, "Saved wslc.exe path (restart app to apply)")
            .is_some(),
        "clicking Save on wslc.exe path must show localized feedback toast"
    );

    // 3. Settings -> Custom Distro Save button emits feedback toast.
    harness.click(Role::RadioButton, "Custom Distro");
    let distro_save_center = harness
        .all(Role::Button)
        .into_iter()
        .filter(|el| el.name() == Some("Save"))
        .max_by(|a, b| a.rect().y.total_cmp(&b.rect().y))
        .expect("expected Save button for custom WSL distro")
        .center();
    harness.click_at(distro_save_center);
    harness.frame();
    harness.frame();
    harness.frame();
    assert!(
        harness
            .find(Role::Status, "Saved WSL distro setting")
            .is_some(),
        "clicking Save on custom WSL distro must show localized feedback toast"
    );
}

#[test]
fn wsl_engine_sessions_card_mutually_exclusive_actions_and_localized_metadata() {
    use wslc_driver::ContainerSummary;
    use wslc_gui::state::AppCommand;

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().to_path_buf());

    // 1. Running default session: Start button must NOT coexist with Terminate Session,
    //    localized status ("Running") and session metadata must appear (no raw "running").
    let mut containers = std::collections::BTreeMap::new();
    containers.insert(
        ResourceKey::new(SessionTarget::Default, "c1"),
        ContainerSummary {
            id: "c1".to_owned(),
            name: "web".to_owned(),
            state: ContainerState::Running,
            ..ContainerSummary::default()
        },
    );
    containers.insert(
        ResourceKey::new(SessionTarget::Default, "c2"),
        ContainerSummary {
            id: "c2".to_owned(),
            name: "worker".to_owned(),
            state: ContainerState::Exited,
            ..ContainerSummary::default()
        },
    );
    let running_snapshot = AppSnapshot {
        engine_health: EngineHealth::Running,
        sessions: vec![SessionInfo {
            id: Some("2".to_owned()),
            name: "wslc-cli-alice".to_owned(),
            state: "running".to_owned(),
            is_default: true,
            ..SessionInfo::default()
        }],
        containers,
        ..AppSnapshot::default()
    };
    let mut h_running = make_harness(
        Arc::new(MockDriver::new()),
        paths.clone(),
        running_snapshot,
        &rt,
    );
    h_running.click(Role::Link, "WSL Engine");

    assert!(
        h_running.find(Role::Button, "Start Session").is_none()
            && h_running
                .find(Role::Button, "Start Default Session")
                .is_none(),
        "must NOT render Start Session alongside Terminate Session when default session is already running"
    );
    assert!(
        h_running.find(Role::Button, "Shell").is_some(),
        "expected Shell button for active default session"
    );
    assert!(
        h_running.find(Role::Button, "Terminate Session").is_some(),
        "expected Terminate Session button for active default session"
    );
    assert!(
        h_running.find(Role::Label, "Running").is_some(),
        "expected localized Running status badge"
    );
    assert!(
        h_running.find(Role::Label, "running").is_none(),
        "must NOT render raw unlocalized lowercase 'running' status string"
    );
    assert!(
        h_running
            .all(Role::Label)
            .into_iter()
            .any(|el| el.name().is_some_and(|text| {
                text.contains("#2")
                    && text.contains("wslc-cli-alice")
                    && text.contains("1/2 containers running")
            })),
        "expected rich session metadata row with ID, runtime name, and container counts"
    );

    // 2. Idle (0 sessions): single Start Default Session CTA inside empty state, no Terminate button.
    let idle_snapshot = AppSnapshot {
        engine_health: EngineHealth::Idle,
        sessions: Vec::new(),
        ..AppSnapshot::default()
    };
    let mut h_idle = make_harness(
        Arc::new(MockDriver::new()),
        paths.clone(),
        idle_snapshot,
        &rt,
    );
    h_idle.click(Role::Link, "WSL Engine");
    let _ = h_idle.app.drain_dispatched_commands();

    assert!(
        h_idle.find(Role::Button, "Terminate Session").is_none(),
        "idle sessions card must NOT show Terminate Session"
    );
    let start_btns: Vec<_> = h_idle
        .all(Role::Button)
        .into_iter()
        .filter(|b| b.name() == Some("Start Default Session"))
        .collect();
    assert_eq!(
        start_btns.len(),
        1,
        "idle sessions card must render exactly one Start Default Session CTA"
    );
    h_idle.click(Role::Button, "Start Default Session");
    let idle_cmds = h_idle.app.drain_dispatched_commands();
    assert!(
        idle_cmds
            .iter()
            .any(|c| matches!(c, AppCommand::StartSession(SessionTarget::Default))),
        "clicking Start Default Session must dispatch StartSession(Default), got: {idle_cmds:?}"
    );

    // 3. Mixed state (named session running, default session absent): header offers Start Default Session,
    //    while named session row shows Terminate Session.
    let mixed_snapshot = AppSnapshot {
        engine_health: EngineHealth::Running,
        sessions: vec![SessionInfo {
            id: Some("5".to_owned()),
            name: "dev".to_owned(),
            state: "running".to_owned(),
            is_default: false,
            ..SessionInfo::default()
        }],
        ..AppSnapshot::default()
    };
    let mut h_mixed = make_harness(Arc::new(MockDriver::new()), paths, mixed_snapshot, &rt);
    h_mixed.click(Role::Link, "WSL Engine");
    let _ = h_mixed.app.drain_dispatched_commands();

    assert_eq!(
        h_mixed
            .all(Role::Button)
            .into_iter()
            .filter(|b| b.name() == Some("Start Default Session"))
            .count(),
        1,
        "mixed state with only named session active must offer Start Default Session"
    );
    assert!(
        h_mixed.find(Role::Button, "Terminate Session").is_some(),
        "named active session must still offer Terminate Session"
    );

    // 4. Stopped default session listed explicitly: row offers Start Session & Stopped badge,
    //    header does NOT duplicate Start Default Session, and Terminate/Shell are hidden.
    let stopped_snapshot = AppSnapshot {
        engine_health: EngineHealth::Idle,
        sessions: vec![SessionInfo {
            name: "default".to_owned(),
            state: "stopped".to_owned(),
            is_default: true,
            ..SessionInfo::default()
        }],
        ..AppSnapshot::default()
    };
    let mut h_stopped = make_harness(
        Arc::new(MockDriver::new()),
        AppPaths::for_root(tmp.path().to_path_buf()),
        stopped_snapshot,
        &rt,
    );
    h_stopped.click(Role::Link, "WSL Engine");
    assert!(
        h_stopped
            .find(Role::Button, "Start Default Session")
            .is_none(),
        "header must NOT duplicate Start Default Session when a stopped default row is already shown"
    );
    assert!(
        h_stopped.find(Role::Button, "Start Session").is_some(),
        "stopped session row must offer Start Session"
    );
    assert!(
        h_stopped.find(Role::Button, "Terminate Session").is_none()
            && h_stopped.find(Role::Button, "Shell").is_none(),
        "stopped session row must NOT show Terminate Session or Shell"
    );
    assert!(
        h_stopped.find(Role::Label, "Stopped").is_some(),
        "stopped session row must render localized Stopped badge"
    );
}
