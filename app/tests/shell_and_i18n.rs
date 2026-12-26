use std::collections::BTreeMap;
use std::sync::Arc;

use cpui_test::{Harness, Role, Setup};
use tempfile::tempdir;
use wslc_core::{AppPaths, AppSnapshot, EngineHealth, LanguageMode, ThemeMode};
use wslc_driver::{
    ContainerPort, ContainerState, ContainerSummary, MockDriver, PortProtocol, ResourceKey,
    SessionInfo, SessionTarget,
};
use wslc_gui::i18n::{
    LANG_EN_US, LANG_ZH_CN, build_translations, resolve_language_tag_from_locales,
};
use wslc_gui::mini_panel::MiniPanelTestApp;
use wslc_gui::mini_panel::mini_panel_window;
use wslc_gui::shell::{WslcGuiApp, should_hide_to_tray, should_start_in_background};
use wslc_gui::state::{AppCommand, NavPage};

fn sample_snapshot() -> AppSnapshot {
    let web_key = ResourceKey::new(SessionTarget::Default, "cid-web-001");
    let mig_key = ResourceKey::new(SessionTarget::Default, "cid-mig-002");

    let mut containers = BTreeMap::new();
    containers.insert(
        web_key,
        ContainerSummary {
            id: "cid-web-001".to_owned(),
            name: "blog_web".to_owned(),
            image: "nginx:alpine".to_owned(),
            state: ContainerState::Running,
            status: "Up 2 minutes".to_owned(),
            ports: vec![ContainerPort {
                host_ip: Some("0.0.0.0".to_owned()),
                host_port: Some(8080),
                container_port: Some(80),
                protocol: PortProtocol::Tcp,
            }],
            ..ContainerSummary::default()
        },
    );
    containers.insert(
        mig_key,
        ContainerSummary {
            id: "cid-mig-002".to_owned(),
            name: "migrate".to_owned(),
            image: "alpine:3.20".to_owned(),
            state: ContainerState::Exited,
            status: "Exited (0)".to_owned(),
            ..ContainerSummary::default()
        },
    );

    AppSnapshot {
        engine_health: EngineHealth::Running,
        sessions: vec![SessionInfo {
            name: "default".to_owned(),
            state: "running".to_owned(),
            is_default: true,
            ..SessionInfo::default()
        }],
        containers,
        ..AppSnapshot::default()
    }
}

#[test]
fn all_fluent_translations_pass_completeness_and_syntax_check() {
    let problems = build_translations().check();
    assert!(
        problems.is_empty(),
        "Fluent translation check failed:\n{}",
        problems.join("\n")
    );

    assert_eq!(
        resolve_language_tag_from_locales(LanguageMode::System, &["zh-Hans-CN".to_owned()]),
        LANG_ZH_CN
    );
    assert_eq!(
        resolve_language_tag_from_locales(LanguageMode::System, &["fr-FR".to_owned()]),
        LANG_EN_US
    );
    assert_eq!(
        resolve_language_tag_from_locales(LanguageMode::ZhCn, &["en-US".to_owned()]),
        LANG_ZH_CN
    );
    assert_eq!(
        resolve_language_tag_from_locales(LanguageMode::EnUs, &["zh-CN".to_owned()]),
        LANG_EN_US
    );
}

#[test]
fn shell_switches_navigation_theme_and_language_live_via_cpui_test() {
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().to_path_buf());
    let driver = Arc::new(MockDriver::new());
    let app = WslcGuiApp::new_for_test(driver, paths).with_test_snapshot(sample_snapshot());

    let mut harness = Harness::with(Setup::new().size(1280, 800), app);

    // Default page is Dashboard.
    assert_eq!(harness.app.active_page(), &NavPage::Dashboard);
    assert!(harness.find(Role::Heading, "Dashboard").is_some());

    // Navigate to Containers via sidebar.
    harness.click(Role::Link, "Containers");
    assert_eq!(harness.app.active_page(), &NavPage::Containers);
    assert!(harness.find(Role::Heading, "Containers").is_some());

    // Navigate to Settings via sidebar.
    harness.click(Role::Link, "Settings");
    assert_eq!(harness.app.active_page(), &NavPage::Settings);
    assert!(harness.find(Role::Heading, "Settings").is_some());

    // Switch theme live to Dark and confirm background reflects dark theme.
    harness.click(Role::RadioButton, "Dark");
    assert_eq!(harness.app.config().theme, ThemeMode::Dark);
    let corner = harness.snapshot().pixels[0];
    assert!(
        ((corner >> 16) & 0xff) < 0x40,
        "expected dark theme background after selecting Dark, got pixel 0x{corner:08x}"
    );

    // Switch language live from en-US to zh-CN and verify localized Chinese heading immediately.
    harness.click(Role::RadioButton, "简体中文");
    assert_eq!(harness.app.config().language, LanguageMode::ZhCn);
    assert!(
        harness.find(Role::Heading, "设置").is_some(),
        "expected localized Chinese Settings heading immediately"
    );
}

