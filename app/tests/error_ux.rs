use std::sync::Arc;

use cpui_test::{Harness, Role, Setup};
use tempfile::tempdir;
use wslc_core::{AppPaths, AppSnapshot, EngineHealth, LanguageMode};
use wslc_driver::{MockDriver, SessionInfo};
use wslc_gui::error_ux::{
    ErrorCategory, ErrorQuickAction, OperationKind, diagnose_operation_error,
    is_not_logged_in_error,
};
use wslc_gui::i18n::init_translations;
use wslc_gui::shell::WslcGuiApp;
use wslc_gui::state::{AppEvent, NavPage};

const CLOUDFLARE_PULL_ERROR: &str = concat!(
    "command `wslc.exe image pull docker.xuanyuan.me/library/redis:latest` exited with code Some(1): ",
    "<!DOCTYPE html>\n<html><head><title>522 Error</title></head><body>\n",
    "<span id=\"cf-footer-item-ip\" class=\"cf-footer-item\">Your IP: 189.24.1.1</span>\n",
    "<script>(function(){window._cf_translation = {};})();</script>\n",
    "</body></html>\n",
    "错误代码： WSLC_E_IMAGE_NOT_FOUND\n",
    "如果此错误是意外错误，请考虑搜索现有问题或在 https://github.com/microsoft/WSL/issues 提交新问题。"
);

#[test]
fn classifier_prioritizes_cloudflare_html_over_image_not_found_and_extracts_metadata() {
    init_translations(LanguageMode::EnUs);

    let diag = diagnose_operation_error(
        1,
        OperationKind::PullImage,
        Some("docker.xuanyuan.me/library/redis:latest".to_owned()),
        CLOUDFLARE_PULL_ERROR,
        true,
    );

    assert_eq!(diag.category, ErrorCategory::MirrorOrHtmlResponse);
    assert_eq!(diag.error_code.as_deref(), Some("WSLC_E_IMAGE_NOT_FOUND"));
    assert_eq!(diag.exit_code, Some(1));
    assert_eq!(
        diag.command.as_deref(),
        Some("wslc.exe image pull docker.xuanyuan.me/library/redis:latest")
    );
    assert!(
        diag.html_response_bytes.is_some_and(|n| n > 100),
        "expected detected HTML response size"
    );
    assert_eq!(
        diag.quick_action,
        Some(ErrorQuickAction::OpenEngineMirrorSettings)
    );
    assert!(
        !diag.summary.contains("<html")
            && !diag.summary.contains("<script")
            && !diag.summary.contains("cf-footer"),
        "friendly summary must never leak raw HTML: {}",
        diag.summary
    );
    assert!(
        diag.summary.chars().count() <= 160,
        "summary must remain compact for toast layout: {}",
        diag.summary
    );
    assert!(
        diag.raw_details.contains("cf-footer-item-ip"),
        "full raw details must be preserved for the inspector sheet"
    );

    // Also verify zh-CN localized headline and diagnosis remain clean and friendly.
    init_translations(LanguageMode::ZhCn);
    let zh = diagnose_operation_error(
        10,
        OperationKind::PullImage,
        Some("docker.xuanyuan.me/library/redis:latest".to_owned()),
        CLOUDFLARE_PULL_ERROR,
        true,
    );
    assert_eq!(zh.title, "拉取镜像失败");
    assert!(zh.summary.contains("镜像加速源") && !zh.summary.contains("<html"));
    init_translations(LanguageMode::EnUs);
}

