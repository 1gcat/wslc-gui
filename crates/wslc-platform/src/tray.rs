use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock, Weak, mpsc};

use muda::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use parking_lot::Mutex;
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use wslc_core::{AppSnapshot, EngineHealth, ThemeMode, UiNotifier};
use wslc_driver::ResourceKey;

use crate::error::PlatformError;
use crate::tray_theme::TrayThemeState;

const TRAY_ICON_SIZE: u32 = 32;
const TRAY_ICON_BYTES: usize = (TRAY_ICON_SIZE * TRAY_ICON_SIZE * 4) as usize;
const MAX_MENU_CONTAINERS: usize = 24;

const TRAY_RGBA_HEALTHY: &[u8] = include_bytes!("../../../assets/generated/tray-healthy.rgba");
const TRAY_RGBA_ATTENTION: &[u8] = include_bytes!("../../../assets/generated/tray-attention.rgba");
const TRAY_RGBA_ERROR: &[u8] = include_bytes!("../../../assets/generated/tray-error.rgba");
const TRAY_RGBA_IDLE: &[u8] = include_bytes!("../../../assets/generated/tray-idle.rgba");

const _: () = assert!(TRAY_RGBA_HEALTHY.len() == TRAY_ICON_BYTES);
const _: () = assert!(TRAY_RGBA_ATTENTION.len() == TRAY_ICON_BYTES);
const _: () = assert!(TRAY_RGBA_ERROR.len() == TRAY_ICON_BYTES);
const _: () = assert!(TRAY_RGBA_IDLE.len() == TRAY_ICON_BYTES);

/// Returns the embedded 32x32 raw RGBA icon buffer corresponding to `health`.
#[must_use]
pub const fn tray_icon_rgba_for_health(health: EngineHealth) -> &'static [u8] {
    match health {
        EngineHealth::Running => TRAY_RGBA_HEALTHY,
        EngineHealth::Degraded => TRAY_RGBA_ATTENTION,
        EngineHealth::Unreachable => TRAY_RGBA_ERROR,
        EngineHealth::Idle => TRAY_RGBA_IDLE,
    }
}

/// Actions emitted by the notification-area tray icon and its context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayAction {
    ToggleMiniPanel,
    OpenMainWindow,
    QuickContainerToggle(ResourceKey),
    /// Emitted after the tray atomically flips the shared mute flag; carries the
    /// already-applied new `muted` state so callers persist it directly instead
    /// of inverting `TrayController::is_muted()`.
    ToggleMuteNotifications(bool),
    CheckForUpdates,
    Quit,
}

/// Localized labels rendered in the native tray context menu and tooltip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayLabels {
    pub open_app: String,
    pub status_running: String,
    pub status_idle: String,
    pub status_error: String,
    pub mute_notifications: String,
    pub check_for_updates: String,
    pub update_available_fmt: String,
    pub quit: String,
    pub start_action: String,
    pub stop_action: String,
    pub no_containers: String,
}

impl TrayLabels {
    /// Built-in English (`en-US`) tray labels.
    #[must_use]
    pub fn en_us() -> Self {
        Self {
            open_app: "Open wslc-gui".to_owned(),
            status_running: "Running ({running}/{total})".to_owned(),
            status_idle: "Idle".to_owned(),
            status_error: "Engine unreachable".to_owned(),
            mute_notifications: "Mute notifications".to_owned(),
            check_for_updates: "Check for updates".to_owned(),
            update_available_fmt: "Update available (v{version})".to_owned(),
            quit: "Quit".to_owned(),
            start_action: "Start".to_owned(),
            stop_action: "Stop".to_owned(),
            no_containers: "No containers".to_owned(),
        }
    }

    /// Built-in Simplified Chinese (`zh-CN`) tray labels.
    #[must_use]
    pub fn zh_cn() -> Self {
        Self {
            open_app: "打开 wslc-gui".to_owned(),
            status_running: "运行中 ({running}/{total})".to_owned(),
            status_idle: "空闲".to_owned(),
            status_error: "引擎不可达".to_owned(),
            mute_notifications: "静音通知".to_owned(),
            check_for_updates: "检查更新".to_owned(),
            update_available_fmt: "发现新版本 v{version}".to_owned(),
            quit: "退出".to_owned(),
            start_action: "启动".to_owned(),
            stop_action: "停止".to_owned(),
            no_containers: "暂无容器".to_owned(),
        }
    }