#[test]
fn mini_panel_renders_session_power_toggle_and_container_actions() {
    let snapshot = Arc::new(sample_snapshot());
    let app = MiniPanelTestApp::new(snapshot, SessionTarget::Default);
    let mut harness = Harness::with(Setup::new().size(340, 420), app);

    assert!(harness.find(Role::Label, "blog_web").is_some());
    assert!(harness.find(Role::Label, ":8080").is_some());
    assert!(harness.find(Role::Label, "migrate").is_some());
    assert!(harness.find(Role::Label, "1/2 running").is_some());
    assert!(harness.find(Role::Button, "Open Full UI").is_some());

    // With running containers present, clicking Terminate Session MUST require inline confirmation.
    harness.click(Role::Button, "Terminate Session");
    assert!(
        harness.app.commands.is_empty(),
        "Mini Panel must not terminate a session with running containers before confirmation"
    );
    assert!(
        harness.find(Role::Button, "Confirm").is_some()
            && harness.find(Role::Button, "Cancel").is_some(),
        "expected inline Confirm/Cancel buttons after clicking Terminate Session"
    );

    // Cancelling leaves the session untouched.
    harness.click(Role::Button, "Cancel");
    assert!(harness.app.commands.is_empty());
    assert!(harness.find(Role::Button, "Confirm").is_none());

    // Confirming MUST dispatch TerminateSession (never ShutdownAllWsl).
    harness.click(Role::Button, "Terminate Session");
    harness.click(Role::Button, "Confirm");
    assert_eq!(
        harness.app.commands,
        vec![AppCommand::TerminateSession(SessionTarget::Default)]
    );
    assert!(
        !harness
            .app
            .commands
            .iter()
            .any(|cmd| matches!(cmd, AppCommand::ShutdownAllWsl)),
        "Mini Panel power toggle must never dispatch ShutdownAllWsl"
    );

    harness.app.commands.clear();
    harness.click(Role::Button, "Open Full UI");
    assert!(harness.app.opened_full_ui);

    // When 0 containers are running in an active session, Terminate Session fires immediately.
    let mut stopped_snap = sample_snapshot();
    for c in stopped_snap.containers.values_mut() {
        c.state = ContainerState::Exited;
    }
    let stopped_app = MiniPanelTestApp::new(Arc::new(stopped_snap), SessionTarget::Default);
    let mut stopped_harness = Harness::with(Setup::new().size(340, 420), stopped_app);
    stopped_harness.click(Role::Button, "Terminate Session");
    assert_eq!(
        stopped_harness.app.commands,
        vec![AppCommand::TerminateSession(SessionTarget::Default)]
    );
}

#[test]
fn close_to_tray_and_start_minimized_require_live_tray_icon() {
    use cpui::{App, Window};

    assert!(should_start_in_background(true, true));
    assert!(!should_start_in_background(true, false));
    assert!(!should_start_in_background(false, true));
    assert!(!should_start_in_background(false, false));

    assert!(should_hide_to_tray(true, true));
    assert!(!should_hide_to_tray(true, false));
    assert!(!should_hide_to_tray(false, true));
    assert!(!should_hide_to_tray(false, false));

    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::for_root(tmp.path().to_path_buf());
    let driver = Arc::new(MockDriver::new());
    let cfg = wslc_core::AppConfig {
        close_to_tray: true,
        ..wslc_core::AppConfig::default()
    };

    let mut app = WslcGuiApp::new_for_test(driver, paths).with_test_config(cfg);
    assert!(!app.should_hide_to_tray_on_close());
    assert!(!app.is_quitting());

    // Closing the mini panel must never quit the app even without a tray icon.
    assert!(app.close_requested(mini_panel_window()));
    assert!(!app.is_quitting());

    // Closing Window::MAIN without a tray icon must quit instead of leaving a headless process.
    assert!(app.close_requested(Window::MAIN));
    assert!(app.is_quitting());
}
