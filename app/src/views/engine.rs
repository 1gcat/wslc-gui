use std::collections::HashSet;

use cpui::{IconName, Sizing, Ui};
use wslc_core::{RegistryMirror, SessionSettings, WslcSettingsFile};
use wslc_driver::{EngineInfo, SessionInfo, SessionTarget};

use crate::state::{AppCommand, LocalizedNotice};
use crate::theme::SemanticColors;
use crate::views::{ViewContext, ViewsState, default_write_session, form_row, format_bytes};
use crate::widgets::{StatusTone, badge_pill, status_dot};

const TERMINATE_SESSION_DIALOG: &str = "terminate-session-confirm";
const SHUTDOWN_ALL_WSL_DIALOG: &str = "shutdown-all-wsl-danger";
const RESET_SETTINGS_YAML_DIALOG: &str = "reset-settings-yaml-confirm";

/// Tri-state selector for `session.hostLoopback` in `settings.yaml` so absent
/// keys remain unset (`None`) unless explicitly enabled or disabled by the user.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HostLoopbackChoice {
    #[default]
    Default,
    Enabled,
    Disabled,
}

impl HostLoopbackChoice {
    #[must_use]
    pub const fn from_option(value: Option<bool>) -> Self {
        match value {
            None => Self::Default,
            Some(true) => Self::Enabled,
            Some(false) => Self::Disabled,
        }
    }

    #[must_use]
    pub const fn to_option(self) -> Option<bool> {
        match self {
            Self::Default => None,
            Self::Enabled => Some(true),
            Self::Disabled => Some(false),
        }
    }
}

/// Ephemeral UI state for the WSL Engine view.
#[derive(Debug, Clone, Default)]
pub struct EngineViewState {
    pub info_requested: bool,
    pub info_loading: bool,
    pub info: Option<EngineInfo>,
    pub info_error: Option<String>,
    pub settings_requested: bool,
    pub settings_loading: bool,
    pub settings_saving: bool,
    pub settings_error: Option<String>,
    pub cpu_count: String,
    pub memory_size: String,
    pub max_storage_size: String,
    pub storage_path: String,
    pub default_binding_address: String,
    pub host_loopback: HostLoopbackChoice,
    pub idle_timeout: String,
    pub credential_store: String,
    pub mirror_input: String,
    pub mirror_initialized: bool,
    pub host_summary_requested: bool,
    pub host_total_memory_bytes: Option<u64>,
    pub wslconfig_summary: Option<String>,
    pub pending_terminate_session: Option<SessionTarget>,
    pub starting_sessions: HashSet<SessionTarget>,
    pub terminating_sessions: HashSet<SessionTarget>,
    pub shutdown_all_open: bool,
    pub reset_yaml_open: bool,
}

impl EngineViewState {
    /// Populates editable text fields from a parsed `settings.yaml`.
    pub fn apply_settings_file(&mut self, file: &WslcSettingsFile) {
        self.cpu_count = file.session.cpu_count.clone().unwrap_or_default();
        self.memory_size = file.session.memory_size.clone().unwrap_or_default();
        self.max_storage_size = file.session.max_storage_size.clone().unwrap_or_default();
        self.storage_path = file.session.storage_path.clone().unwrap_or_default();
        self.default_binding_address = file
            .session
            .default_binding_address
            .clone()
            .unwrap_or_default();
        self.host_loopback = HostLoopbackChoice::from_option(file.session.host_loopback);
        self.idle_timeout = file.session.idle_timeout.clone().unwrap_or_default();
        self.credential_store = file.credential_store.clone().unwrap_or_default();
    }

