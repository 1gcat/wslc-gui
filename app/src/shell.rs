use std::collections::{BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use cpui::{Action, App, AppControl, Bitmap, IconName, Key, Options, Shortcut, Sizing, Ui, Window};
use tokio::sync::mpsc as tokio_mpsc;
use wslc_core::{
    AppConfig, AppPaths, AppSnapshot, CompatibilityReview, ConfigStore, DiskUsageAnalyzer,
    DiskUsageReport, EngineHealth, InstallKind, LanguageMode, ProfileStore, RegistryEntry,
    RegistryStore, SavedRunProfile, ThemeMode, UpdateManager, UpdateState,
};
use wslc_driver::{RemoteStatus, SessionTarget, WslcDriver};
use wslc_platform::{SingleInstanceGuard, TrayAction, TrayController};

use crate::error_ux::{
    ERROR_INSPECTOR_SHEET_ID, ErrorInspectAction, ErrorInspectorState, OperationKind,
    diagnose_operation_error, render_error_inspector_sheet,
};
use crate::i18n;
use crate::mini_panel::{mini_panel_options, mini_panel_window, render_mini_panel};
use crate::state::{
    AppCommand, AppEvent, AppServices, LocalizedNotice, NavPage, SessionFilter, ToastLevel,
};
use crate::tasks::{TASK_DRAWER_SHEET_ID, TaskDrawerAction, TaskOutcome, render_task_drawer_sheet};
use crate::theme::{self, SemanticColors};
use crate::views::{self, ViewContext, ViewsState};
use crate::widgets::{StatusTone, badge_pill, brand_logo_mark, status_dot};

const APP_ID: &str = "1gcat.wslc-gui";
const WINDOW_ICON_PNG: &[u8] = include_bytes!("../../assets/generated/tray-healthy.png");

/// Returns `true` only when `start_minimized` is enabled and a live tray icon exists,
/// preventing the app from starting invisibly with no path to reopen or quit.
#[must_use]
pub const fn should_start_in_background(start_minimized: bool, has_tray: bool) -> bool {
    start_minimized && has_tray
}

/// Returns `true` only when `close_to_tray` is enabled and a live tray icon exists,
/// preventing closing the main window from leaving an unreachable zero-window process.
#[must_use]
pub const fn should_hide_to_tray(close_to_tray: bool, has_tray: bool) -> bool {
    close_to_tray && has_tray
}

/// Builds the main window `cpui::Options` using the Arctic Slate & Precision Cyan palette.
#[must_use]
pub fn main_window_options(config: &AppConfig) -> Options {
    let (light, dark) = theme::build_themes(config.compact_density);
    let mut options = Options::new(format!("wslc-gui v{}", env!("CARGO_PKG_VERSION")))
        .size(1180, 740)
        .min_size(860, 560)
        .centered()
        .app_id(APP_ID)
        .appearance(theme::theme_mode_to_appearance(config.theme))
        .themes(light, dark);

    if let Ok(icon) = Bitmap::from_png(WINDOW_ICON_PNG) {
        options = options.icon(icon);
    }
    options
}

struct PendingToast {
    level: ToastLevel,
    message: String,
}

struct PendingLocalizedToast {
    level: ToastLevel,
    notice: LocalizedNotice,
    toast_key: Option<String>,
    replace_toast_key: Option<String>,
    open_tasks_action: bool,
}

struct PendingFailure {
    op: OperationKind,
    target: Option<String>,
    raw_error: String,
    mirror_used: bool,
    replace_toast_key: Option<String>,
}

/// Root `cpui::App` coordinating the main window, floating Tray Mini Panel,
/// close-to-tray zero-window lifecycle, tray actions, and global shortcuts.
pub struct WslcGuiApp {
    services: Option<AppServices>,
    test_snapshot: Arc<AppSnapshot>,
    config: AppConfig,
    active_page: NavPage,
    session_filter: SessionFilter,
    views: ViewsState,
    error_inspector: ErrorInspectorState,
    mini_panel_target: SessionTarget,
    mini_panel_open: bool,
    mini_panel_confirm_terminate: bool,
    pending_open_main: bool,
    pending_toggle_mini_panel: bool,
    quitting: bool,
    theme_initialized: bool,
    animate_theme: bool,
    language_initialized: bool,
    last_reported_visible: Option<bool>,
    command_tx: Option<tokio_mpsc::UnboundedSender<AppCommand>>,
    event_rx: Option<mpsc::Receiver<AppEvent>>,
    pending_toasts: Vec<PendingToast>,
    pending_localized_toasts: Vec<PendingLocalizedToast>,
    pending_failures: Vec<PendingFailure>,
    pending_close_toasts: Vec<String>,
    pending_config_save_notices: VecDeque<LocalizedNotice>,
    pending_clipboard_copy: Option<String>,
    dispatched_commands: Vec<AppCommand>,
    record_commands: bool,
    tray: Option<TrayController>,
    _single_instance: Option<SingleInstanceGuard>,
    second_instance_wake: Arc<AtomicBool>,
    corrupt_backup_banner: Option<PathBuf>,
    test_driver: Option<Arc<dyn WslcDriver>>,
    test_runtime: Option<tokio::runtime::Handle>,
    test_updater: Option<Arc<UpdateManager>>,
    test_config_store: Option<ConfigStore>,
    _test_paths: Option<AppPaths>,
}

impl WslcGuiApp {
    /// Creates the production application wired to live Tokio services and Windows tray.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn new(
        services: AppServices,
        config: AppConfig,
        tray: Option<TrayController>,
        single_instance: Option<SingleInstanceGuard>,
        second_instance_wake: Arc<AtomicBool>,
        corrupt_backup_banner: Option<PathBuf>,
        command_tx: tokio_mpsc::UnboundedSender<AppCommand>,
        event_rx: mpsc::Receiver<AppEvent>,
    ) -> Self {
        let profiles = ProfileStore::from_paths(&services.paths)
            .list()
            .unwrap_or_default();
        let registries = RegistryStore::from_paths(&services.paths)
            .list()
            .unwrap_or_default();
        let mut views = ViewsState {
            profiles,
            ..ViewsState::default()
        };
        views.registries.entries = registries;
        Self {
            services: Some(services),
            test_snapshot: Arc::new(AppSnapshot::default()),
            config,
            active_page: NavPage::Dashboard,
            session_filter: SessionFilter::AllActive,
            views,
            error_inspector: ErrorInspectorState::default(),
            mini_panel_target: SessionTarget::Default,
            mini_panel_open: false,
            mini_panel_confirm_terminate: false,
            pending_open_main: false,
            pending_toggle_mini_panel: false,
            quitting: false,
            theme_initialized: false,
            animate_theme: true,
            language_initialized: false,
            last_reported_visible: None,
            command_tx: Some(command_tx),
            event_rx: Some(event_rx),
            pending_toasts: Vec::new(),
            pending_localized_toasts: Vec::new(),
            pending_failures: Vec::new(),
            pending_close_toasts: Vec::new(),
            pending_config_save_notices: VecDeque::new(),
            pending_clipboard_copy: None,
            dispatched_commands: Vec::new(),
            record_commands: false,
            tray,
            _single_instance: single_instance,
            second_instance_wake,
            corrupt_backup_banner,
            test_driver: None,
            test_runtime: None,
            test_updater: None,
            test_config_store: None,
            _test_paths: None,
        }
    }

    /// Creates a deterministic headless application instance for `cpui-test` harnesses.
    #[must_use]
    pub fn new_for_test(driver: Arc<dyn WslcDriver>, paths: AppPaths) -> Self {
        let mut config = wslc_core::ConfigStore::from_paths(&paths).load().config;
        config.language = LanguageMode::EnUs;
        config.theme = ThemeMode::Light;
        i18n::init_translations(config.language);

        Self {
            services: None,
            test_snapshot: Arc::new(AppSnapshot::default()),
            config,
            active_page: NavPage::Dashboard,
            session_filter: SessionFilter::AllActive,
            views: ViewsState::default(),
            error_inspector: ErrorInspectorState::default(),
            mini_panel_target: SessionTarget::Default,
            mini_panel_open: false,
            mini_panel_confirm_terminate: false,
            pending_open_main: false,
            pending_toggle_mini_panel: false,
            quitting: false,
            theme_initialized: false,
            animate_theme: false,
            language_initialized: false,
            last_reported_visible: None,
            command_tx: None,
            event_rx: None,
            pending_toasts: Vec::new(),
            pending_localized_toasts: Vec::new(),
            pending_failures: Vec::new(),
            pending_close_toasts: Vec::new(),
            pending_config_save_notices: VecDeque::new(),
            pending_clipboard_copy: None,
            dispatched_commands: Vec::new(),
            record_commands: true,
            tray: None,
            _single_instance: None,
            second_instance_wake: Arc::new(AtomicBool::new(false)),
            corrupt_backup_banner: None,
            test_driver: Some(driver),
            test_runtime: None,
            test_updater: None,
            test_config_store: None,
            _test_paths: Some(paths),
        }
    }

    /// Replaces the snapshot rendered in headless test mode.
    #[must_use]
    pub fn with_test_snapshot(mut self, snapshot: AppSnapshot) -> Self {
        self.test_snapshot = Arc::new(snapshot);
        self
    }

    /// Overrides the initial config in headless test mode.
    #[must_use]
    pub fn with_test_config(mut self, config: AppConfig) -> Self {
        self.config = config;
        self
    }

    /// Sets the simulated `wslc-remote` probe status in headless test mode.
    #[must_use]
    pub fn with_test_remote_status(mut self, status: RemoteStatus) -> Self {
        self.views.remote_status = status;
        self
    }

    /// Pre-populates saved container run profiles in headless test mode.
    #[must_use]
    pub fn with_test_profiles(mut self, profiles: Vec<SavedRunProfile>) -> Self {
        self.views.profiles = profiles;
        self
    }

    /// Pre-populates registry entries in headless test mode.
    #[must_use]
    pub fn with_test_registries(mut self, entries: Vec<RegistryEntry>) -> Self {
        self.views.registries.entries = entries;
        self
    }

    /// Injects an [`AppEvent`] directly into the application in headless `cpui-test` runs.
    pub fn push_test_event(&mut self, event: AppEvent) {
        self.handle_app_event(event);
    }

    /// Attaches a Tokio runtime handle so dispatched mutation commands execute directly
    /// against the injected mock driver during headless `cpui-test` interactions.
    #[must_use]
    pub fn with_test_runtime(mut self, handle: tokio::runtime::Handle) -> Self {
        self.test_runtime = Some(handle);
        self
    }

    /// Injects a deterministic [`UpdateManager`] in headless test mode.
    #[must_use]
    pub fn with_test_updater(mut self, updater: Arc<UpdateManager>) -> Self {
        self.test_updater = Some(updater);
        self
    }

    /// Persists `AppCommand::SaveConfig` to `store` during headless `cpui-test` runs.
    #[must_use]
    pub fn with_test_config_store(mut self, store: ConfigStore) -> Self {
        self.test_config_store = Some(store);
        self
    }

    /// Seeds a deterministic [`CompatibilityReview`] returned when clicking `Review & Up`
    /// in headless `cpui-test` runs.
    #[must_use]
    pub fn with_test_compose_review(
        mut self,
        session: SessionTarget,
        name: impl Into<String>,
        review: CompatibilityReview,
    ) -> Self {
        self.views
            .compose
            .preseeded_reviews
            .insert((session, name.into()), review);
        self
    }

    /// Pre-populates a [`DiskUsageReport`] in headless test mode without firing auto-analyze.
    #[must_use]
    pub fn with_test_disk_report(mut self, report: DiskUsageReport) -> Self {
        self.views.disk_usage.report = Some(report);
        self.views.disk_usage.auto_requested = true;
        self
    }

    /// Returns the currently active navigation destination.
    #[must_use]
    pub fn active_page(&self) -> &NavPage {
        &self.active_page
    }

    /// Returns the current application configuration.
    #[must_use]
    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    /// Returns `true` when closing `Window::MAIN` should keep the process alive in the tray.
    #[must_use]
    pub fn should_hide_to_tray_on_close(&self) -> bool {
        should_hide_to_tray(self.config.close_to_tray, self.tray.is_some())
    }

    /// Returns `true` once shutdown has been requested.
    #[must_use]
    pub fn is_quitting(&self) -> bool {
        self.quitting
    }

    /// Drains all commands dispatched since the previous call (populated in test mode).
    pub fn drain_dispatched_commands(&mut self) -> Vec<AppCommand> {
        std::mem::take(&mut self.dispatched_commands)
    }

    fn current_snapshot(&self) -> Arc<AppSnapshot> {
        if let Some(services) = &self.services {
            services.monitor.snapshot()
        } else {
            Arc::clone(&self.test_snapshot)
        }
    }

    fn update_state(&self) -> UpdateState {
        if let Some(services) = &self.services {
            services.updater.snapshot()
        } else if let Some(updater) = &self.test_updater {
            updater.snapshot()
        } else {
            UpdateState::Idle
        }
    }

    fn has_available_update(&self) -> bool {
        if let Some(services) = &self.services {
            services.updater.has_available_update()
        } else if let Some(updater) = &self.test_updater {
            updater.has_available_update()
        } else {
            false
        }
    }

    fn install_kind(&self) -> InstallKind {
        if let Some(services) = &self.services {
            services.updater.install_kind()
        } else if let Some(updater) = &self.test_updater {
            updater.install_kind()
        } else {
            InstallKind::current()
        }
    }

    fn dispatch(&mut self, mut cmd: AppCommand) {
        if let AppCommand::PullImage {
            ref mut task_id,
            ref session,
            ref options,
            bypass_mirror,
        } = cmd
            && task_id.is_none()
        {
            let preview =
                views::resolve_mirror_preview(&options.image, &self.config, bypass_mirror);
            let allocated = self.views.tasks.start_pull_task(
                session.clone(),
                options.clone(),
                Some(preview.resolved),
                preview.rewritten,
                bypass_mirror,
            );
            *task_id = Some(allocated);
        }
        if self.record_commands {
            self.dispatched_commands.push(cmd.clone());
        }
        if matches!(cmd, AppCommand::Quit) {
            self.quitting = true;
            return;
        }
        self.enqueue_command_start_feedback(&cmd);
        if let AppCommand::SaveConfig(ref cfg) = cmd {
            self.config = cfg.clone();
            let notice = self
                .views
                .pending_config_notice
                .take()
                .unwrap_or(LocalizedNotice::ConfigSaved);
            self.pending_config_save_notices.push_back(notice);
            let muted = !cfg.notifications.enabled;
            if let Some(tray) = &self.tray {
                tray.set_theme(cfg.theme);
                tray.set_muted(muted);
            } else if let Some(services) = &self.services {
                if let Some(handle) = &services.tray_handle {
                    handle.set_theme(cfg.theme);
                    handle.set_muted(muted);
                } else {
                    services.tray_muted.store(muted, Ordering::Release);
                }
            }
        }
        if let Some(tx) = &self.command_tx {
            let _ = tx.send(cmd);
        } else if let AppCommand::SaveConfig(cfg) = cmd {
            let res = if let Some(store) = &self.test_config_store {
                store.save(&cfg).map_err(|e| e.to_string())
            } else {
                Ok(())
            };
            self.handle_app_event(AppEvent::ConfigSaved(res));
        } else if let (Some(driver), Some(rt)) = (&self.test_driver, &self.test_runtime) {
            execute_test_command(Arc::clone(driver), rt, &mut self.views, cmd);
        }
    }

    fn enqueue_command_start_feedback(&mut self, cmd: &AppCommand) {
        let started: Option<(OperationKind, Option<String>, String)> = match cmd {
            AppCommand::Refresh => {
                self.pending_localized_toasts.push(PendingLocalizedToast {
                    level: ToastLevel::Info,
                    notice: LocalizedNotice::Refreshed,
                    toast_key: Some("inventory-refresh".to_owned()),
                    replace_toast_key: None,
                    open_tasks_action: false,
                });
                None
            }
            AppCommand::PullImage { options, .. } => {
                self.pending_localized_toasts.push(PendingLocalizedToast {
                    level: ToastLevel::Info,
                    notice: LocalizedNotice::OperationStarted {
                        op: OperationKind::PullImage,
                        target: Some(options.image.clone()),
                    },
                    toast_key: Some(format!("op-pull-{}", options.image)),
                    replace_toast_key: None,
                    open_tasks_action: true,
                });
                None
            }
            AppCommand::BuildImage { options, .. } => Some((
                OperationKind::BuildImage,
                options
                    .tags
                    .first()
                    .cloned()
                    .or_else(|| Some(options.context_dir.clone())),
                "op-build".to_owned(),
            )),
            AppCommand::PushImage { options, .. } => Some((
                OperationKind::PushImage,
                Some(options.image.clone()),
                format!("op-push-{}", options.image),
            )),
            AppCommand::SaveImage { images, .. } => Some((
                OperationKind::SaveImage,
                images.first().cloned(),
                "op-save-image".to_owned(),
            )),
            AppCommand::LoadImage { input_path, .. } => Some((
                OperationKind::LoadImage,
                Some(input_path.display().to_string()),
                "op-load-image".to_owned(),
            )),
            AppCommand::ImportImage { tarball_path, .. } => Some((
                OperationKind::ImportImage,
                Some(tarball_path.display().to_string()),
                "op-import-image".to_owned(),
            )),
            AppCommand::RunContainer { options, .. } => Some((
                OperationKind::RunContainer,
                Some(options.image.clone()),
                format!("op-run-{}", options.image),
            )),
            AppCommand::RegistryLogin { server, .. } => {
                let host = server
                    .clone()
                    .unwrap_or_else(|| wslc_core::DOCKER_HUB_HOST.to_owned());
                Some((
                    OperationKind::RegistryLogin,
                    Some(host.clone()),
                    format!("op-login-{host}"),
                ))
            }
            AppCommand::RegistryLogout { server, .. } => {
                let host = server
                    .clone()
                    .unwrap_or_else(|| wslc_core::DOCKER_HUB_HOST.to_owned());
                Some((
                    OperationKind::RegistryLogout,
                    Some(host.clone()),
                    format!("op-logout-{host}"),
                ))
            }
            _ => None,
        };

        if let Some((op, target, key)) = started {
            self.pending_localized_toasts.push(PendingLocalizedToast {
                level: ToastLevel::Info,
                notice: LocalizedNotice::OperationStarted { op, target },
                toast_key: Some(key),
                replace_toast_key: None,
                open_tasks_action: false,
            });
        }
    }

    fn apply_tray_mute(&mut self, new_muted: bool) {
        if let Some(services) = &self.services {
            services.tray_muted.store(new_muted, Ordering::Release);
        }
        self.config.notifications.enabled = !new_muted;
        let cfg = self.config.clone();
        self.dispatch(AppCommand::SaveConfig(cfg));
    }

    fn handle_tray_action(&mut self, action: TrayAction, snapshot: &AppSnapshot) {
        match action {
            TrayAction::ToggleMiniPanel => {
                self.pending_toggle_mini_panel = true;
            }
            TrayAction::OpenMainWindow => {
                self.pending_open_main = true;
            }
            TrayAction::QuickContainerToggle(key) => {
                let running = snapshot
                    .containers
                    .get(&key)
                    .is_some_and(|c| c.state.is_running());
                if running {
                    self.dispatch(AppCommand::StopContainer(key));
                } else {
                    self.dispatch(AppCommand::StartContainer(key));
                }
            }
            TrayAction::ToggleMuteNotifications(new_muted) => {
                self.apply_tray_mute(new_muted);
            }
            TrayAction::CheckForUpdates => {
                if matches!(self.active_page, NavPage::ContainerDetail(_)) {
                    self.dispatch(AppCommand::StopContainerLogs);
                }
                self.active_page = NavPage::Settings;
                self.pending_open_main = true;
                self.dispatch(AppCommand::CheckUpdates { manual: true });
            }
            TrayAction::Quit => {
                self.quitting = true;
            }
        }
    }

    fn handle_global_shortcuts(&mut self, ui: &mut Ui<'_>) {
        if ui.shortcut_pressed(Shortcut::new('r').ctrl()) {
            self.dispatch(AppCommand::Refresh);
        }
        let prev_page = self.active_page.clone();
        let core_items = NavPage::core_items();
        for (idx, digit) in ['1', '2', '3', '4', '5', '6', '7', '8']
            .into_iter()
            .enumerate()
        {
            if ui.shortcut_pressed(Shortcut::new(digit).ctrl())
                && let Some(page) = core_items.get(idx)
            {
                self.active_page = page.clone();
            }
        }
        if ui.key_pressed(Key::Escape) && matches!(self.active_page, NavPage::ContainerDetail(_)) {
            self.active_page = NavPage::Containers;
        }
        if matches!(prev_page, NavPage::ContainerDetail(_))
            && !matches!(self.active_page, NavPage::ContainerDetail(_))
        {
            self.dispatch(AppCommand::StopContainerLogs);
        }
    }

    fn flush_pending_toasts(&mut self, ui: &mut Ui<'_>) {
        for key in std::mem::take(&mut self.pending_close_toasts) {
            ui.close_toast(key);
        }

        let toasts = std::mem::take(&mut self.pending_toasts);
        for item in toasts {
            match item.level {
                ToastLevel::Info => {
                    ui.toast(&item.message);
                }
                ToastLevel::Success => {
                    ui.toast(&item.message).success();
                }
                ToastLevel::Warning => {
                    ui.toast(&item.message).warning();
                }
                ToastLevel::Error => {
                    ui.toast(&item.message).danger();
                }
            }
        }

        let localized = std::mem::take(&mut self.pending_localized_toasts);
        for item in localized {
            if let Some(prev_key) = item.replace_toast_key {
                ui.close_toast(prev_key);
            }
            let (title, description) = format_localized_notice(&item.notice);
            let mut toast = ui.toast(&title);
            if let Some(desc) = description {
                toast = toast.description(desc);
            }
            if let Some(key) = item.toast_key {
                toast = toast.key(key);
            }
            if item.open_tasks_action {
                toast = toast.action(cpui::t!("task-view-progress"), TaskDrawerAction::OpenLatest);
            }
            match item.level {
                ToastLevel::Info => {}
                ToastLevel::Success => {
                    let _ = toast.success();
                }
                ToastLevel::Warning => {
                    let _ = toast.warning();
                }
                ToastLevel::Error => {
                    let _ = toast.danger();
                }
            }
        }

        let failures = std::mem::take(&mut self.pending_failures);
        for fail in failures {
            if let Some(prev_key) = fail.replace_toast_key {
                ui.close_toast(prev_key);
            }
            let id = self.error_inspector.allocate_id();
            let diagnosis = diagnose_operation_error(
                id,
                fail.op,
                fail.target,
                &fail.raw_error,
                fail.mirror_used,
            );
            let title = diagnosis.title.clone();
            let summary = diagnosis.summary.clone();
            let (err_id, action) = self.error_inspector.record(diagnosis);
            ui.toast(&title)
                .description(&summary)
                .danger()
                .key(("op-error", err_id))
                .action(cpui::t!("action-view-details"), action);
        }
    }

    fn render_main_window(&mut self, ui: &mut Ui<'_>) {
        if let Some(services) = &self.services {
            services.notifier.set_waker(ui.waker());
        }

        for (slot, &action) in ErrorInspectAction::all().iter().enumerate() {
            if ui.action(action) && self.error_inspector.select_by_slot(slot) {
                ui.open_dialog(ERROR_INSPECTOR_SHEET_ID);
            }
        }
        if ui.action(TaskDrawerAction::OpenLatest) && self.views.tasks.select_latest() {
            self.views.tasks.close_pull_toasts(ui);
            ui.open_dialog(TASK_DRAWER_SHEET_ID);
        }

        self.handle_global_shortcuts(ui);
        self.flush_pending_toasts(ui);
        if let Some(report) = self.pending_clipboard_copy.take() {
            ui.copy_text(&report);
            ui.toast(cpui::t!("toast-copied")).success();
        }

        let snapshot = self.current_snapshot();
        let theme = ui.theme();
        let mut pending_cmds = Vec::new();
        let mut navigate_to = None;

        ui.column().fill().bg(theme.background).children(|ui| {
            self.render_header(ui, &snapshot, &mut pending_cmds);
            ui.separator();

            ui.row().w_fill().h(Sizing::FILL).children(|ui| {
                self.render_sidebar(ui, &snapshot);
                ui.column().w(1).h_fill().bg(theme.border).children(|_| {});

                ui.scroll()
                    .w(Sizing::FILL)
                    .h_fill()
                    .p(20)
                    .gap(16)
                    .children(|ui| {
                        self.render_config_recovery_banner(ui);
                        self.render_active_page(ui, &snapshot, &mut pending_cmds, &mut navigate_to);
                    });
            });
        });

        // Shared dialogs and diagnostic sheet rendered at root window level.
        {
            let mut vctx = ViewContext {
                snapshot: &snapshot,
                config: &self.config,
                session_filter: &self.session_filter,
                pending_cmds: &mut pending_cmds,
                navigate_to: &mut navigate_to,
            };
            views::container_dialogs::render_container_dialogs(ui, &mut self.views, &mut vctx);
            views::image_dialogs::render_image_dialogs(ui, &mut self.views, &mut vctx);
            views::render_inspect_modal(ui, &mut self.views.inspect_modal);
            render_error_inspector_sheet(ui, &mut self.error_inspector, &mut navigate_to);
            render_task_drawer_sheet(ui, &mut self.views.tasks, &mut pending_cmds);
        }

        if let Some(next_page) = navigate_to {
            if matches!(self.active_page, NavPage::ContainerDetail(_))
                && !matches!(next_page, NavPage::ContainerDetail(_))
                && !pending_cmds.contains(&AppCommand::StopContainerLogs)
            {
                pending_cmds.push(AppCommand::StopContainerLogs);
            }
            self.active_page = next_page;
        }
        for cmd in pending_cmds {
            self.dispatch(cmd);
        }
    }

    fn render_header(
        &mut self,
        ui: &mut Ui<'_>,
        snapshot: &AppSnapshot,
        pending_cmds: &mut Vec<AppCommand>,
    ) {
        let theme = ui.theme();
        let mut session_options = vec![(
            SessionFilter::AllActive,
            cpui::t!("session-all-active").to_string(),
        )];
        let mut known_sessions = BTreeSet::new();
        known_sessions.insert(SessionTarget::Default);
        for info in &snapshot.sessions {
            let target = if info.is_default
                || info.name.trim().is_empty()
                || info.name.eq_ignore_ascii_case("default")
            {
                SessionTarget::Default
            } else {
                SessionTarget::Named(info.name.trim().to_owned())
            };
            known_sessions.insert(target);
        }
        for target in known_sessions {
            let label = target.display_name().to_owned();
            session_options.push((SessionFilter::Only(target), label));
        }

        ui.row()
            .w_fill()
            .h(48)
            .px(16)
            .gap(10)
            .items_center()
            .bg(theme.surface)
            .children(|ui| {
                brand_logo_mark(ui, 24.0);
                ui.text(cpui::t!("app-title")).font_bold();
                badge_pill(
                    ui,
                    format!("v{}", env!("CARGO_PKG_VERSION")),
                    theme.muted,
                    theme.muted_foreground,
                );
                ui.spacer();

                let total_tasks = self.views.tasks.tasks.len();
                if total_tasks > 0 {
                    let running_tasks = self.views.tasks.running_count();
                    if running_tasks > 0 {
                        let label = if let Some(pct) = self.views.tasks.active_overall_progress() {
                            cpui::t!(
                                "task-header-running-pct",
                                count = running_tasks,
                                percent = (pct * 100.0).round() as u64
                            )
                            .to_string()
                        } else {
                            cpui::t!("task-header-running", count = running_tasks).to_string()
                        };
                        if ui
                            .button(label)
                            .primary()
                            .small()
                            .icon(IconName::Download)
                            .clicked()
                            && self.views.tasks.select_latest()
                        {
                            self.views.tasks.close_pull_toasts(ui);
                            ui.open_dialog(TASK_DRAWER_SHEET_ID);
                        }
                    } else if ui
                        .button(cpui::t!("task-header-history", count = total_tasks))
                        .outline()
                        .small()
                        .icon(IconName::History)
                        .clicked()
                        && self.views.tasks.select_latest()
                    {
                        ui.open_dialog(TASK_DRAWER_SHEET_ID);
                    }
                }

                ui.text(cpui::t!("session-filter-label")).text_sm().muted();
                ui.select(&mut self.session_filter, &session_options)
                    .small()
                    .w(150);

                let refresh_label = cpui::t!("action-refresh").to_string();
                if ui
                    .button("")
                    .ghost()
                    .small()
                    .icon(IconName::Refresh)
                    .icon_only()
                    .aria_label(&refresh_label)
                    .tooltip(&refresh_label)
                    .clicked()
                {
                    pending_cmds.push(AppCommand::Refresh);
                }
            });
    }

    fn render_sidebar(&mut self, ui: &mut Ui<'_>, snapshot: &AppSnapshot) {
        let theme = ui.theme();
        let mut selected = self.active_page.sidebar_active_key();
        let has_update = self.has_available_update();

        let container_count = snapshot
            .containers
            .keys()
            .filter(|k| self.session_filter.matches(&k.session))
            .count();
        let running_count = snapshot
            .containers
            .iter()
            .filter(|(k, c)| self.session_filter.matches(&k.session) && c.state.is_running())
            .count();
        let image_count = snapshot
            .images
            .keys()
            .filter(|k| self.session_filter.matches(&k.session))
            .count();
        let volume_count = snapshot
            .volumes
            .keys()
            .filter(|k| self.session_filter.matches(&k.session))
            .count();
        let network_count = snapshot
            .networks
            .keys()
            .filter(|k| self.session_filter.matches(&k.session))
            .count();
        let endpoint_count = snapshot
            .endpoints
            .iter()
            .filter(|e| self.session_filter.matches(&e.key.session))
            .count();
        let compose_count = snapshot
            .compose_projects
            .iter()
            .filter(|p| self.session_filter.matches(&p.session))
            .count();

        ui.column()
            .w(216)
            .h_fill()
            .p(8)
            .gap(4)
            .bg(theme.surface)
            .children(|ui| {
                ui.sidebar_label(cpui::t!("sidebar-group-resources"));
                for page in NavPage::core_items() {
                    let badge = match page {
                        NavPage::Containers if container_count > 0 => {
                            Some(container_count.to_string())
                        }
                        NavPage::Images if image_count > 0 => Some(image_count.to_string()),
                        NavPage::Volumes if volume_count > 0 => Some(volume_count.to_string()),
                        NavPage::Networks if network_count > 0 => Some(network_count.to_string()),
                        NavPage::Endpoints if endpoint_count > 0 => {
                            Some(endpoint_count.to_string())
                        }
                        NavPage::Compose if compose_count > 0 => Some(compose_count.to_string()),
                        _ => None,
                    };
                    let item = ui
                        .sidebar_item(&mut selected, page.clone(), cpui::t!(page.label_key()))
                        .icon(page.icon());
                    if let Some(badge) = badge {
                        item.badge(badge);
                    }
                }

                ui.spacer();
                ui.separator();

                let (tone, pill_text) = match snapshot.engine_health {
                    EngineHealth::Running => (
                        StatusTone::Running,
                        cpui::t!(
                            "engine-status-running",
                            running = running_count,
                            total = container_count
                        )
                        .to_string(),
                    ),
                    EngineHealth::Idle => {
                        (StatusTone::Idle, cpui::t!("engine-status-idle").to_string())
                    }
                    EngineHealth::Degraded => (
                        StatusTone::Warning,
                        cpui::t!(
                            "engine-status-degraded",
                            running = running_count,
                            total = container_count
                        )
                        .to_string(),
                    ),
                    EngineHealth::Unreachable => (
                        StatusTone::Error,
                        cpui::t!("engine-status-unreachable").to_string(),
                    ),
                };

                ui.row()
                    .w_fill()
                    .px(10)
                    .py(6)
                    .gap(8)
                    .items_center()
                    .rounded_sm()
                    .bg(theme.muted)
                    .children(|ui| {
                        status_dot(ui, tone);
                        ui.text(pill_text).text_sm().font_medium().truncate();
                    });

                ui.separator();
                ui.sidebar_label(cpui::t!("sidebar-group-platform"));
                for page in NavPage::platform_items() {
                    let item = ui
                        .sidebar_item(&mut selected, page.clone(), cpui::t!(page.label_key()))
                        .icon(page.icon());
                    if matches!(page, NavPage::Settings) && has_update {
                        item.badge("●");
                    }
                }
            });

        if selected != self.active_page.sidebar_active_key() {
            if matches!(self.active_page, NavPage::ContainerDetail(_)) {
                self.dispatch(AppCommand::StopContainerLogs);
            }
            self.active_page = selected;
        }
    }

    fn render_config_recovery_banner(&mut self, ui: &mut Ui<'_>) {
        let Some(path) = self.corrupt_backup_banner.clone() else {
            return;
        };
        let semantic = SemanticColors::palette();
        let is_dark = ui.theme().is_dark();
        let mut dismiss = false;

        ui.row()
            .w_fill()
            .p(10)
            .gap(8)
            .items_center()
            .rounded_sm()
            .bg(SemanticColors::pill_bg(semantic.amber, is_dark))
            .border(1, semantic.amber)
            .children(|ui| {
                ui.icon(IconName::Warning)
                    .size(16)
                    .text_color(semantic.amber);
                ui.text(cpui::t!(
                    "config-recovered-banner",
                    path = path.display().to_string()
                ))
                .text_sm();
                ui.spacer();
                if ui
                    .button(cpui::t!("action-dismiss"))
                    .ghost()
                    .small()
                    .clicked()
                {
                    dismiss = true;
                }
            });

        if dismiss {
            self.corrupt_backup_banner = None;
        }
    }

    fn render_active_page(
        &mut self,
        ui: &mut Ui<'_>,
        snapshot: &AppSnapshot,
        pending_cmds: &mut Vec<AppCommand>,
        navigate_to: &mut Option<NavPage>,
    ) {
        let active = self.active_page.clone();
        match active {
            NavPage::Dashboard => {
                let mut vctx = ViewContext {
                    snapshot,
                    config: &self.config,
                    session_filter: &self.session_filter,
                    pending_cmds,
                    navigate_to,
                };
                views::dashboard::render_dashboard(ui, &mut vctx);
            }
            NavPage::Containers => {
                let mut vctx = ViewContext {
                    snapshot,
                    config: &self.config,
                    session_filter: &self.session_filter,
                    pending_cmds,
                    navigate_to,
                };
                views::containers::render_containers(ui, &mut self.views, &mut vctx);
            }
            NavPage::ContainerDetail(key) => {
                let mut vctx = ViewContext {
                    snapshot,
                    config: &self.config,
                    session_filter: &self.session_filter,
                    pending_cmds,
                    navigate_to,
                };
                views::container_detail::render_container_detail(
                    ui,
                    &key,
                    &mut self.views,
                    &mut vctx,
                );
            }
            NavPage::Images => {
                let mut vctx = ViewContext {
                    snapshot,
                    config: &self.config,
                    session_filter: &self.session_filter,
                    pending_cmds,
                    navigate_to,
                };
                views::images::render_images(ui, &mut self.views, &mut vctx);
            }
            NavPage::Volumes => {
                let mut vctx = ViewContext {
                    snapshot,
                    config: &self.config,
                    session_filter: &self.session_filter,
                    pending_cmds,
                    navigate_to,
                };
                views::volumes::render_volumes(ui, &mut self.views, &mut vctx);
            }
            NavPage::Networks => {
                let mut vctx = ViewContext {
                    snapshot,
                    config: &self.config,
                    session_filter: &self.session_filter,
                    pending_cmds,
                    navigate_to,
                };
                views::networks::render_networks(ui, &mut self.views, &mut vctx);
            }
            NavPage::Endpoints => {
                let mut vctx = ViewContext {
                    snapshot,
                    config: &self.config,
                    session_filter: &self.session_filter,
                    pending_cmds,
                    navigate_to,
                };
                views::endpoints::render_endpoints(ui, &mut self.views, &mut vctx);
            }
            NavPage::Compose => {
                let mut vctx = ViewContext {
                    snapshot,
                    config: &self.config,
                    session_filter: &self.session_filter,
                    pending_cmds,
                    navigate_to,
                };
                views::compose::render_compose(ui, &mut self.views, &mut vctx);
            }
            NavPage::Activity => {
                let mut vctx = ViewContext {
                    snapshot,
                    config: &self.config,
                    session_filter: &self.session_filter,
                    pending_cmds,
                    navigate_to,
                };
                views::activity::render_activity(ui, &mut self.views, &mut vctx);
            }
            NavPage::Registries => {
                let mut vctx = ViewContext {
                    snapshot,
                    config: &self.config,
                    session_filter: &self.session_filter,
                    pending_cmds,
                    navigate_to,
                };
                views::registries::render_registries(ui, &mut self.views, &mut vctx);
            }
            NavPage::Engine => {
                let mut vctx = ViewContext {
                    snapshot,
                    config: &self.config,
                    session_filter: &self.session_filter,
                    pending_cmds,
                    navigate_to,
                };
                views::engine::render_engine(ui, &mut self.views, &mut vctx);
            }
            NavPage::DiskUsage => {
                let mut vctx = ViewContext {
                    snapshot,
                    config: &self.config,
                    session_filter: &self.session_filter,
                    pending_cmds,
                    navigate_to,
                };
                views::disk_usage::render_disk_usage(ui, &mut self.views, &mut vctx);
            }
            NavPage::Settings => {
                let update_state = self.update_state();
                let install_kind = self.install_kind();
                if let Some(notice) = views::settings::render_settings(
                    ui,
                    &mut self.views,
                    &mut self.config,
                    pending_cmds,
                    self.animate_theme,
                    self.tray.as_ref(),
                    &update_state,
                    install_kind,
                ) {
                    self.views.pending_config_notice = Some(notice);
                    let next_cfg = self.config.clone();
                    pending_cmds.push(AppCommand::SaveConfig(next_cfg));
                }
            }
        }
    }

    fn handle_app_event(&mut self, event: AppEvent) {
        match event {
            AppEvent::Toast { level, message } => {
                self.pending_toasts.push(PendingToast { level, message });
            }
            AppEvent::LocalizedToast {
                level,
                notice,
                toast_key,
                replace_toast_key,
            } => {
                self.pending_localized_toasts.push(PendingLocalizedToast {
                    level,
                    notice,
                    toast_key,
                    replace_toast_key,
                    open_tasks_action: false,
                });
            }
            AppEvent::OperationFailed {
                op,
                target,
                raw_error,
                mirror_used,
                replace_toast_key,
            } => {
                self.pending_failures.push(PendingFailure {
                    op,
                    target,
                    raw_error,
                    mirror_used,
                    replace_toast_key,
                });
            }
            AppEvent::CloseToast { key } => {
                self.pending_close_toasts.push(key);
            }
            AppEvent::TaskOutput {
                task_id,
                channel,
                text,
                carriage_return,
            } => {
                self.views
                    .tasks
                    .apply_output(task_id, channel, &text, carriage_return);
            }
            AppEvent::TaskFinished { task_id, outcome } => {
                self.views.tasks.finish_task(task_id, outcome);
            }
            AppEvent::ConfigSaved(result) => {
                let notice = self
                    .pending_config_save_notices
                    .pop_front()
                    .unwrap_or(LocalizedNotice::ConfigSaved);
                match result {
                    Ok(()) => {
                        self.pending_localized_toasts.push(PendingLocalizedToast {
                            level: ToastLevel::Success,
                            notice,
                            toast_key: Some("config-saved".to_owned()),
                            replace_toast_key: None,
                            open_tasks_action: false,
                        });
                    }
                    Err(err) => {
                        self.pending_failures.push(PendingFailure {
                            op: OperationKind::SaveConfig,
                            target: Some("config.toml".to_owned()),
                            raw_error: err,
                            mirror_used: false,
                            replace_toast_key: None,
                        });
                    }
                }
            }
            AppEvent::CommandFinished { label, result } => {
                if let Err(err) = result {
                    self.pending_failures.push(PendingFailure {
                        op: OperationKind::Other,
                        target: Some(label),
                        raw_error: err,
                        mirror_used: false,
                        replace_toast_key: None,
                    });
                }
            }
            AppEvent::ContainerInspectLoaded { key, result } => {
                self.views.apply_container_inspect(&key, result);
            }
            AppEvent::ContainerLogsReset { key } => {
                if self.views.detail.key.as_ref() == Some(&key) {
                    self.views.detail.logs_lines.clear();
                    self.views.detail.logs_error = None;
                }
            }
            AppEvent::ContainerLogLine { key, line } => {
                self.views.detail.push_log_line(&key, line);
            }
            AppEvent::ContainerLogsEnded { key, error } => {
                if self.views.detail.key.as_ref() == Some(&key) {
                    self.views.detail.logs_streaming = false;
                    self.views.detail.logs_error = error;
                }
            }
            AppEvent::ContainerDiffLoaded { key, result } => {
                self.views.apply_container_diff(&key, result);
            }
            AppEvent::ContainerFilesListed { key, path, result } => {
                self.views.apply_container_files(&key, path, result);
            }
            AppEvent::ContainerFilePreviewLoaded { key, path, result } => {
                self.views.apply_container_file_preview(&key, path, result);
            }
            AppEvent::ImageInspectLoaded { key, result }
            | AppEvent::VolumeInspectLoaded { key, result }
            | AppEvent::NetworkInspectLoaded { key, result } => {
                self.views.apply_resource_inspect(&key, result);
            }
            AppEvent::ProfilesUpdated(profiles) => {
                self.views.profiles = profiles;
            }
            AppEvent::FaviconLoaded { url, png } => {
                self.views.set_favicon(url, png);
            }
            AppEvent::RemoteStatusUpdated(status) => {
                self.views.remote_status = status;
            }
            AppEvent::ComposeProjectsUpdated(_) => {}
            AppEvent::ComposeReviewReady {
                session,
                name,
                result,
            } => {
                if self.views.compose.review_target.as_ref() == Some(&(session, name)) {
                    self.views.compose.review_loading = false;
                    match result {
                        Ok(review) => {
                            self.views.compose.review_data = Some(review);
                            self.views.compose.review_error = None;
                        }
                        Err(err) => {
                            self.views.compose.review_error = Some(err);
                        }
                    }
                }
            }
            AppEvent::ComposeActionFinished {
                session,
                name,
                result: _,
            } => {
                if self.views.compose.busy_project.as_ref() == Some(&(session, name)) {
                    self.views.compose.busy_project = None;
                }
            }
            AppEvent::ActivityCleared(res) => match res {
                Ok(()) => {
                    self.pending_localized_toasts.push(PendingLocalizedToast {
                        level: ToastLevel::Success,
                        notice: LocalizedNotice::OperationSucceeded {
                            op: OperationKind::ClearActivity,
                            target: None,
                        },
                        toast_key: Some("activity-cleared".to_owned()),
                        replace_toast_key: None,
                        open_tasks_action: false,
                    });
                }
                Err(err) => {
                    self.pending_failures.push(PendingFailure {
                        op: OperationKind::ClearActivity,
                        target: None,
                        raw_error: err,
                        mirror_used: false,
                        replace_toast_key: None,
                    });
                }
            },
            AppEvent::RegistriesUpdated(entries) => {
                self.views.registries.entries = entries;
            }
            AppEvent::RegistryLoginFinished { host, result } => {
                self.views.registries.login_busy = false;
                let replace_key = Some(format!("op-login-{host}"));
                match result {
                    Ok(()) => {
                        self.pending_localized_toasts.push(PendingLocalizedToast {
                            level: ToastLevel::Success,
                            notice: LocalizedNotice::OperationSucceeded {
                                op: OperationKind::RegistryLogin,
                                target: Some(host),
                            },
                            toast_key: None,
                            replace_toast_key: replace_key,
                            open_tasks_action: false,
                        });
                    }
                    Err(err) => {
                        self.pending_failures.push(PendingFailure {
                            op: OperationKind::RegistryLogin,
                            target: Some(host),
                            raw_error: err,
                            mirror_used: false,
                            replace_toast_key: replace_key,
                        });
                    }
                }
            }
            AppEvent::RegistryLogoutFinished { host, result } => {
                let replace_key = Some(format!("op-logout-{host}"));
                match result {
                    Ok(()) => {
                        self.pending_localized_toasts.push(PendingLocalizedToast {
                            level: ToastLevel::Success,
                            notice: LocalizedNotice::OperationSucceeded {
                                op: OperationKind::RegistryLogout,
                                target: Some(host),
                            },
                            toast_key: None,
                            replace_toast_key: replace_key,
                            open_tasks_action: false,
                        });
                    }
                    Err(err) => {
                        self.pending_failures.push(PendingFailure {
                            op: OperationKind::RegistryLogout,
                            target: Some(host),
                            raw_error: err,
                            mirror_used: false,
                            replace_toast_key: replace_key,
                        });
                    }
                }
            }
            AppEvent::EngineInfoLoaded { session: _, result } => {
                self.views.engine.info_loading = false;
                match result {
                    Ok(info) => {
                        self.views.engine.info = Some(info);
                        self.views.engine.info_error = None;
                    }
                    Err(err) => {
                        self.views.engine.info_error = Some(err);
                    }
                }
            }
            AppEvent::SessionActionFinished { target } => {
                if let Some(target) = target {
                    self.views.engine.starting_sessions.remove(&target);
                    self.views.engine.terminating_sessions.remove(&target);
                } else {
                    self.views.engine.starting_sessions.clear();
                    self.views.engine.terminating_sessions.clear();
                }
            }
            AppEvent::SettingsYamlLoaded(result) => {
                self.views.engine.settings_loading = false;
                match result {
                    Ok(file) => {
                        self.views.engine.apply_settings_file(&file);
                        self.views.engine.settings_error = None;
                    }
                    Err(err) => {
                        self.views.engine.settings_error = Some(err);
                    }
                }
            }
            AppEvent::SettingsYamlSaved(result) => {
                self.views.engine.settings_loading = false;
                self.views.engine.settings_saving = false;
                match result {
                    Ok(()) => {
                        self.views.engine.settings_error = None;
                        self.pending_localized_toasts.push(PendingLocalizedToast {
                            level: ToastLevel::Success,
                            notice: LocalizedNotice::OperationSucceeded {
                                op: OperationKind::SaveSettingsYaml,
                                target: None,
                            },
                            toast_key: Some("settings-yaml-saved".to_owned()),
                            replace_toast_key: None,
                            open_tasks_action: false,
                        });
                    }
                    Err(err) => {
                        self.views.engine.settings_error = Some(err.clone());
                        self.pending_failures.push(PendingFailure {
                            op: OperationKind::SaveSettingsYaml,
                            target: Some("settings.yaml".to_owned()),
                            raw_error: err,
                            mirror_used: false,
                            replace_toast_key: None,
                        });
                    }
                }
            }
            AppEvent::HostEngineSummaryLoaded {
                total_memory_bytes,
                wslconfig_summary,
            } => {
                self.views.engine.host_total_memory_bytes = total_memory_bytes;
                self.views.engine.wslconfig_summary = wslconfig_summary;
            }
            AppEvent::DiskUsageLoaded(result) => {
                self.views.disk_usage.loading = false;
                match result {
                    Ok(report) => {
                        self.views.disk_usage.report = Some(report);
                        self.views.disk_usage.error = None;
                    }
                    Err(err) => {
                        self.views.disk_usage.error = Some(err);
                    }
                }
            }
            AppEvent::ReclaimFinished(result) => {
                self.views.disk_usage.loading = false;
                match result {
                    Ok(summary) => {
                        let level = if summary.all_succeeded {
                            ToastLevel::Success
                        } else {
                            ToastLevel::Warning
                        };
                        self.pending_localized_toasts.push(PendingLocalizedToast {
                            level,
                            notice: LocalizedNotice::ReclaimCompleted {
                                with_warnings: !summary.all_succeeded,
                            },
                            toast_key: None,
                            replace_toast_key: None,
                            open_tasks_action: false,
                        });
                    }
                    Err(err) => {
                        self.views.disk_usage.error = Some(err.clone());
                        self.pending_failures.push(PendingFailure {
                            op: OperationKind::ReclaimDiskUsage,
                            target: None,
                            raw_error: err,
                            mirror_used: false,
                            replace_toast_key: None,
                        });
                    }
                }
            }
            AppEvent::ConnectionTestFinished(result) => {
                self.views.settings.testing_connection = false;
                self.views.settings.connection_result = Some(result);
            }
            AppEvent::DiagnosticsExported {
                report,
                saved_path,
                copied,
                error,
            } => {
                self.views.settings.diagnostics_busy = false;
                if let Some(err) = error {
                    self.pending_failures.push(PendingFailure {
                        op: OperationKind::ExportDiagnostics,
                        target: saved_path.map(|p| p.display().to_string()),
                        raw_error: err,
                        mirror_used: false,
                        replace_toast_key: None,
                    });
                } else if copied {
                    self.pending_clipboard_copy = Some(report);
                } else if let Some(path) = saved_path {
                    self.pending_localized_toasts.push(PendingLocalizedToast {
                        level: ToastLevel::Success,
                        notice: LocalizedNotice::DiagnosticsSaved {
                            path: path.display().to_string(),
                        },
                        toast_key: None,
                        replace_toast_key: None,
                        open_tasks_action: false,
                    });
                }
            }
        }
    }
}

