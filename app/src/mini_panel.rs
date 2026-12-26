use std::sync::Arc;

use cpui::{App, IconName, Options, Ui, Window};
use wslc_core::{AppSnapshot, EngineHealth};
use wslc_driver::{ContainerSummary, ResourceKey, SessionTarget};

use crate::i18n::{self};
use crate::state::AppCommand;
use crate::theme::SemanticColors;
use crate::widgets::{StatusTone, brand_logo_mark, empty_state, status_dot};

/// Named window identifier for the floating Tray Mini Panel.
pub const MINI_PANEL_WINDOW_NAME: &str = "mini-panel";

/// Returns the `cpui::Window` handle for the Tray Mini Panel.
#[must_use]
pub fn mini_panel_window() -> Window {
    Window::named(MINI_PANEL_WINDOW_NAME)
}

/// Window options for the compact `wslcc`-inspired Tray Mini Panel (~340×420).
#[must_use]
pub fn mini_panel_options() -> Options {
    Options::new("wslc-gui")
        .size(340, 420)
        .min_size(300, 280)
        .resizable(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .decorations(false)
        .centered()
}

/// Returns `true` when `target` is currently active in `snapshot`.
#[must_use]
pub fn is_session_active(snapshot: &AppSnapshot, target: &SessionTarget) -> bool {
    if snapshot.sessions.iter().any(|info| {
        let state = info.state.trim().to_ascii_lowercase();
        let active = state.is_empty()
            || !matches!(
                state.as_str(),
                "stopped" | "terminated" | "exited" | "dead" | "inactive" | "offline"
            );
        if !active {
            return false;
        }
        match target {
            SessionTarget::Default => {
                info.is_default
                    || info.name.trim().is_empty()
                    || info.name.eq_ignore_ascii_case("default")
            }
            SessionTarget::Named(name) => info.name.eq_ignore_ascii_case(name),
        }
    }) {
        return true;
    }

    matches!(
        snapshot.engine_health,
        EngineHealth::Running | EngineHealth::Degraded
    ) && snapshot.sessions.is_empty()
}

/// Renders the compact `wslcc`-inspired Tray Mini Panel UI.
///
/// The session power toggle strictly dispatches [`AppCommand::TerminateSession`]
/// when active or [`AppCommand::StartSession`] when idle — it NEVER dispatches
/// [`AppCommand::ShutdownAllWsl`]. When active containers are running, clicking
/// terminate activates an inline confirmation before stopping the session.
pub fn render_mini_panel(
    ui: &mut Ui<'_>,
    snapshot: &AppSnapshot,
    active_session: &SessionTarget,
    confirm_terminate: &mut bool,
    on_command: &mut impl FnMut(AppCommand),
    on_open_full_ui: &mut impl FnMut(),
) {
    let theme = ui.theme();
    let semantic = SemanticColors::palette();
    let is_dark = theme.is_dark();
    let session_active = is_session_active(snapshot, active_session);

    let scoped_containers: Vec<(&ResourceKey, &ContainerSummary)> = snapshot
        .containers
        .iter()
        .filter(|(key, _)| &key.session == active_session)
        .collect();
    let total = scoped_containers.len();
    let running = scoped_containers
        .iter()
        .filter(|(_, c)| c.state.is_running())
        .count();

    if !session_active || running == 0 {
        *confirm_terminate = false;
    }

    ui.column()
        .fill()
        .bg(theme.background)
        .border(1, theme.border)
        .children(|ui| {
            // Top bar: brand mark, session status dot & name, session-scoped power toggle.
            ui.row()
                .w_fill()
                .px(12)
                .py(10)
                .gap(8)
                .items_center()
                .bg(theme.surface)
                .drag_window()
                .children(|ui| {
                    brand_logo_mark(ui, 20.0);
                    ui.text(cpui::t!("app-title")).font_bold();
                    ui.spacer();
                    status_dot(
                        ui,
                        if session_active {
                            StatusTone::Running
                        } else {
                            StatusTone::Idle
                        },
                    );
                    ui.text(active_session.display_name()).text_sm().muted();

                    let (power_label, power_tip) = if session_active {
                        (
                            cpui::t!("action-terminate-session").to_string(),
                            cpui::t!("mini-panel-power-terminate-tip").to_string(),
                        )
                    } else {
                        (
                            cpui::t!("action-start-session").to_string(),
                            cpui::t!("mini-panel-power-start-tip").to_string(),
                        )
                    };

                    let power_btn = ui
                        .button("")
                        .small()
                        .ghost()
                        .icon(IconName::Power)
                        .icon_only()
                        .aria_label(&power_label)
                        .tooltip(&power_tip);
                    if power_btn.clicked() {
                        if session_active {
                            if running > 0 {
                                *confirm_terminate = true;
                            } else {
                                on_command(AppCommand::TerminateSession(active_session.clone()));
                            }
                        } else {
                            *confirm_terminate = false;
                            on_command(AppCommand::StartSession(active_session.clone()));
                        }
                    }
                });

            if *confirm_terminate && session_active && running > 0 {
                ui.separator();
                ui.column()
                    .w_fill()
                    .px(10)
                    .py(8)
                    .gap(6)
                    .bg(SemanticColors::pill_bg(semantic.rose, is_dark))
                    .children(|ui| {
                        ui.row().w_fill().gap(6).items_center().children(|ui| {
                            ui.icon(IconName::Warning)
                                .size(14)
                                .text_color(semantic.rose);
                            ui.text(cpui::t!("mini-panel-terminate-confirm", running = running))
                                .text_sm()
                                .font_medium();
                        });
                        ui.row().w_fill().gap(6).items_center().children(|ui| {
                            ui.spacer();
                            if ui
                                .button(cpui::t!("action-cancel"))
                                .outline()
                                .small()
                                .clicked()
                            {
                                *confirm_terminate = false;
                            }
                            if ui
                                .button(cpui::t!("action-confirm"))
                                .danger()
                                .small()
                                .clicked()
                            {
                                *confirm_terminate = false;
                                on_command(AppCommand::TerminateSession(active_session.clone()));
                            }
                        });
                    });
            }

            ui.separator();

            // Quick container list.
            ui.scroll()
                .w_fill()
                .h(cpui::Sizing::FILL)
                .p(8)
                .gap(4)
                .children(|ui| {
                    if scoped_containers.is_empty() {
                        empty_state(
                            ui,
                            IconName::Package,
                            cpui::t!("mini-panel-empty-title"),
                            cpui::t!("mini-panel-empty-sub"),
                        );
                    } else {
                        for (key, container) in scoped_containers {
                            let is_running = container.state.is_running();
                            let display_name = if container.name.trim().is_empty() {
                                container.id.chars().take(12).collect::<String>()
                            } else {
                                container.name.clone()
                            };
                            let first_port = container.ports.iter().find(|p| p.host_port.is_some());

                            ui.key(key, |ui| {
                                ui.row()
                                    .w_fill()
                                    .px(8)
                                    .py(6)
                                    .gap(6)
                                    .items_center()
                                    .rounded_sm()
                                    .bg(theme.surface)
                                    .border(1, theme.border)
                                    .children(|ui| {
                                        status_dot(
                                            ui,
                                            if is_running {
                                                StatusTone::Running
                                            } else {
                                                StatusTone::Idle
                                            },
                                        );
                                        ui.text(display_name).font_medium().text_sm().truncate();
                                        if let Some(port_entry) = first_port
                                            && let Some(port) = port_entry.host_port
                                        {
                                            ui.text(format!(":{port}"))
                                                .mono()
                                                .text_sm()
                                                .text_color(semantic.cyan);
                                        }
                                        ui.spacer();

                                        if is_running {
                                            if let Some(port_entry) = first_port
                                                && let Some(port) = port_entry.host_port
                                            {
                                                let host = endpoint_url_host(
                                                    port_entry.host_ip.as_deref(),
                                                );
                                                let url = format!("http://{host}:{port}");
                                                let open_label = format!(
                                                    "{} :{port}",
                                                    cpui::t!("action-open-url")
                                                );
                                                if ui
                                                    .button("")
                                                    .ghost()
                                                    .small()
                                                    .icon(IconName::ExternalLink)
                                                    .icon_only()
                                                    .aria_label(&open_label)
                                                    .tooltip(cpui::t!("action-open-url"))
                                                    .clicked()
                                                {
                                                    on_command(AppCommand::OpenUrl(url));
                                                }
                                            }

                                            let restart_label =
                                                cpui::t!("action-restart").to_string();
                                            if ui
                                                .button("")
                                                .ghost()
                                                .small()
                                                .icon(IconName::Refresh)
                                                .icon_only()
                                                .aria_label(&restart_label)
                                                .tooltip(&restart_label)
                                                .clicked()
                                            {
                                                on_command(AppCommand::RestartContainer(
                                                    key.clone(),
                                                ));
                                            }

                                            let stop_label = cpui::t!("action-stop").to_string();
                                            if ui
                                                .button("")
                                                .ghost()
                                                .small()
                                                .icon(IconName::Stop)
                                                .icon_only()
                                                .aria_label(&stop_label)
                                                .tooltip(&stop_label)
                                                .clicked()
                                            {
                                                on_command(AppCommand::StopContainer(key.clone()));
                                            }
                                        } else {
                                            let start_label = cpui::t!("action-start").to_string();
                                            if ui
                                                .button("")
                                                .ghost()
                                                .small()
                                                .icon(IconName::Play)
                                                .icon_only()
                                                .aria_label(&start_label)
                                                .tooltip(&start_label)
                                                .clicked()
                                            {
                                                on_command(AppCommand::StartContainer(key.clone()));
                                            }
                                        }
                                    });
                            });
                        }
                    }
                });

            ui.separator();

            // Footer: running summary + Open Full UI button.
            ui.row()
                .w_fill()
                .px(12)
                .py(8)
                .gap(8)
                .items_center()
                .bg(theme.surface)
                .children(|ui| {
                    ui.text(cpui::t!(
                        "mini-panel-running-count",
                        running = running,
                        total = total
                    ))
                    .text_sm()
                    .muted()
                    .tabular_nums(true);
                    ui.spacer();
                    if ui
                        .button(cpui::t!("action-open-full-ui"))
                        .outline()
                        .small()
                        .clicked()
                    {
                        on_open_full_ui();
                    }
                });
        });
}

/// Returns a URL-safe host string matching `wslc_core::EndpointEntry::url_host`.
fn endpoint_url_host(host_ip: Option<&str>) -> String {
    match host_ip.map(str::trim) {
        None | Some("") | Some("0.0.0.0") | Some("::") | Some("[::]") => "localhost".to_owned(),
        Some(ip) if ip.contains(':') && !ip.starts_with('[') => format!("[{ip}]"),
        Some(ip) => ip.to_owned(),
    }
}

/// Standalone `cpui::App` wrapper for exercising the Tray Mini Panel in `cpui-test`.
pub struct MiniPanelTestApp {
    pub snapshot: Arc<AppSnapshot>,
    pub active_session: SessionTarget,
    pub confirm_terminate: bool,
    pub commands: Vec<AppCommand>,
    pub opened_full_ui: bool,
    initialized: bool,
}

impl MiniPanelTestApp {
    /// Creates a Mini Panel harness app pre-seeded with `en-US` translations.
    #[must_use]
    pub fn new(snapshot: Arc<AppSnapshot>, active_session: SessionTarget) -> Self {
        i18n::init_translations(wslc_core::LanguageMode::EnUs);
        Self {
            snapshot,
            active_session,
            confirm_terminate: false,
            commands: Vec::new(),
            opened_full_ui: false,
            initialized: false,
        }
    }
}

impl App for MiniPanelTestApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        if !self.initialized {
            crate::theme::apply_theme_with_motion(ui, wslc_core::ThemeMode::Light, false, false);
            i18n::apply_language(ui, wslc_core::LanguageMode::EnUs);
            self.initialized = true;
        }
        render_mini_panel(
            ui,
            &self.snapshot,
            &self.active_session,
            &mut self.confirm_terminate,
            &mut |cmd| self.commands.push(cmd),
            &mut || self.opened_full_ui = true,
        );
    }
}