    /// Converts form fields back into [`WslcSettingsFile`], mapping blank strings to `None`
    /// and preserving `host_loopback = None` when set to [`HostLoopbackChoice::Default`].
    #[must_use]
    pub fn to_settings_file(&self) -> WslcSettingsFile {
        fn opt(s: &str) -> Option<String> {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        WslcSettingsFile {
            session: SessionSettings {
                cpu_count: opt(&self.cpu_count),
                memory_size: opt(&self.memory_size),
                max_storage_size: opt(&self.max_storage_size),
                storage_path: opt(&self.storage_path),
                default_binding_address: opt(&self.default_binding_address),
                host_loopback: self.host_loopback.to_option(),
                idle_timeout: opt(&self.idle_timeout),
            },
            credential_store: opt(&self.credential_store),
        }
    }
}

/// Renders the WSL Engine view with `wslc info`, discovered `EngineCapabilities`,
/// session-scoped actions strictly separated from danger `Shut Down All WSL`,
/// official `settings.yaml` editor, client-side Registry Mirror helper, and host RAM / `.wslconfig`.
pub fn render_engine(ui: &mut Ui<'_>, state: &mut ViewsState, ctx: &mut ViewContext<'_>) {
    let semantic = SemanticColors::palette();
    let is_dark = ui.theme().is_dark();

    if !state.engine.mirror_initialized {
        state.engine.mirror_input = ctx.config.registry_mirror.clone().unwrap_or_default();
        state.engine.mirror_initialized = true;
    }
    let has_active_session = ctx.snapshot.sessions.iter().any(|s| {
        let lower = s.state.trim().to_ascii_lowercase();
        !matches!(
            lower.as_str(),
            "stopped" | "terminated" | "exited" | "dead" | "inactive" | "offline"
        )
    });
    if !state.engine.info_requested && has_active_session {
        state.engine.info_requested = true;
        state.engine.info_loading = true;
        ctx.pending_cmds
            .push(AppCommand::FetchEngineInfo(default_write_session(
                ctx.session_filter,
                ctx.snapshot,
            )));
    }
    if !state.engine.settings_requested {
        state.engine.settings_requested = true;
        state.engine.settings_loading = true;
        ctx.pending_cmds.push(AppCommand::LoadSettingsYaml);
    }
    if !state.engine.host_summary_requested {
        state.engine.host_summary_requested = true;
        ctx.pending_cmds.push(AppCommand::LoadHostEngineSummary);
    }

    // Header.
    ui.row().w_fill().items_center().gap(8).children(|ui| {
        ui.column().w(Sizing::FILL).gap(4).children(|ui| {
            ui.heading(cpui::t!("nav-engine"));
            ui.text(cpui::t!("engine-subtitle")).muted().text_sm();
        });
        if ui
            .button(cpui::t!("action-refresh"))
            .outline()
            .small()
            .icon(IconName::Refresh)
            .clicked()
        {
            state.engine.info_loading = true;
            ctx.pending_cmds.push(AppCommand::Refresh);
            ctx.pending_cmds
                .push(AppCommand::FetchEngineInfo(default_write_session(
                    ctx.session_filter,
                    ctx.snapshot,
                )));
            ctx.pending_cmds.push(AppCommand::LoadHostEngineSummary);
        }
    });

    // Engine Info & Discovered Capabilities card.
    render_info_and_capabilities(ui, state, ctx, semantic, is_dark);

    // Active Sessions card (strictly session-scoped Start / Shell / Terminate Session).
    render_sessions_card(ui, state, ctx, semantic, is_dark);

    // Danger Zone: Shut Down All WSL (`wsl.exe --shutdown`) — explicitly separated!
    ui.card()
        .w_fill()
        .p(16)
        .gap(10)
        .border(1, semantic.rose)
        .children(|ui| {
            ui.row().w_fill().items_center().gap(10).children(|ui| {
                ui.icon(IconName::Warning)
                    .size(18)
                    .text_color(semantic.rose);
                ui.column().w(Sizing::FILL).gap(2).children(|ui| {
                    ui.text(cpui::t!("engine-danger-zone-title"))
                        .font_semibold()
                        .text_color(semantic.rose);
                    ui.text(cpui::t!("engine-shutdown-all-summary"))
                        .text_sm()
                        .muted();
                });
                if ui
                    .button(cpui::t!("action-shutdown-all-wsl"))
                    .danger()
                    .small()
                    .icon(IconName::Power)
                    .clicked()
                {
                    state.engine.shutdown_all_open = true;
                    ui.open_dialog(SHUTDOWN_ALL_WSL_DIALOG);
                }
            });
        });

    // Official settings.yaml editor card.
    render_settings_yaml_card(ui, state, ctx);

    // Client-side Registry Mirror helper card.
    render_mirror_card(ui, state, ctx, semantic);

    // Host physical RAM & .wslconfig read-only summary card.
    ui.card().w_fill().p(16).gap(8).children(|ui| {
        ui.text(cpui::t!("engine-host-title")).font_semibold();
        let ram_text = state
            .engine
            .host_total_memory_bytes
            .map(format_bytes)
            .unwrap_or_else(|| cpui::t!("volumes-usage-unknown").to_string());
        form_row(ui, cpui::t!("engine-host-ram-label"), |ui| {
            ui.text(ram_text).mono().text_sm();
        });
        form_row(ui, cpui::t!("engine-wslconfig-label"), |ui| {
            if let Some(summary) = &state.engine.wslconfig_summary {
                ui.text(summary).mono().text_sm().muted();
            } else {
                ui.text(cpui::t!("engine-wslconfig-missing"))
                    .text_sm()
                    .muted();
            }
        });
    });

    // Session-scoped Terminate Session confirmation dialog.
    if let Some(target) = state.engine.pending_terminate_session.clone() {
        let confirmed = ui
            .alert_dialog(
                TERMINATE_SESSION_DIALOG,
                cpui::t!("engine-terminate-title", session = target.display_name()),
            )
            .description(cpui::t!("engine-terminate-desc"))
            .cancel(cpui::t!("action-cancel"))
            .confirm(cpui::t!("action-terminate-session"))
            .danger()
            .confirmed();
        if confirmed {
            state.engine.terminating_sessions.insert(target.clone());
            ctx.pending_cmds.push(AppCommand::TerminateSession(target));
            state.engine.pending_terminate_session = None;
        } else if ui.dialog_dismissed(TERMINATE_SESSION_DIALOG) {
            state.engine.pending_terminate_session = None;
        }
    }

    // Destructive Shut Down All WSL confirmation dialog (`wsl.exe --shutdown`).
    if state.engine.shutdown_all_open {
        let confirmed = ui
            .alert_dialog(
                SHUTDOWN_ALL_WSL_DIALOG,
                cpui::t!("engine-shutdown-all-title"),
            )
            .description(cpui::t!("engine-shutdown-all-desc"))
            .cancel(cpui::t!("action-cancel"))
            .confirm(cpui::t!("engine-shutdown-all-confirm"))
            .danger()
            .confirmed();
        if confirmed {
            ctx.pending_cmds.push(AppCommand::ShutdownAllWsl);
            state.engine.shutdown_all_open = false;
        } else if ui.dialog_dismissed(SHUTDOWN_ALL_WSL_DIALOG) {
            state.engine.shutdown_all_open = false;
        }
    }

    // Reset settings.yaml confirmation dialog.
    if state.engine.reset_yaml_open {
        let confirmed = ui
            .alert_dialog(
                RESET_SETTINGS_YAML_DIALOG,
                cpui::t!("engine-reset-yaml-title"),
            )
            .description(cpui::t!("engine-reset-yaml-desc"))
            .cancel(cpui::t!("action-cancel"))
            .confirm(cpui::t!("engine-reset-yaml-btn"))
            .danger()
            .confirmed();
        if confirmed {
            ctx.pending_cmds.push(AppCommand::ResetSettingsYaml);
            state.engine.reset_yaml_open = false;
        } else if ui.dialog_dismissed(RESET_SETTINGS_YAML_DIALOG) {
            state.engine.reset_yaml_open = false;
        }
    }
}

fn render_info_and_capabilities(
    ui: &mut Ui<'_>,
    state: &ViewsState,
    ctx: &ViewContext<'_>,
    semantic: SemanticColors,
    is_dark: bool,
) {
    let caps = &ctx.snapshot.capabilities;
    ui.card().w_fill().p(16).gap(12).children(|ui| {
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            ui.text(cpui::t!("engine-info-title")).font_semibold();
            if state.engine.info_loading {
                ui.spinner();
            }
        });

        let version_str = if caps.raw_version.trim().is_empty() {
            "—".to_owned()
        } else {
            caps.raw_version.clone()
        };
        form_row(ui, cpui::t!("engine-version-label"), |ui| {
            ui.text(version_str).mono().text_sm();
        });

        if let Some(info) = &state.engine.info {
            let os_arch = match (&info.operating_system, &info.architecture) {
                (Some(os), Some(arch)) => format!("{os} ({arch})"),
                (Some(os), None) => os.clone(),
                (None, Some(arch)) => arch.clone(),
                (None, None) => "—".to_owned(),
            };
            form_row(ui, cpui::t!("engine-os-arch-label"), |ui| {
                ui.text(os_arch).mono().text_sm();
            });
            if let Some(kernel) = &info.kernel_version {
                form_row(ui, cpui::t!("engine-kernel-label"), |ui| {
                    ui.text(kernel).mono().text_sm();
                });
            }
            if let Some(mem) = info.mem_total_bytes {
                form_row(ui, cpui::t!("engine-resources-label"), |ui| {
                    let cpus = info.cpu_count.unwrap_or(0);
                    ui.text(format!("{cpus} vCPU · {}", format_bytes(mem)))
                        .mono()
                        .text_sm();
                });
            }
            if let Some(driver) = &info.storage_driver {
                form_row(ui, cpui::t!("engine-storage-driver-label"), |ui| {
                    ui.text(driver).mono().text_sm();
                });
            }
        } else if let Some(err) = &state.engine.info_error {
            let danger = ui.theme().danger;
            ui.text(err).text_sm().text_color(danger);
        }

        ui.separator();
        ui.text(cpui::t!("engine-capabilities-title"))
            .text_sm()
            .font_medium();

        let badges: [(&str, bool); 11] = [
            ("container diff", caps.supports_container_diff()),
            ("run --restart", caps.supports_run_restart()),
            ("run --mount", caps.supports_run_mount()),
            ("run --stop-timeout", caps.supports_run_stop_timeout()),
            (
                "health-start-interval",
                caps.supports_run_health_start_interval(),
            ),
            ("list --size", caps.supports_list_size()),
            ("image --digests", caps.supports_image_digests()),
            ("pull --all-tags", caps.supports_image_all_tags()),
            ("network --ipv6", caps.supports_network_ipv6()),
            ("events --format json", caps.supports_events_json()),
            ("cp --follow-link", caps.supports_cp_follow_link()),
        ];

        for chunk in badges.chunks(4) {
            ui.row().w_fill().gap(6).children(|ui| {
                for &(name, supported) in chunk {
                    let (bg, fg) = if supported {
                        (
                            SemanticColors::pill_bg(semantic.emerald, is_dark),
                            SemanticColors::pill_fg(semantic.emerald, is_dark),
                        )
                    } else {
                        (ui.theme().muted, ui.theme().muted_foreground)
                    };
                    let label = if supported {
                        format!("✓ {name}")
                    } else {
                        format!("— {name}")
                    };
                    badge_pill(ui, label, bg, fg);
                }
            });
        }
    });
}

