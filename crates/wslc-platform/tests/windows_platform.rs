use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use wslc_core::{EngineHealth, NotificationSettings, NotifyCategory, PlatformHost, ThemeMode};
use wslc_driver::ProcessJobHook;
use wslc_platform::{
    ChildProcessJob, PreferredAppMode, SingleInstanceGuard, SingleInstanceOutcome, TrayLabels,
    WindowsPlatformHost, WindowsToast, apply_tray_menu_theme, host_total_memory_bytes,
    is_immersive_color_set_name, preferred_app_mode_for_theme, resolve_menu_dark_mode,
    should_show_notification, tray_icon_rgba_for_health, validate_http_url,
    validate_installer_path,
};

#[test]
fn job_object_creates_successfully_and_host_memory_is_nonzero() {
    let job = ChildProcessJob::new().expect("Job Object creation should succeed on Windows");
    let _hook: Arc<dyn ProcessJobHook> = job;

    let total_bytes =
        host_total_memory_bytes().expect("GlobalMemoryStatusEx should return total RAM");
    let min_bytes = 512 * 1024 * 1024_u64;
    assert!(
        total_bytes > min_bytes,
        "expected host memory > {min_bytes} bytes, got {total_bytes}"
    );
}

#[test]
fn single_instance_second_acquire_signals_primary_and_returns_secondary() {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos();
    let app_id = format!("wslc-gui-test-{}-{nonce}", std::process::id());
    let (tx, rx) = mpsc::channel();

    let primary = SingleInstanceGuard::acquire(
        &app_id,
        Arc::new(move || {
            let _ = tx.send(());
        }),
    )
    .expect("first acquire should succeed");

    let _guard = match primary {
        SingleInstanceOutcome::Primary(guard) => guard,
        SingleInstanceOutcome::SecondarySignaled => {
            panic!("first acquire unexpectedly returned SecondarySignaled")
        }
    };

    let app_id_secondary = app_id.clone();
    let secondary = thread::spawn(move || {
        SingleInstanceGuard::acquire(&app_id_secondary, Arc::new(|| {}))
            .expect("second acquire should succeed")
    })
    .join()
    .expect("secondary thread should not panic");

    assert!(
        matches!(secondary, SingleInstanceOutcome::SecondarySignaled),
        "second acquire must return SecondarySignaled"
    );

    rx.recv_timeout(Duration::from_millis(500))
        .expect("primary callback must fire within 500 ms");
}

#[test]
fn single_instance_rejects_empty_app_id() {
    let err = SingleInstanceGuard::acquire("   ", Arc::new(|| {}))
        .err()
        .expect("empty app_id should fail");
    assert!(
        err.to_string().to_lowercase().contains("app_id")
            || err.to_string().to_lowercase().contains("empty"),
        "unexpected error message: {err}"
    );
}

#[test]
fn tray_labels_format_update_available_in_english_and_chinese() {
    let en = TrayLabels::en_us();
    assert_eq!(
        en.format_update_item(Some("0.2.0")),
        "Update available (v0.2.0)"
    );
    assert_eq!(
        en.format_update_item(Some("v0.2.0")),
        "Update available (v0.2.0)"
    );
    assert_eq!(en.format_update_item(None), en.check_for_updates);
    assert_eq!(en.format_update_item(Some("  ")), en.check_for_updates);

    let zh = TrayLabels::zh_cn();
    assert_eq!(zh.format_update_item(Some("0.2.0")), "发现新版本 v0.2.0");
    assert_eq!(zh.format_update_item(Some("v0.2.0")), "发现新版本 v0.2.0");
    assert_eq!(zh.format_update_item(None), zh.check_for_updates);
    assert_eq!(zh.format_update_item(Some("")), zh.check_for_updates);
}

#[test]
fn tray_icons_are_embedded_32x32_rgba_for_all_health_states() {
    for health in [
        EngineHealth::Running,
        EngineHealth::Degraded,
        EngineHealth::Unreachable,
        EngineHealth::Idle,
    ] {
        let bytes = tray_icon_rgba_for_health(health);
        assert_eq!(
            bytes.len(),
            32 * 32 * 4,
            "icon for {health:?} must be 32x32 RGBA"
        );
        assert!(
            bytes.iter().any(|&b| b != 0),
            "icon for {health:?} must not be all zeros"
        );
    }
}

#[test]
fn installer_validation_rejects_non_exe_and_missing_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let txt_path = dir.path().join("setup.txt");
    std::fs::write(&txt_path, b"not an exe").expect("write txt");
    assert!(validate_installer_path(&txt_path).is_err());

    let missing_exe = dir.path().join("missing-setup.exe");
    assert!(validate_installer_path(&missing_exe).is_err());

    let valid_exe = dir.path().join("wslc-gui-0.2.0-windows-x64-setup.exe");
    std::fs::write(&valid_exe, b"stub").expect("write exe");
    assert!(validate_installer_path(&valid_exe).is_ok());
}