#[test]
fn classifier_handles_plain_image_not_found_auth_timeout_conflict_and_logout_errors() {
    init_translations(LanguageMode::EnUs);

    let missing = diagnose_operation_error(
        2,
        OperationKind::PullImage,
        Some("nonexistent/repo:v99".to_owned()),
        "command `wslc.exe image pull nonexistent/repo:v99` exited with code Some(1): manifest unknown\n错误代码： WSLC_E_IMAGE_NOT_FOUND",
        false,
    );
    assert_eq!(missing.category, ErrorCategory::ImageNotFound);
    assert_eq!(
        missing.error_code.as_deref(),
        Some("WSLC_E_IMAGE_NOT_FOUND")
    );
    assert!(missing.html_response_bytes.is_none());

    let auth = diagnose_operation_error(
        3,
        OperationKind::PullImage,
        Some("ghcr.io/private/app:1".to_owned()),
        "command `wslc.exe image pull ghcr.io/private/app:1` exited with code Some(1): 401 Unauthorized: authentication required",
        false,
    );
    assert_eq!(auth.category, ErrorCategory::AuthenticationRequired);
    assert_eq!(auth.quick_action, Some(ErrorQuickAction::OpenRegistries));

    let logout_raw = "command `wslc.exe logout` exited with code Some(1): 未登录到 https://index.docker.io/v1/\n错误代码： ERROR_NOT_FOUND\n如果此错误是意外错误，请考虑搜索现有问题或在 https://github.com/microsoft/WSL/issues 提交新问题。";
    assert!(is_not_logged_in_error(logout_raw));
    let logout_diag = diagnose_operation_error(
        4,
        OperationKind::RegistryLogout,
        Some("docker.io".to_owned()),
        logout_raw,
        false,
    );
    assert_eq!(logout_diag.category, ErrorCategory::NotSignedIn);
    assert_eq!(logout_diag.error_code.as_deref(), Some("ERROR_NOT_FOUND"));

    let timeout = diagnose_operation_error(
        5,
        OperationKind::PullImage,
        Some("redis:latest".to_owned()),
        "command timed out",
        false,
    );
    assert_eq!(timeout.category, ErrorCategory::NetworkOrTimeout);

    let generic = diagnose_operation_error(
        6,
        OperationKind::StartContainer,
        Some("web".to_owned()),
        "command `wslc.exe container start web` exited with code Some(1): bind: address already in use\nIf this error is unexpected, please submit a new issue at https://github.com/microsoft/WSL/issues.",
        false,
    );
    assert_eq!(generic.category, ErrorCategory::ConflictOrInUse);
    assert!(!generic.summary.contains("github.com/microsoft/WSL/issues"));
}

#[test]
fn pull_html_error_shows_compact_toast_and_opens_diagnostic_sheet_with_quick_jump() {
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

    let app =
        WslcGuiApp::new_for_test(Arc::new(MockDriver::new()), paths).with_test_snapshot(snapshot);
    let mut harness = Harness::with(Setup::new().size(1280, 900), app);

    harness.app.push_test_event(AppEvent::OperationFailed {
        op: OperationKind::PullImage,
        target: Some("docker.xuanyuan.me/library/redis:latest".to_owned()),
        raw_error: CLOUDFLARE_PULL_ERROR.to_owned(),
        mirror_used: true,
        replace_toast_key: None,
    });
    harness.frame();
    harness.frame();
    harness.settle();

    // Toast must show compact friendly message + Details button, NEVER raw HTML tags.
    let toast_el = harness
        .find(Role::Status, "Failed to pull image")
        .expect("expected localized error toast with title 'Failed to pull image'");
    assert!(
        toast_el.rect().h > 0.0 && toast_el.rect().h < 160.0,
        "error toast must stay compact and never overflow the window (h={})",
        toast_el.rect().h
    );
    assert!(
        harness.find(Role::Label, "<script>").is_none()
            && harness.find(Role::Label, "cf-footer-item-ip").is_none(),
        "raw HTML must NOT appear in toast before opening details"
    );

    // Click "View Details" action button on the toast to open the right-side diagnostic sheet.
    harness.click(Role::Button, "View Details");
    harness.settle();

    assert!(
        harness
            .find(Role::Label, "WSLC_E_IMAGE_NOT_FOUND")
            .is_some(),
        "diagnostic sheet must surface extracted error code badge"
    );
    assert!(
        harness.find(Role::Button, "Copy Full Error").is_some(),
        "diagnostic sheet must provide Copy Full Error button"
    );
    assert!(
        harness.find(Role::Button, "Open Mirror Settings").is_some(),
        "mirror HTML error sheet must provide quick jump to mirror settings"
    );

    // Quick jump closes the sheet and navigates straight to WSL Engine.
    harness.click(Role::Button, "Open Mirror Settings");
    assert_eq!(harness.app.active_page(), &NavPage::Engine);
}