fn session_target_from_info(info: &SessionInfo) -> SessionTarget {
    if info.is_default || info.name.trim().is_empty() || info.name.eq_ignore_ascii_case("default") {
        SessionTarget::Default
    } else {
        SessionTarget::Named(info.name.trim().to_owned())
    }
}

fn is_session_info_active(info: &SessionInfo) -> bool {
    let lower = info.state.trim().to_ascii_lowercase();
    lower.is_empty()
        || !matches!(
            lower.as_str(),
            "stopped" | "terminated" | "exited" | "dead" | "inactive" | "offline"
        )
}

fn format_session_metadata(
    info: &SessionInfo,
    target: &SessionTarget,
    running_containers: usize,
    total_containers: usize,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(id) = info.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(format!("#{id}"));
    }
    let raw_name = info.name.trim();
    if !raw_name.is_empty() && !raw_name.eq_ignore_ascii_case(target.display_name()) {
        parts.push(raw_name.to_owned());
    }
    let effective_total = if total_containers > 0 {
        total_containers
    } else {
        usize::try_from(info.container_count.unwrap_or(0)).unwrap_or(0)
    };
    if effective_total > 0 {
        parts.push(
            cpui::t!(
                "engine-session-containers",
                running = running_containers,
                total = effective_total
            )
            .to_string(),
        );
    } else {
        parts.push(cpui::t!("engine-session-no-containers").to_string());
    }
    parts.join(" · ")
}