#[test]
fn platform_host_does_not_invoke_exit_when_installer_invalid() {
    let exited = Arc::new(AtomicBool::new(false));
    let exited_cb = Arc::clone(&exited);
    let toast = Arc::new(WindowsToast::new(
        "wslc-gui.test",
        NotificationSettings::default(),
    ));
    let host = WindowsPlatformHost::new(
        None,
        toast,
        Arc::new(move || {
            exited_cb.store(true, Ordering::SeqCst);
        }),
    );

    let err = host
        .launch_installer_and_exit(std::path::Path::new("C:\\nonexistent\\bad.msi"))
        .expect_err("invalid installer must fail");
    assert!(!exited.load(Ordering::SeqCst));
    assert!(err.to_string().contains("exe") || err.to_string().contains("platform"));
}

#[test]
fn url_validation_allows_http_https_and_rejects_other_schemes() {
    assert!(validate_http_url("http://localhost:8080/health").is_ok());
    assert!(validate_http_url("https://github.com/1gcat/wslc-gui").is_ok());
    assert!(validate_http_url("file:///C:/Windows/System32/cmd.exe").is_err());
    assert!(validate_http_url("javascript:alert(1)").is_err());
    assert!(validate_http_url("https://").is_err());
    assert!(validate_http_url("https://example.com\nnewline").is_err());
}

#[test]
fn toast_gating_respects_master_category_and_mute_switches() {
    let all_on = NotificationSettings::default();
    assert!(should_show_notification(
        &all_on,
        false,
        NotifyCategory::Container
    ));
    assert!(!should_show_notification(
        &all_on,
        true,
        NotifyCategory::Container
    ));

    let master_off = NotificationSettings {
        enabled: false,
        ..Default::default()
    };
    assert!(!should_show_notification(
        &master_off,
        false,
        NotifyCategory::Update
    ));

    let cat_off = NotificationSettings {
        container_events: false,
        update_available: false,
        operation_errors: false,
        ..Default::default()
    };
    assert!(!should_show_notification(
        &cat_off,
        false,
        NotifyCategory::Container
    ));
    assert!(!should_show_notification(
        &cat_off,
        false,
        NotifyCategory::Update
    ));
    assert!(!should_show_notification(
        &cat_off,
        false,
        NotifyCategory::Engine
    ));
    assert!(should_show_notification(
        &cat_off,
        false,
        NotifyCategory::Image
    ));
}

#[test]
fn tray_menu_theme_maps_modes_and_updates_win32_preferred_app_mode() {
    assert_eq!(
        preferred_app_mode_for_theme(ThemeMode::System),
        PreferredAppMode::AllowDark
    );
    assert_eq!(
        preferred_app_mode_for_theme(ThemeMode::Light),
        PreferredAppMode::ForceLight
    );
    assert_eq!(
        preferred_app_mode_for_theme(ThemeMode::Dark),
        PreferredAppMode::ForceDark
    );

    // High Contrast always defers to Windows system styling (never forces dark).
    assert!(!resolve_menu_dark_mode(ThemeMode::Dark, true, true));
    assert!(!resolve_menu_dark_mode(ThemeMode::System, true, true));
    assert!(!resolve_menu_dark_mode(ThemeMode::Light, true, true));

    // Standard mode resolves System from OS dark setting and enforces explicit Light/Dark.
    assert!(resolve_menu_dark_mode(ThemeMode::System, true, false));
    assert!(!resolve_menu_dark_mode(ThemeMode::System, false, false));
    assert!(resolve_menu_dark_mode(ThemeMode::Dark, false, false));
    assert!(!resolve_menu_dark_mode(ThemeMode::Light, true, false));

    assert!(is_immersive_color_set_name("ImmersiveColorSet"));
    assert!(is_immersive_color_set_name("immersivecolorset"));
    assert!(!is_immersive_color_set_name("Environment"));

    #[cfg(windows)]
    {
        // On Windows 10 1903+ / Windows 11, uxtheme.dll SetPreferredAppMode returns the
        // previous mode, proving each transition took effect in the OS theme subsystem.
        assert!(
            apply_tray_menu_theme(None, ThemeMode::Dark).is_some(),
            "expected uxtheme dark mode API to succeed on Windows 10/11"
        );
        assert_eq!(
            apply_tray_menu_theme(None, ThemeMode::Light),
            Some(PreferredAppMode::ForceDark)
        );
        assert_eq!(
            apply_tray_menu_theme(None, ThemeMode::System),
            Some(PreferredAppMode::ForceLight)
        );
        assert_eq!(
            apply_tray_menu_theme(None, ThemeMode::Dark),
            Some(PreferredAppMode::AllowDark)
        );
        // Restore System mode.
        let _ = apply_tray_menu_theme(None, ThemeMode::System);
    }
}