impl App for WslcGuiApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        if !self.theme_initialized {
            theme::apply_theme_with_motion(
                ui,
                self.config.theme,
                self.config.compact_density,
                self.animate_theme,
            );
            self.theme_initialized = true;
        }
        if !self.language_initialized {
            i18n::apply_language(ui, self.config.language);
            self.language_initialized = true;
        }

        if ui.window() == mini_panel_window() {
            let snapshot = self.current_snapshot();
            let target = self.mini_panel_target.clone();
            let mut cmds = Vec::new();
            let mut open_full = false;
            render_mini_panel(
                ui,
                &snapshot,
                &target,
                &mut self.mini_panel_confirm_terminate,
                &mut |cmd| cmds.push(cmd),
                &mut || open_full = true,
            );
            for cmd in cmds {
                self.dispatch(cmd);
            }
            if open_full {
                self.mini_panel_confirm_terminate = false;
                self.pending_open_main = true;
                ui.close_window();
            }
            return;
        }

        self.render_main_window(ui);
    }

    fn close_requested(&mut self, window: Window) -> bool {
        if window == mini_panel_window() {
            self.mini_panel_open = false;
            self.mini_panel_confirm_terminate = false;
            return true;
        }

        if window == Window::MAIN {
            self.dispatch(AppCommand::StopContainerLogs);
            if !self.should_hide_to_tray_on_close() {
                self.quitting = true;
            }
        }
        true
    }

    fn update(&mut self, app: &mut AppControl<'_>) {
        if let Some(services) = &self.services {
            services.notifier.set_waker(app.waker());
            if services.quit_requested.swap(false, Ordering::AcqRel) {
                self.quitting = true;
            }
        }

        // Drain worker events.
        let mut drained = Vec::new();
        if let Some(rx) = &self.event_rx {
            while let Ok(event) = rx.try_recv() {
                drained.push(event);
            }
        }
        for event in drained {
            self.handle_app_event(event);
        }

        let snapshot = self.current_snapshot();

        let tray_actions = if let Some(tray) = &self.tray {
            tray.update_state(&snapshot);
            tray.poll_actions()
        } else {
            Vec::new()
        };
        for action in tray_actions {
            self.handle_tray_action(action, &snapshot);
        }

        if self.second_instance_wake.swap(false, Ordering::AcqRel) {
            self.pending_open_main = true;
        }

        if self.pending_toggle_mini_panel {
            self.pending_toggle_mini_panel = false;
            let mini = mini_panel_window();
            if app.windows().contains(&mini) {
                app.close_window(mini);
                self.mini_panel_open = false;
                self.mini_panel_confirm_terminate = false;
            } else {
                let (light, dark) = theme::build_themes(self.config.compact_density);
                app.open_window(
                    mini,
                    mini_panel_options()
                        .appearance(theme::theme_mode_to_appearance(self.config.theme))
                        .themes(light, dark),
                );
                self.mini_panel_open = true;
            }
        }

        if self.pending_open_main {
            self.pending_open_main = false;
            if app.windows().contains(&Window::MAIN) {
                app.focus_window(Window::MAIN);
            } else {
                app.open_window(Window::MAIN, main_window_options(&self.config));
            }
        }

        let mini = mini_panel_window();
        let main_vis =
            app.is_window_visible(Window::MAIN) && !app.is_window_minimized(Window::MAIN);
        let mini_vis = app.is_window_visible(mini) && !app.is_window_minimized(mini);
        let visible = main_vis || mini_vis;
        if self.last_reported_visible != Some(visible) {
            self.last_reported_visible = Some(visible);
            if let Some(services) = &self.services {
                services.monitor.set_ui_visible(visible);
            }
        }

        if self.quitting {
            app.quit();
        }
    }
}