fn render_sessions_card(
    ui: &mut Ui<'_>,
    state: &mut ViewsState,
    ctx: &mut ViewContext<'_>,
    semantic: SemanticColors,
    is_dark: bool,
) {
    let active_count = ctx
        .snapshot
        .sessions
        .iter()
        .filter(|s| is_session_info_active(s))
        .count();
    let default_listed = ctx
        .snapshot
        .sessions
        .iter()
        .any(|s| session_target_from_info(s).is_default());
    let default_starting = state
        .engine
        .starting_sessions
        .contains(&SessionTarget::Default);

    let row_bg = ui.theme().muted.alpha(if is_dark { 0.35 } else { 0.45 });
    let muted_bg = ui.theme().muted;
    let muted_fg = ui.theme().muted_foreground;

    ui.card().w_fill().p(16).gap(12).children(|ui| {
        // Card header: title + concise status summary pill; only offer Start Default Session
        // here when other named sessions exist while `default` is absent.
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            ui.text(cpui::t!("engine-sessions-title")).font_semibold();
            if default_starting && active_count == 0 {
                badge_pill(
                    ui,
                    cpui::t!("engine-session-starting"),
                    SemanticColors::pill_bg(semantic.amber, is_dark),
                    SemanticColors::pill_fg(semantic.amber, is_dark),
                );
                ui.spinner();
            } else if active_count > 0 {
                badge_pill(
                    ui,
                    cpui::t!("engine-sessions-active-count", count = active_count),
                    SemanticColors::pill_bg(semantic.emerald, is_dark),
                    SemanticColors::pill_fg(semantic.emerald, is_dark),
                );
            } else {
                badge_pill(ui, cpui::t!("engine-health-idle"), muted_bg, muted_fg);
            }
            ui.spacer();
            if !ctx.snapshot.sessions.is_empty() && !default_listed {
                if default_starting {
                    ui.spinner();
                }
                let label = if default_starting {
                    cpui::t!("engine-session-starting").to_string()
                } else {
                    cpui::t!("engine-start-default-session").to_string()
                };
                if ui
                    .button(label)
                    .outline()
                    .small()
                    .icon(IconName::Play)
                    .disabled(default_starting)
                    .clicked()
                {
                    state
                        .engine
                        .starting_sessions
                        .insert(SessionTarget::Default);
                    ctx.pending_cmds
                        .push(AppCommand::StartSession(SessionTarget::Default));
                }
            }
        });

        if ctx.snapshot.sessions.is_empty() {
            // Unified idle surface with a single focused primary CTA.
            let icon_bg = if default_starting {
                SemanticColors::pill_bg(semantic.cyan, is_dark)
            } else {
                muted_bg
            };
            let icon_fg = if default_starting {
                SemanticColors::pill_fg(semantic.cyan, is_dark)
            } else {
                muted_fg
            };
            ui.column()
                .w_fill()
                .px(20)
                .py(26)
                .gap(10)
                .items_center()
                .rounded_md()
                .bg(row_bg)
                .bordered()
                .children(|ui| {
                    ui.row()
                        .w(44)
                        .h(44)
                        .rounded_full()
                        .bg(icon_bg)
                        .items_center()
                        .justify_center()
                        .children(|ui| {
                            if default_starting {
                                ui.spinner();
                            } else {
                                ui.icon(IconName::Server).size(20).text_color(icon_fg);
                            }
                        });
                    ui.column().items_center().gap(4).children(|ui| {
                        ui.text(cpui::t!("engine-empty-title")).font_semibold();
                        ui.text(cpui::t!("engine-empty-sub")).text_sm().muted();
                    });
                    let cta_label = if default_starting {
                        cpui::t!("engine-session-starting").to_string()
                    } else {
                        cpui::t!("engine-start-default-session").to_string()
                    };
                    if ui
                        .button(cta_label)
                        .primary()
                        .icon(IconName::Play)
                        .disabled(default_starting)
                        .clicked()
                    {
                        state
                            .engine
                            .starting_sessions
                            .insert(SessionTarget::Default);
                        ctx.pending_cmds
                            .push(AppCommand::StartSession(SessionTarget::Default));
                    }
                });
        } else {
            ui.column().w_fill().gap(8).children(|ui| {
                for s in &ctx.snapshot.sessions {
                    let target = session_target_from_info(s);
                    let is_active = is_session_info_active(s);
                    let is_starting = state.engine.starting_sessions.contains(&target);
                    let is_terminating = state.engine.terminating_sessions.contains(&target);
                    let is_busy = is_starting || is_terminating;

                    let (tone, state_label, state_bg, state_fg) = if is_starting {
                        (
                            StatusTone::Starting,
                            cpui::t!("engine-session-starting").to_string(),
                            SemanticColors::pill_bg(semantic.amber, is_dark),
                            SemanticColors::pill_fg(semantic.amber, is_dark),
                        )
                    } else if is_terminating {
                        (
                            StatusTone::Warning,
                            cpui::t!("engine-session-terminating").to_string(),
                            SemanticColors::pill_bg(semantic.amber, is_dark),
                            SemanticColors::pill_fg(semantic.amber, is_dark),
                        )
                    } else if is_active {
                        (
                            StatusTone::Running,
                            cpui::t!("engine-health-running").to_string(),
                            SemanticColors::pill_bg(semantic.emerald, is_dark),
                            SemanticColors::pill_fg(semantic.emerald, is_dark),
                        )
                    } else {
                        (
                            StatusTone::Idle,
                            cpui::t!("engine-session-stopped").to_string(),
                            muted_bg,
                            muted_fg,
                        )
                    };

                    let (running_containers, total_containers) = ctx
                        .snapshot
                        .containers
                        .iter()
                        .filter(|(key, _)| key.session == target)
                        .fold((0usize, 0usize), |(running, total), (_, c)| {
                            (running + usize::from(c.state.is_running()), total + 1)
                        });
                    let meta_line =
                        format_session_metadata(s, &target, running_containers, total_containers);

                    ui.key(&target, |ui| {
                        ui.row()
                            .w_fill()
                            .px(14)
                            .py(12)
                            .gap(12)
                            .items_center()
                            .rounded_md()
                            .bg(row_bg)
                            .bordered()
                            .children(|ui| {
                                if is_busy {
                                    ui.spinner();
                                } else {
                                    status_dot(ui, tone);
                                }
                                ui.column().w(Sizing::FILL).gap(3).children(|ui| {
                                    ui.row().gap(8).items_center().children(|ui| {
                                        ui.text(target.display_name())
                                            .mono()
                                            .font_semibold()
                                            .text_sm();
                                        if s.is_default {
                                            badge_pill(
                                                ui,
                                                cpui::t!("registries-default-badge"),
                                                SemanticColors::pill_bg(semantic.cyan, is_dark),
                                                SemanticColors::pill_fg(semantic.cyan, is_dark),
                                            );
                                        }
                                        badge_pill(ui, state_label, state_bg, state_fg);
                                    });
                                    ui.text(meta_line).text_sm().muted();
                                });
                                ui.row().gap(8).items_center().children(|ui| {
                                    if !is_active {
                                        let start_label = if is_starting {
                                            cpui::t!("engine-session-starting").to_string()
                                        } else {
                                            cpui::t!("action-start-session").to_string()
                                        };
                                        if ui
                                            .button(start_label)
                                            .primary()
                                            .small()
                                            .icon(IconName::Play)
                                            .disabled(is_busy)
                                            .clicked()
                                        {
                                            state.engine.starting_sessions.insert(target.clone());
                                            ctx.pending_cmds
                                                .push(AppCommand::StartSession(target.clone()));
                                        }
                                    } else {
                                        if ui
                                            .button(cpui::t!("engine-session-shell"))
                                            .outline()
                                            .small()
                                            .icon(IconName::Terminal)
                                            .disabled(is_busy)
                                            .clicked()
                                        {
                                            ctx.pending_cmds.push(
                                                AppCommand::SessionShellInteractive(target.clone()),
                                            );
                                        }
                                        let term_label = if is_terminating {
                                            cpui::t!("engine-session-terminating").to_string()
                                        } else {
                                            cpui::t!("action-terminate-session").to_string()
                                        };
                                        if ui
                                            .button(term_label)
                                            .danger()
                                            .outline()
                                            .small()
                                            .icon(IconName::Stop)
                                            .disabled(is_busy)
                                            .clicked()
                                        {
                                            state.engine.pending_terminate_session =
                                                Some(target.clone());
                                            ui.open_dialog(TERMINATE_SESSION_DIALOG);
                                        }
                                    }
                                });
                            });
                    });
                }
            });
        }
    });
}