    /// Formats the update menu item label, falling back to [`Self::check_for_updates`]
    /// when `version` is `None` or blank.
    #[must_use]
    pub fn format_update_item(&self, version: Option<&str>) -> String {
        match version
            .map(str::trim)
            .map(|v| v.trim_start_matches(['v', 'V']))
            .filter(|v| !v.is_empty())
        {
            Some(ver) => self.update_available_fmt.replace("{version}", ver),
            None => self.check_for_updates.clone(),
        }
    }

    /// Formats the status summary line shown in the tray menu and tooltip.
    #[must_use]
    pub fn format_status_line(&self, health: EngineHealth, running: usize, total: usize) -> String {
        match health {
            EngineHealth::Running => self
                .status_running
                .replace("{running}", &running.to_string())
                .replace("{total}", &total.to_string()),
            EngineHealth::Degraded => format!("{} ({running}/{total})", self.status_error),
            EngineHealth::Unreachable => self.status_error.clone(),
            EngineHealth::Idle => self.status_idle.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TrayContainerEntry {
    key: ResourceKey,
    display_name: String,
    running: bool,
    show_session: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TrayViewState {
    labels: TrayLabels,
    health: EngineHealth,
    running_count: usize,
    total_count: usize,
    containers: Vec<TrayContainerEntry>,
    update_version: Option<String>,
}

struct TraySharedState {
    view: Mutex<TrayViewState>,
    menu_actions: Mutex<HashMap<String, TrayAction>>,
    next_menu_gen: AtomicU64,
    muted: Arc<AtomicBool>,
    mini_panel_enabled: AtomicBool,
    theme_state: Arc<TrayThemeState>,
    dirty: AtomicBool,
    action_tx: StdMutex<mpsc::Sender<TrayAction>>,
    notifier: Arc<dyn UiNotifier>,
}

impl TraySharedState {
    fn next_menu_generation(&self) -> u64 {
        self.next_menu_gen.fetch_add(1, Ordering::Relaxed)
    }

    fn handle_menu_event(&self, menu_id: &str) {
        let action = self.menu_actions.lock().get(menu_id).cloned();
        if let Some(action) = action {
            let resolved = match action {
                TrayAction::ToggleMuteNotifications(_) => {
                    let new_muted = !self.muted.fetch_xor(true, Ordering::AcqRel);
                    self.dirty.store(true, Ordering::Release);
                    TrayAction::ToggleMuteNotifications(new_muted)
                }
                other => other,
            };
            self.emit_action(resolved);
        }
    }

    fn emit_action(&self, action: TrayAction) {
        if let Ok(tx) = self.action_tx.lock() {
            let _ = tx.send(action);
        }
        self.notifier.wake();
    }
}

static GLOBAL_HANDLERS_INSTALLED: OnceLock<()> = OnceLock::new();
static ACTIVE_TRAY: OnceLock<Mutex<Option<Weak<TraySharedState>>>> = OnceLock::new();

fn active_tray_slot() -> &'static Mutex<Option<Weak<TraySharedState>>> {
    ACTIVE_TRAY.get_or_init(|| Mutex::new(None))
}

fn install_global_handlers_once() {
    GLOBAL_HANDLERS_INSTALLED.get_or_init(|| {
        TrayIconEvent::set_event_handler(Some(|event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let shared = active_tray_slot().lock().as_ref().and_then(Weak::upgrade);
                if let Some(shared) = shared {
                    let action = if shared.mini_panel_enabled.load(Ordering::Acquire) {
                        TrayAction::ToggleMiniPanel
                    } else {
                        TrayAction::OpenMainWindow
                    };
                    shared.emit_action(action);
                }
            }
        }));

        MenuEvent::set_event_handler(Some(Arc::new(|event| {
            let shared = active_tray_slot().lock().as_ref().and_then(Weak::upgrade);
            if let Some(shared) = shared {
                shared.handle_menu_event(event.id().0.as_str());
            }
        })));
    });
}

/// Thread-safe handle for updating tray state from background services such as
/// [`wslc_core::UpdateManager`]. Changes apply on the UI thread when
/// [`TrayController::poll_actions`] runs.
#[derive(Clone)]
pub struct TrayHandle {
    shared: Arc<TraySharedState>,
}

impl TrayHandle {
    /// Schedules an update to the tray's "Check for updates" / "Update available" label.
    pub fn set_update_available(&self, version: Option<&str>) {
        let normalized = version
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToOwned::to_owned);
        let mut view = self.shared.view.lock();
        if view.update_version != normalized {
            view.update_version = normalized;
            drop(view);
            self.shared.dirty.store(true, Ordering::Release);
            self.shared.notifier.wake();
        }
    }