fn execute_test_command(
    driver: Arc<dyn WslcDriver>,
    rt: &tokio::runtime::Handle,
    views: &mut ViewsState,
    cmd: AppCommand,
) {
    rt.block_on(async move {
        match cmd {
            AppCommand::StartContainer(key) => {
                let _ = driver.container_start(&key.session, &key.id).await;
            }
            AppCommand::StopContainer(key) => {
                let _ = driver.container_stop(&key.session, &key.id, None).await;
            }
            AppCommand::RestartContainer(key) => {
                let _ = driver.container_restart(&key.session, &key.id, None).await;
            }
            AppCommand::KillContainer(key) => {
                let _ = driver.container_kill(&key.session, &key.id, None).await;
            }
            AppCommand::RemoveContainer { key, force } => {
                let _ = driver
                    .container_remove(&key.session, &key.id, force, false)
                    .await;
            }
            AppCommand::RunContainer {
                session, options, ..
            } => {
                let _ = driver.container_run(&session, &options).await;
            }
            AppCommand::FetchContainerInspect(key) => {
                let res = driver
                    .container_inspect(&key.session, &key.id)
                    .await
                    .map_err(|e| e.to_string());
                views.apply_container_inspect(&key, res);
            }
            AppCommand::FetchContainerDiff(key) => {
                let res = driver
                    .container_diff(&key.session, &key.id)
                    .await
                    .map_err(|e| e.to_string());
                views.apply_container_diff(&key, res);
            }
            AppCommand::RemoveVolume { key, force, .. } => {
                let _ = driver.volume_remove(&key.session, &key.id, force).await;
            }
            AppCommand::CreateVolume { session, options } => {
                let _ = driver.volume_create(&session, &options).await;
            }
            AppCommand::CreateNetwork { session, options } => {
                let _ = driver.network_create(&session, &options).await;
            }
            AppCommand::RemoveNetwork(key) => {
                let _ = driver.network_remove(&key.session, &key.id).await;
            }
            AppCommand::ConnectNetwork { session, options } => {
                let _ = driver.network_connect(&session, &options).await;
            }
            AppCommand::DisconnectNetwork {
                session,
                network,
                container,
            } => {
                let _ = driver
                    .network_disconnect(&session, &network, &container)
                    .await;
            }
            AppCommand::PullImage {
                task_id,
                session,
                options,
                ..
            } => match driver.image_pull_stream(&session, &options).await {
                Ok(mut stream) => {
                    while let Some(chunk) = stream.next_chunk().await {
                        if let Some(id) = task_id {
                            views.tasks.apply_output(
                                id,
                                chunk.channel,
                                &chunk.text,
                                chunk.carriage_return,
                            );
                        }
                    }
                    if let Some(id) = task_id {
                        let outcome = match stream.finish().await {
                            Ok(_) => TaskOutcome::Succeeded,
                            Err(err) => TaskOutcome::Failed(err.to_string()),
                        };
                        views.tasks.finish_task(id, outcome);
                    }
                }
                Err(err) => {
                    if let Some(id) = task_id {
                        views
                            .tasks
                            .finish_task(id, TaskOutcome::Failed(err.to_string()));
                    }
                }
            },
            AppCommand::CancelTask { task_id } => {
                views.tasks.finish_task(task_id, TaskOutcome::Cancelled);
            }
            AppCommand::RemoveImage {
                key,
                force,
                no_prune,
            } => {
                let _ = driver
                    .image_remove(&key.session, &key.id, force, no_prune)
                    .await;
            }
            AppCommand::StartSession(target) => {
                let _ = driver.session_start(&target).await;
                views.engine.starting_sessions.remove(&target);
            }
            AppCommand::TerminateSession(target) => {
                let _ = driver.session_terminate(&target).await;
                views.engine.terminating_sessions.remove(&target);
            }
            AppCommand::ShutdownAllWsl => {
                let _ = driver.wsl_shutdown_all().await;
                views.engine.starting_sessions.clear();
                views.engine.terminating_sessions.clear();
            }
            AppCommand::RegistryLogin {
                session,
                server,
                username,
                password,
            } => {
                if let Some(secret) = password.take() {
                    let _ = driver
                        .login_stdin(
                            &session,
                            wslc_driver::RegistryCredentials {
                                server,
                                username,
                                password: secret,
                            },
                        )
                        .await;
                }
            }
            AppCommand::RegistryLogout { session, server } => {
                let _ = driver.logout(&session, server.as_deref()).await;
            }
            AppCommand::AnalyzeDiskUsage { sessions } => {
                let res = DiskUsageAnalyzer::new()
                    .analyze(&*driver, &sessions)
                    .await
                    .map_err(|e| e.to_string());
                views.disk_usage.loading = false;
                match res {
                    Ok(report) => {
                        views.disk_usage.report = Some(report);
                        views.disk_usage.error = None;
                    }
                    Err(err) => {
                        views.disk_usage.error = Some(err);
                    }
                }
            }
            _ => {}
        }
    });
}