fn render_settings_yaml_card(ui: &mut Ui<'_>, state: &mut ViewsState, ctx: &mut ViewContext<'_>) {
    ui.card().w_fill().p(16).gap(10).children(|ui| {
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            ui.column().w(Sizing::FILL).gap(2).children(|ui| {
                ui.text(cpui::t!("engine-yaml-title")).font_semibold();
                ui.text(cpui::t!("engine-yaml-subtitle")).text_sm().muted();
            });
            if state.engine.settings_loading || state.engine.settings_saving {
                ui.spinner();
            }
            if ui
                .button(cpui::t!("engine-yaml-open-editor"))
                .outline()
                .small()
                .icon(IconName::ExternalLink)
                .clicked()
            {
                ctx.pending_cmds.push(AppCommand::OpenSettingsYaml);
            }
            if ui
                .button(cpui::t!("engine-reset-yaml-btn"))
                .outline()
                .small()
                .clicked()
            {
                state.engine.reset_yaml_open = true;
                ui.open_dialog(RESET_SETTINGS_YAML_DIALOG);
            }
        });

        form_row(ui, "cpuCount", |ui| {
            ui.text_input(&mut state.engine.cpu_count)
                .placeholder("4")
                .mono()
                .small()
                .w(180);
        });
        form_row(ui, "memorySize", |ui| {
            ui.text_input(&mut state.engine.memory_size)
                .placeholder("4GB")
                .mono()
                .small()
                .w(180);
        });
        form_row(ui, "maxStorageSize", |ui| {
            ui.text_input(&mut state.engine.max_storage_size)
                .placeholder("64GB")
                .mono()
                .small()
                .w(180);
        });
        form_row(ui, "storagePath", |ui| {
            ui.text_input(&mut state.engine.storage_path)
                .placeholder("C:\\wslc")
                .mono()
                .small()
                .w_fill();
        });
        form_row(ui, "defaultBindingAddress", |ui| {
            ui.text_input(&mut state.engine.default_binding_address)
                .placeholder("127.0.0.1")
                .mono()
                .small()
                .w(200);
        });
        form_row(ui, "hostLoopback", |ui| {
            ui.segmented(&mut state.engine.host_loopback)
                .small()
                .children(|group| {
                    group.item(
                        HostLoopbackChoice::Default,
                        cpui::t!("engine-host-loopback-default"),
                    );
                    group.item(
                        HostLoopbackChoice::Enabled,
                        cpui::t!("engine-host-loopback-enabled"),
                    );
                    group.item(
                        HostLoopbackChoice::Disabled,
                        cpui::t!("engine-host-loopback-disabled"),
                    );
                });
        });
        form_row(ui, "idleTimeout", |ui| {
            ui.text_input(&mut state.engine.idle_timeout)
                .placeholder("300s")
                .mono()
                .small()
                .w(180);
        });
        form_row(ui, "credentialStore", |ui| {
            ui.text_input(&mut state.engine.credential_store)
                .placeholder("wincred")
                .mono()
                .small()
                .w(220);
        });

        if let Some(err) = &state.engine.settings_error {
            let danger = ui.theme().danger;
            ui.text(err).text_sm().text_color(danger);
        }

        ui.row().w_fill().gap(8).children(|ui| {
            ui.spacer();
            if ui
                .button(cpui::t!("action-refresh"))
                .ghost()
                .small()
                .clicked()
            {
                state.engine.settings_loading = true;
                ctx.pending_cmds.push(AppCommand::LoadSettingsYaml);
            }
            if ui
                .button(cpui::t!("action-save"))
                .primary()
                .small()
                .icon(IconName::Save)
                .disabled(state.engine.settings_saving)
                .clicked()
            {
                state.engine.settings_saving = true;
                ctx.pending_cmds.push(AppCommand::SaveSettingsYaml(
                    state.engine.to_settings_file(),
                ));
            }
        });
    });
}