    /// Updates the mute toggle state reflected in the tray context menu.
    pub fn set_muted(&self, muted: bool) {
        let prev = self.shared.muted.swap(muted, Ordering::AcqRel);
        if prev != muted {
            self.shared.dirty.store(true, Ordering::Release);
            self.shared.notifier.wake();
        }
    }

    /// Returns whether notifications are currently muted via the tray toggle.
    #[must_use]
    pub fn is_muted(&self) -> bool {
        self.shared.muted.load(Ordering::Acquire)
    }

    /// Schedules a native tray context menu theme update on the UI thread.
    pub fn set_theme(&self, theme: ThemeMode) {
        if self.shared.theme_state.set_theme(theme) {
            self.shared.dirty.store(true, Ordering::Release);
            self.shared.notifier.wake();
        }
    }
}

/// Notification-area tray icon controller owned by the UI thread.
///
/// `tray_icon::TrayIcon` is `!Send`/`!Sync` on Windows; background threads should
/// hold a cloned [`TrayHandle`] instead.
pub struct TrayController {
    // Dropped BEFORE `icon` so the Win32 subclass detaches while `icon`'s HWND is still valid.
    #[cfg(windows)]
    _theme_hook: Option<crate::tray_theme::TrayThemeSubclass>,
    icon: TrayIcon,
    shared: Arc<TraySharedState>,
    action_rx: mpsc::Receiver<TrayAction>,
    last_applied_health: Mutex<EngineHealth>,
}

impl TrayController {
    /// Creates the native tray icon using embedded 32x32 RGBA buffers and wires
    /// left-click / menu events and native menu theme synchronization to `notifier`.
    pub fn new(
        labels: TrayLabels,
        notifier: Arc<dyn UiNotifier>,
        mini_panel_enabled: bool,
        muted: Arc<AtomicBool>,
        theme: ThemeMode,
    ) -> Result<Self, PlatformError> {
        let (action_tx, action_rx) = mpsc::channel();
        let initial_view = TrayViewState {
            labels,
            health: EngineHealth::Idle,
            running_count: 0,
            total_count: 0,
            containers: Vec::new(),
            update_version: None,
        };
        let next_menu_gen = AtomicU64::new(1);
        let initial_gen = next_menu_gen.fetch_add(1, Ordering::Relaxed);
        let theme_state = Arc::new(TrayThemeState::new(theme));
        // Configure process-level dark menu mode BEFORE creating the initial popup menu.
        theme_state.sync_for_hwnd(None, true);

        let (menu, menu_actions, tooltip) =
            build_tray_menu(&initial_view, muted.load(Ordering::Acquire), initial_gen)?;

        let shared = Arc::new(TraySharedState {
            view: Mutex::new(initial_view),
            menu_actions: Mutex::new(menu_actions),
            next_menu_gen,
            muted,
            mini_panel_enabled: AtomicBool::new(mini_panel_enabled),
            theme_state: Arc::clone(&theme_state),
            dirty: AtomicBool::new(false),
            action_tx: StdMutex::new(action_tx),
            notifier,
        });

        let rgba_icon = load_icon_for_health(EngineHealth::Idle)?;
        let icon = TrayIconBuilder::new()
            .with_icon(rgba_icon)
            .with_tooltip(tooltip)
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_menu_on_right_click(true)
            .build()
            .map_err(|err| PlatformError::Tray(err.to_string()))?;

        #[cfg(windows)]
        let theme_hook = {
            let hwnd = icon.window_handle();
            theme_state.sync_for_hwnd(Some(hwnd as isize), true);
            crate::tray_theme::TrayThemeSubclass::attach(hwnd, Arc::clone(&theme_state))
        };

        install_global_handlers_once();
        *active_tray_slot().lock() = Some(Arc::downgrade(&shared));

        Ok(Self {
            #[cfg(windows)]
            _theme_hook: theme_hook,
            icon,
            shared,
            action_rx,
            last_applied_health: Mutex::new(EngineHealth::Idle),
        })
    }