fn format_localized_notice(notice: &LocalizedNotice) -> (String, Option<String>) {
    match notice {
        LocalizedNotice::OperationSucceeded { op, target } => (
            cpui::t!(op.completed_title_key()).to_string(),
            target.clone().filter(|s| !s.trim().is_empty()),
        ),
        LocalizedNotice::OperationStarted { op, target } => {
            let key = match op {
                OperationKind::PullImage => "toast-start-pull-image",
                OperationKind::BuildImage => "toast-start-build-image",
                OperationKind::PushImage => "toast-start-push-image",
                OperationKind::SaveImage => "toast-start-save-image",
                OperationKind::LoadImage => "toast-start-load-image",
                OperationKind::ImportImage => "toast-start-import-image",
                OperationKind::RunContainer => "toast-start-run-container",
                OperationKind::RegistryLogin => "toast-start-registry-login",
                OperationKind::RegistryLogout => "toast-start-registry-logout",
                _ => "toast-start-generic",
            };
            (
                cpui::t!(key).to_string(),
                target.clone().filter(|s| !s.trim().is_empty()),
            )
        }
        LocalizedNotice::ConfigSaved => (cpui::t!("toast-settings-saved").to_string(), None),
        LocalizedNotice::MirrorSaved { mirror } => match mirror {
            Some(m) if !m.trim().is_empty() => (
                cpui::t!("toast-mirror-saved", mirror = m.as_str()).to_string(),
                None,
            ),
            _ => (cpui::t!("toast-mirror-cleared").to_string(), None),
        },
        LocalizedNotice::WslcPathSaved => (cpui::t!("toast-wslc-path-saved").to_string(), None),
        LocalizedNotice::RemoteDistroSaved => {
            (cpui::t!("toast-remote-distro-saved").to_string(), None)
        }
        LocalizedNotice::Refreshed => (cpui::t!("toast-refreshed").to_string(), None),
        LocalizedNotice::RegistryAlreadySignedOut { host } => (
            cpui::t!("toast-registry-already-signed-out", host = host.as_str()).to_string(),
            None,
        ),
        LocalizedNotice::ReclaimCompleted { with_warnings } => {
            if *with_warnings {
                (cpui::t!("toast-reclaim-warnings").to_string(), None)
            } else {
                (cpui::t!("toast-done-reclaim-disk").to_string(), None)
            }
        }
        LocalizedNotice::DiagnosticsSaved { path } => (
            cpui::t!("toast-diagnostics-saved", path = path.as_str()).to_string(),
            None,
        ),
        LocalizedNotice::PullCancelled { image } => (
            cpui::t!("toast-pull-cancelled").to_string(),
            Some(image.clone()).filter(|s| !s.trim().is_empty()),
        ),
    }
}