fn render_mirror_card(
    ui: &mut Ui<'_>,
    state: &mut ViewsState,
    ctx: &mut ViewContext<'_>,
    semantic: SemanticColors,
) {
    let preview = RegistryMirror::rewrite_image_ref(
        "nginx:alpine",
        (!state.engine.mirror_input.trim().is_empty()).then_some(state.engine.mirror_input.trim()),
    );
    ui.card().w_fill().p(16).gap(10).children(|ui| {
        ui.text(cpui::t!("engine-mirror-title")).font_semibold();
        ui.text(cpui::t!("engine-mirror-subtitle"))
            .text_sm()
            .muted();
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            ui.text_input(&mut state.engine.mirror_input)
                .placeholder("docker.m.daocloud.io")
                .mono()
                .small()
                .w(Sizing::FILL);
            if ui
                .button(cpui::t!("action-save"))
                .primary()
                .small()
                .icon(IconName::Save)
                .clicked()
            {
                let mut next = ctx.config.clone();
                let trimmed = state.engine.mirror_input.trim();
                next.registry_mirror = (!trimmed.is_empty()).then(|| trimmed.to_owned());
                state.pending_config_notice = Some(LocalizedNotice::MirrorSaved {
                    mirror: next.registry_mirror.clone(),
                });
                ctx.pending_cmds.push(AppCommand::SaveConfig(next));
            }
        });
        let fg = if preview.rewritten {
            semantic.cyan
        } else {
            ui.theme().muted_foreground
        };
        ui.text(format!("nginx:alpine → {}", preview.resolved))
            .mono()
            .text_sm()
            .text_color(fg);
    });
}