    /// Updates the native tray context menu theme immediately (`System` / `Light` / `Dark`).
    pub fn set_theme(&self, theme: ThemeMode) {
        let changed = self.shared.theme_state.set_theme(theme);
        if changed {
            self.sync_theme(true);
            self.shared.dirty.store(true, Ordering::Release);
            self.sync_if_dirty();
        }
    }

    /// Returns the currently configured tray menu [`ThemeMode`].
    #[must_use]
    pub fn theme(&self) -> ThemeMode {
        self.shared.theme_state.theme()
    }

    fn sync_theme(&self, force: bool) {
        #[cfg(windows)]
        {
            let hwnd = self.icon.window_handle() as isize;
            self.shared.theme_state.sync_for_hwnd(Some(hwnd), force);
        }
        #[cfg(not(windows))]
        {
            let _ = force;
        }
    }

    /// Returns a `Send + Sync` handle for background update notifications.
    #[must_use]
    pub fn handle(&self) -> TrayHandle {
        TrayHandle {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Enables or disables toggling the Mini Panel on left-click.
    pub fn set_mini_panel_enabled(&self, enabled: bool) {
        self.shared
            .mini_panel_enabled
            .store(enabled, Ordering::Release);
    }

    /// Updates the mute toggle state and refreshes the context menu immediately.
    pub fn set_muted(&self, muted: bool) {
        let prev = self.shared.muted.swap(muted, Ordering::AcqRel);
        if prev != muted {
            self.shared.dirty.store(true, Ordering::Release);
            self.sync_if_dirty();
        }
    }

    /// Returns whether notifications are currently muted.
    #[must_use]
    pub fn is_muted(&self) -> bool {
        self.shared.muted.load(Ordering::Acquire)
    }

    /// Updates the tray icon, status summary, and quick container items from `snapshot`.
    pub fn update_state(&self, snapshot: &AppSnapshot) {
        let total_count = snapshot.containers.len();
        let running_count = snapshot
            .containers
            .values()
            .filter(|c| c.state.is_running())
            .count();

        let show_session = {
            let mut first = None;
            let mut multi = false;
            for key in snapshot.containers.keys() {
                match first {
                    None => first = Some(&key.session),
                    Some(seen) if seen != &key.session => {
                        multi = true;
                        break;
                    }
                    Some(_) => {}
                }
            }
            multi
        };

        let containers: Vec<TrayContainerEntry> = snapshot
            .containers
            .iter()
            .take(MAX_MENU_CONTAINERS)
            .map(|(key, summary)| {
                let raw_name = if summary.name.trim().is_empty() {
                    summary.id.chars().take(12).collect()
                } else {
                    summary.name.clone()
                };
                TrayContainerEntry {
                    key: key.clone(),
                    display_name: raw_name,
                    running: summary.state.is_running(),
                    show_session,
                }
            })
            .collect();

        let changed = {
            let mut view = self.shared.view.lock();
            if view.health == snapshot.engine_health
                && view.running_count == running_count
                && view.total_count == total_count
                && view.containers == containers
            {
                false
            } else {
                view.health = snapshot.engine_health;
                view.running_count = running_count;
                view.total_count = total_count;
                view.containers = containers;
                true
            }
        };

        if changed {
            self.shared.dirty.store(true, Ordering::Release);
            self.sync_if_dirty();
        }
    }

    /// Updates localized tray labels immediately (e.g., after a runtime language switch).
    pub fn update_labels(&self, labels: TrayLabels) {
        let changed = {
            let mut view = self.shared.view.lock();
            if view.labels == labels {
                false
            } else {
                view.labels = labels;
                true
            }
        };
        if changed {
            self.shared.dirty.store(true, Ordering::Release);
            self.sync_if_dirty();
        }
    }

    /// Updates the menu item showing whether an app update is available.
    pub fn set_update_available(&self, version: Option<&str>) {
        self.handle().set_update_available(version);
        self.sync_if_dirty();
    }

    /// Applies any pending background updates and drains all queued tray actions.
    #[must_use]
    pub fn poll_actions(&self) -> Vec<TrayAction> {
        self.sync_theme(false);
        self.sync_if_dirty();
        let mut actions = Vec::new();
        while let Ok(action) = self.action_rx.try_recv() {
            actions.push(action);
        }
        actions
    }

    fn sync_if_dirty(&self) {
        if !self.shared.dirty.swap(false, Ordering::AcqRel) {
            return;
        }
        let view = self.shared.view.lock().clone();
        let muted = self.shared.muted.load(Ordering::Acquire);
        let generation = self.shared.next_menu_generation();

        match build_tray_menu(&view, muted, generation) {
            Ok((menu, menu_actions, tooltip)) => {
                *self.shared.menu_actions.lock() = menu_actions;
                self.icon.set_menu(Some(Box::new(menu)));
                if let Err(err) = self.icon.set_tooltip(Some(tooltip)) {
                    tracing::warn!(error = %err, "failed to update tray tooltip");
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "failed to rebuild tray context menu");
            }
        }

        let mut last_health = self.last_applied_health.lock();
        if *last_health != view.health {
            match load_icon_for_health(view.health) {
                Ok(new_icon) => {
                    if let Err(err) = self.icon.set_icon(Some(new_icon)) {
                        tracing::warn!(error = %err, "failed to update tray icon");
                    } else {
                        *last_health = view.health;
                    }
                }
                Err(err) => {
                    tracing::warn!(error = %err, "failed to load embedded tray icon");
                }
            }
        }
    }
}

impl Drop for TrayController {
    fn drop(&mut self) {
        let mut slot = active_tray_slot().lock();
        if let Some(existing) = slot.as_ref()
            && Weak::ptr_eq(existing, &Arc::downgrade(&self.shared))
        {
            *slot = None;
        }
    }
}

fn load_icon_for_health(health: EngineHealth) -> Result<Icon, PlatformError> {
    let bytes = tray_icon_rgba_for_health(health);
    Icon::from_rgba(bytes.to_vec(), TRAY_ICON_SIZE, TRAY_ICON_SIZE)
        .map_err(|err| PlatformError::Tray(err.to_string()))
}

fn build_tray_menu(
    view: &TrayViewState,
    muted: bool,
    generation: u64,
) -> Result<(Menu, HashMap<String, TrayAction>, String), PlatformError> {
    let menu = Menu::new();
    let mut actions = HashMap::new();

    let open_item = MenuItem::with_id("wslc.open", &view.labels.open_app, true, None);
    actions.insert(open_item.id().0.clone(), TrayAction::OpenMainWindow);
    menu.append(&open_item)
        .map_err(|err| PlatformError::Tray(err.to_string()))?;

    menu.append(&PredefinedMenuItem::separator())
        .map_err(|err| PlatformError::Tray(err.to_string()))?;

    let status_text =
        view.labels
            .format_status_line(view.health, view.running_count, view.total_count);
    let status_item = MenuItem::with_id("wslc.status", &status_text, false, None);
    menu.append(&status_item)
        .map_err(|err| PlatformError::Tray(err.to_string()))?;

    if view.containers.is_empty() {
        let empty_item = MenuItem::with_id("wslc.empty", &view.labels.no_containers, false, None);
        menu.append(&empty_item)
            .map_err(|err| PlatformError::Tray(err.to_string()))?;
    } else {
        for (idx, container) in view.containers.iter().enumerate() {
            let escaped_name = container.display_name.replace('&', "&&");
            let label = if container.show_session {
                let escaped_session = container.key.session.display_name().replace('&', "&&");
                format!("{escaped_name} [{escaped_session}]")
            } else {
                escaped_name
            };
            let state_prefix = if container.running { "●" } else { "○" };
            let submenu = Submenu::new(format!("{state_prefix} {label}"), true);
            let toggle_text = if container.running {
                &view.labels.stop_action
            } else {
                &view.labels.start_action
            };
            let item = MenuItem::with_id(
                format!("wslc.container.{generation}.{idx}"),
                toggle_text,
                true,
                None,
            );
            actions.insert(
                item.id().0.clone(),
                TrayAction::QuickContainerToggle(container.key.clone()),
            );
            submenu
                .append(&item)
                .map_err(|err| PlatformError::Tray(err.to_string()))?;
            menu.append(&submenu)
                .map_err(|err| PlatformError::Tray(err.to_string()))?;
        }
    }

    menu.append(&PredefinedMenuItem::separator())
        .map_err(|err| PlatformError::Tray(err.to_string()))?;

    let mute_item = CheckMenuItem::with_id(
        "wslc.mute",
        &view.labels.mute_notifications,
        true,
        muted,
        None,
    );
    // Placeholder boolean is replaced by the atomically toggled state in `handle_menu_event`.
    actions.insert(
        mute_item.id().0.clone(),
        TrayAction::ToggleMuteNotifications(false),
    );
    menu.append(&mute_item)
        .map_err(|err| PlatformError::Tray(err.to_string()))?;

    let update_label = view
        .labels
        .format_update_item(view.update_version.as_deref());
    let update_item = MenuItem::with_id("wslc.update", update_label, true, None);
    actions.insert(update_item.id().0.clone(), TrayAction::CheckForUpdates);
    menu.append(&update_item)
        .map_err(|err| PlatformError::Tray(err.to_string()))?;

    menu.append(&PredefinedMenuItem::separator())
        .map_err(|err| PlatformError::Tray(err.to_string()))?;

    let quit_item = MenuItem::with_id("wslc.quit", &view.labels.quit, true, None);
    actions.insert(quit_item.id().0.clone(), TrayAction::Quit);
    menu.append(&quit_item)
        .map_err(|err| PlatformError::Tray(err.to_string()))?;

    let tooltip = format!("wslc-gui — {status_text}");
    Ok((menu, actions, tooltip))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use wslc_driver::SessionTarget;

    use super::*;

    struct CountingNotifier {
        wakes: AtomicUsize,
    }

    impl CountingNotifier {
        fn new() -> Self {
            Self {
                wakes: AtomicUsize::new(0),
            }
        }

        fn count(&self) -> usize {
            self.wakes.load(Ordering::SeqCst)
        }
    }

    impl UiNotifier for CountingNotifier {
        fn wake(&self) {
            self.wakes.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn make_shared(
        menu_actions: HashMap<String, TrayAction>,
        muted: Arc<AtomicBool>,
    ) -> (
        Arc<TraySharedState>,
        mpsc::Receiver<TrayAction>,
        Arc<CountingNotifier>,
    ) {
        let (tx, rx) = mpsc::channel();
        let notifier = Arc::new(CountingNotifier::new());
        let shared = Arc::new(TraySharedState {
            view: Mutex::new(TrayViewState {
                labels: TrayLabels::en_us(),
                health: EngineHealth::Idle,
                running_count: 0,
                total_count: 0,
                containers: Vec::new(),
                update_version: None,
            }),
            menu_actions: Mutex::new(menu_actions),
            next_menu_gen: AtomicU64::new(1),
            muted,
            mini_panel_enabled: AtomicBool::new(true),
            theme_state: Arc::new(TrayThemeState::new(ThemeMode::System)),
            dirty: AtomicBool::new(false),
            action_tx: StdMutex::new(tx),
            notifier: Arc::clone(&notifier) as Arc<dyn UiNotifier>,
        });
        (shared, rx, notifier)
    }

    #[test]
    fn mute_toggle_atomically_flips_and_emits_new_state() {
        let muted = Arc::new(AtomicBool::new(false));
        let mut actions = HashMap::new();
        actions.insert(
            "wslc.mute".to_owned(),
            TrayAction::ToggleMuteNotifications(false),
        );
        let (shared, rx, notifier) = make_shared(actions, Arc::clone(&muted));

        shared.handle_menu_event("wslc.mute");
        assert!(muted.load(Ordering::Acquire));
        assert!(shared.dirty.load(Ordering::Acquire));
        assert_eq!(
            rx.try_recv().unwrap(),
            TrayAction::ToggleMuteNotifications(true)
        );
        assert_eq!(notifier.count(), 1);

        // Simulate a concurrent external update (e.g. `TrayHandle::set_muted` / `WindowsToast::set_muted`).
        muted.store(false, Ordering::Release);
        shared.dirty.store(false, Ordering::Release);

        shared.handle_menu_event("wslc.mute");
        assert!(muted.load(Ordering::Acquire));
        assert!(shared.dirty.load(Ordering::Acquire));
        assert_eq!(
            rx.try_recv().unwrap(),
            TrayAction::ToggleMuteNotifications(true)
        );
        assert_eq!(notifier.count(), 2);

        shared.handle_menu_event("wslc.mute");
        assert!(!muted.load(Ordering::Acquire));
        assert_eq!(
            rx.try_recv().unwrap(),
            TrayAction::ToggleMuteNotifications(false)
        );
        assert_eq!(notifier.count(), 3);
    }

    #[test]
    fn menu_generation_ids_prevent_stale_container_clicks() {
        let key_a = ResourceKey::new(SessionTarget::Default, "cid-a");
        let key_b = ResourceKey::new(SessionTarget::Default, "cid-b");

        let view_gen1 = TrayViewState {
            labels: TrayLabels::en_us(),
            health: EngineHealth::Running,
            running_count: 1,
            total_count: 1,
            containers: vec![TrayContainerEntry {
                key: key_a.clone(),
                display_name: "web-a".to_owned(),
                running: true,
                show_session: false,
            }],
            update_version: None,
        };
        let (_menu1, actions_gen1, _) =
            build_tray_menu(&view_gen1, false, 1).expect("gen 1 menu build");
        assert_eq!(
            actions_gen1.get("wslc.container.1.0"),
            Some(&TrayAction::QuickContainerToggle(key_a))
        );

        let view_gen2 = TrayViewState {
            labels: TrayLabels::en_us(),
            health: EngineHealth::Running,
            running_count: 1,
            total_count: 1,
            containers: vec![TrayContainerEntry {
                key: key_b.clone(),
                display_name: "web-b".to_owned(),
                running: true,
                show_session: false,
            }],
            update_version: None,
        };
        let (_menu2, actions_gen2, _) =
            build_tray_menu(&view_gen2, false, 2).expect("gen 2 menu build");
        assert!(!actions_gen2.contains_key("wslc.container.1.0"));
        assert_eq!(
            actions_gen2.get("wslc.container.2.0"),
            Some(&TrayAction::QuickContainerToggle(key_b.clone()))
        );

        let (shared, rx, notifier) = make_shared(actions_gen2, Arc::new(AtomicBool::new(false)));
        shared.handle_menu_event("wslc.container.1.0");
        assert!(rx.try_recv().is_err(), "stale gen 1 click must be ignored");
        assert_eq!(notifier.count(), 0);

        shared.handle_menu_event("wslc.container.2.0");
        assert_eq!(
            rx.try_recv().unwrap(),
            TrayAction::QuickContainerToggle(key_b)
        );
        assert_eq!(notifier.count(), 1);
    }

    #[test]
    fn tray_handle_set_muted_marks_dirty_and_wakes_notifier() {
        let muted = Arc::new(AtomicBool::new(false));
        let (shared, _rx, notifier) = make_shared(HashMap::new(), Arc::clone(&muted));
        let handle = TrayHandle {
            shared: Arc::clone(&shared),
        };

        assert!(!handle.is_muted());
        assert!(!shared.dirty.load(Ordering::Acquire));

        handle.set_muted(true);
        assert!(handle.is_muted());
        assert!(muted.load(Ordering::Acquire));
        assert!(shared.dirty.load(Ordering::Acquire));
        assert_eq!(notifier.count(), 1);

        // Idempotent call with identical value does not mark dirty again.
        shared.dirty.store(false, Ordering::Release);
        handle.set_muted(true);
        assert!(!shared.dirty.load(Ordering::Acquire));
        assert_eq!(notifier.count(), 1);

        handle.set_muted(false);
        assert!(!handle.is_muted());
        assert!(shared.dirty.load(Ordering::Acquire));
        assert_eq!(notifier.count(), 2);
    }

    #[test]
    fn tray_handle_set_theme_marks_dirty_and_wakes_notifier() {
        let muted = Arc::new(AtomicBool::new(false));
        let (shared, _rx, notifier) = make_shared(HashMap::new(), muted);
        let handle = TrayHandle {
            shared: Arc::clone(&shared),
        };

        assert_eq!(shared.theme_state.theme(), ThemeMode::System);
        assert!(!shared.dirty.load(Ordering::Acquire));

        handle.set_theme(ThemeMode::Dark);
        assert_eq!(shared.theme_state.theme(), ThemeMode::Dark);
        assert!(shared.dirty.load(Ordering::Acquire));
        assert_eq!(notifier.count(), 1);

        // Idempotent call with identical theme does not mark dirty again.
        shared.dirty.store(false, Ordering::Release);
        handle.set_theme(ThemeMode::Dark);
        assert!(!shared.dirty.load(Ordering::Acquire));
        assert_eq!(notifier.count(), 1);

        handle.set_theme(ThemeMode::Light);
        assert_eq!(shared.theme_state.theme(), ThemeMode::Light);
        assert!(shared.dirty.load(Ordering::Acquire));
        assert_eq!(notifier.count(), 2);
    }
}
