use std::fmt;

use cpui::{IconName, Sizing, Ui};
use wslc_core::{CoreError, DOCKER_HUB_HOST, RegistryEntry, RegistryStore};
use wslc_driver::{SecretStdin, SessionTarget};

use crate::state::{AppCommand, SecretArg};
use crate::theme::SemanticColors;
use crate::views::{ViewContext, ViewsState, default_write_session, form_row, session_picker_row};
use crate::widgets::badge_pill;

const ADD_REGISTRY_DIALOG: &str = "add-registry-dialog";
const LOGIN_REGISTRY_DIALOG: &str = "login-registry-dialog";
const REMOVE_REGISTRY_DIALOG: &str = "remove-registry-confirm";
const LOGOUT_REGISTRY_DIALOG: &str = "logout-registry-confirm";

/// Ephemeral UI state for the Registries view.
///
/// Passwords held briefly while editing the login dialog are wiped via
/// [`zero_and_clear`] immediately on submit, cancel, or dismissal.
#[derive(Clone, Default)]
pub struct RegistriesViewState {
    pub entries: Vec<RegistryEntry>,
    pub add_host: String,
    pub add_username: String,
    pub add_error: Option<String>,
    pub login_session: SessionTarget,
    pub login_host: String,
    pub login_username: String,
    pub login_password: String,
    pub login_error: Option<String>,
    pub login_busy: bool,
    pub pending_remove_host: Option<String>,
    pub pending_logout_host: Option<String>,
}

impl fmt::Debug for RegistriesViewState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegistriesViewState")
            .field("entries", &self.entries)
            .field("add_host", &self.add_host)
            .field("add_username", &self.add_username)
            .field("add_error", &self.add_error)
            .field("login_session", &self.login_session)
            .field("login_host", &self.login_host)
            .field("login_username", &self.login_username)
            .field_with("login_password", |f| f.write_str("[REDACTED]"))
            .field("login_error", &self.login_error)
            .field("login_busy", &self.login_busy)
            .field("pending_remove_host", &self.pending_remove_host)
            .field("pending_logout_host", &self.pending_logout_host)
            .finish()
    }
}

/// Clears the saved username for `host` in `store` after a successful logout,
/// preserving `is_default`, and returns the updated registry list.
pub fn clear_registry_username(
    store: &RegistryStore,
    host: &str,
) -> Result<Vec<RegistryEntry>, CoreError> {
    let existing = store.list()?;
    let is_default = existing
        .iter()
        .find(|entry| entry.host.eq_ignore_ascii_case(host))
        .map(|entry| entry.is_default)
        .unwrap_or_else(|| host.eq_ignore_ascii_case(DOCKER_HUB_HOST));
    store.add(RegistryEntry {
        host: host.to_owned(),
        username: None,
        is_default,
        signed_in: Some(false),
    })?;
    store.list()
}

/// Zeroes the backing UTF-8 buffer in safe Rust before clearing the string.
fn zero_and_clear(secret: &mut String) {
    let mut bytes = std::mem::take(secret).into_bytes();
    bytes.fill(0);
}

/// Renders the Registries view with Docker Hub default + custom registries,
/// Add dialog, masked `--password-stdin` Sign In dialog, Sign Out, and Remove.
pub fn render_registries(ui: &mut Ui<'_>, state: &mut ViewsState, ctx: &mut ViewContext<'_>) {
    let semantic = SemanticColors::palette();
    let is_dark = ui.theme().is_dark();

    ui.row().w_fill().items_center().gap(8).children(|ui| {
        ui.column().w(Sizing::FILL).gap(4).children(|ui| {
            ui.heading(cpui::t!("nav-registries"));
            ui.text(cpui::t!("registries-subtitle")).muted().text_sm();
        });
        if ui
            .button(cpui::t!("registries-add-btn"))
            .primary()
            .small()
            .icon(IconName::Plus)
            .clicked()
        {
            state.registries.add_host.clear();
            state.registries.add_username.clear();
            state.registries.add_error = None;
            ui.open_dialog(ADD_REGISTRY_DIALOG);
        }
    });

    let entries = if state.registries.entries.is_empty() {
        vec![RegistryEntry {
            host: DOCKER_HUB_HOST.to_owned(),
            username: None,
            is_default: true,
            signed_in: Some(false),
        }]
    } else {
        state.registries.entries.clone()
    };

    ui.card().w_fill().p(12).gap(8).children(|ui| {
        for entry in entries {
            let is_hub = entry.host.eq_ignore_ascii_case(DOCKER_HUB_HOST);
            let signed_in = entry.is_signed_in();
            let icon_color = if signed_in {
                semantic.emerald
            } else {
                semantic.cyan
            };
            ui.key(&entry.host, |ui| {
                ui.row()
                    .w_fill()
                    .px(8)
                    .py(8)
                    .gap(10)
                    .items_center()
                    .children(|ui| {
                        ui.icon(IconName::Key).size(16).text_color(icon_color);
                        ui.column().w(Sizing::FILL).gap(2).children(|ui| {
                            ui.row().gap(6).items_center().children(|ui| {
                                ui.text(&entry.host).mono().font_semibold().text_sm();
                                if is_hub || entry.is_default {
                                    badge_pill(
                                        ui,
                                        cpui::t!("registries-default-badge"),
                                        SemanticColors::pill_bg(semantic.cyan, is_dark),
                                        SemanticColors::pill_fg(semantic.cyan, is_dark),
                                    );
                                }
                                if signed_in {
                                    badge_pill(
                                        ui,
                                        cpui::t!("registries-signed-in-badge"),
                                        SemanticColors::pill_bg(semantic.emerald, is_dark),
                                        SemanticColors::pill_fg(semantic.emerald, is_dark),
                                    );
                                }
                            });
                            let saved_user = entry.username.as_deref().filter(|s| !s.is_empty());
                            let user_label = if signed_in {
                                saved_user
                                    .map(|u| {
                                        cpui::t!("registries-username-display", username = u)
                                            .to_string()
                                    })
                                    .unwrap_or_else(|| {
                                        cpui::t!("registries-signed-in-badge").to_string()
                                    })
                            } else if let Some(u) = saved_user {
                                cpui::t!("registries-preset-username", username = u).to_string()
                            } else {
                                cpui::t!("registries-not-signed-in").to_string()
                            };
                            ui.text(user_label).text_sm().muted();
                        });

                        if signed_in {
                            if ui
                                .button(cpui::t!("registries-sign-out"))
                                .outline()
                                .small()
                                .icon(IconName::LogOut)
                                .clicked()
                            {
                                state.registries.pending_logout_host = Some(entry.host.clone());
                                ui.open_dialog(LOGOUT_REGISTRY_DIALOG);
                            }
                        } else if ui
                            .button(cpui::t!("registries-sign-in"))
                            .primary()
                            .small()
                            .icon(IconName::LogIn)
                            .clicked()
                        {
                            state.registries.login_session =
                                default_write_session(ctx.session_filter, ctx.snapshot);
                            state.registries.login_host = entry.host.clone();
                            state.registries.login_username =
                                entry.username.clone().unwrap_or_default();
                            zero_and_clear(&mut state.registries.login_password);
                            state.registries.login_error = None;
                            ui.open_dialog(LOGIN_REGISTRY_DIALOG);
                        }
                        if !is_hub
                            && ui
                                .button(cpui::t!("action-remove"))
                                .ghost()
                                .small()
                                .icon(IconName::Trash)
                                .clicked()
                        {
                            state.registries.pending_remove_host = Some(entry.host.clone());
                            ui.open_dialog(REMOVE_REGISTRY_DIALOG);
                        }
                    });
            });
        }
    });

    ui.text(cpui::t!("registries-remove-note-banner"))
        .text_sm()
        .muted();

    render_add_dialog(ui, state, ctx);
    render_login_dialog(ui, state, ctx);
    render_logout_dialog(ui, state, ctx);
    render_remove_dialog(ui, state, ctx);
}

fn render_add_dialog(ui: &mut Ui<'_>, state: &mut ViewsState, ctx: &mut ViewContext<'_>) {
    let mut close = false;
    ui.dialog(ADD_REGISTRY_DIALOG)
        .title(cpui::t!("registries-add-title"))
        .children(|ui| {
            ui.column().w(420).gap(10).children(|ui| {
                form_row(ui, cpui::t!("registries-field-host"), |ui| {
                    ui.text_input(&mut state.registries.add_host)
                        .placeholder("ghcr.io")
                        .mono()
                        .small()
                        .w_fill();
                });
                form_row(ui, cpui::t!("registries-field-username"), |ui| {
                    ui.text_input(&mut state.registries.add_username)
                        .placeholder("octocat")
                        .small()
                        .w_fill();
                });
                if let Some(err) = &state.registries.add_error {
                    let danger = ui.theme().danger;
                    ui.text(err).text_sm().text_color(danger);
                }
                ui.row().w_fill().gap(8).children(|ui| {
                    ui.spacer();
                    if ui
                        .button(cpui::t!("action-cancel"))
                        .outline()
                        .small()
                        .clicked()
                    {
                        close = true;
                    }
                    if ui
                        .button(cpui::t!("registries-add-btn"))
                        .primary()
                        .small()
                        .clicked()
                    {
                        let host = state.registries.add_host.trim().to_owned();
                        if host.is_empty() {
                            state.registries.add_error =
                                Some(cpui::t!("registries-error-host-required").to_string());
                        } else {
                            let username = state.registries.add_username.trim();
                            ctx.pending_cmds
                                .push(AppCommand::RegistryAdd(RegistryEntry {
                                    host,
                                    username: (!username.is_empty()).then(|| username.to_owned()),
                                    is_default: false,
                                    signed_in: Some(false),
                                }));
                            close = true;
                        }
                    }
                });
            });
        });
    if close {
        ui.close_dialog(ADD_REGISTRY_DIALOG);
    }
}

fn render_login_dialog(ui: &mut Ui<'_>, state: &mut ViewsState, ctx: &mut ViewContext<'_>) {
    let mut close = false;
    ui.dialog(LOGIN_REGISTRY_DIALOG)
        .title(cpui::t!(
            "registries-login-title",
            host = state.registries.login_host.as_str()
        ))
        .children(|ui| {
            ui.column().w(440).gap(10).children(|ui| {
                session_picker_row(ui, ctx.snapshot, &mut state.registries.login_session);
                form_row(ui, cpui::t!("registries-field-host"), |ui| {
                    ui.text(&state.registries.login_host).mono().text_sm();
                });
                form_row(ui, cpui::t!("registries-field-username"), |ui| {
                    ui.text_input(&mut state.registries.login_username)
                        .placeholder("username")
                        .small()
                        .w_fill();
                });
                form_row(ui, cpui::t!("registries-field-password"), |ui| {
                    ui.text_input(&mut state.registries.login_password)
                        .password()
                        .placeholder("••••••••")
                        .small()
                        .w_fill();
                });
                ui.text(cpui::t!("registries-password-stdin-note"))
                    .text_sm()
                    .muted();
                if let Some(err) = &state.registries.login_error {
                    let danger = ui.theme().danger;
                    ui.text(err).text_sm().text_color(danger);
                }
                ui.row().w_fill().gap(8).children(|ui| {
                    ui.spacer();
                    if ui
                        .button(cpui::t!("action-cancel"))
                        .outline()
                        .small()
                        .clicked()
                    {
                        zero_and_clear(&mut state.registries.login_password);
                        close = true;
                    }
                    if ui
                        .button(cpui::t!("registries-sign-in"))
                        .primary()
                        .small()
                        .disabled(state.registries.login_busy)
                        .clicked()
                    {
                        let username = state.registries.login_username.trim().to_owned();
                        if username.is_empty() || state.registries.login_password.is_empty() {
                            state.registries.login_error =
                                Some(cpui::t!("registries-error-creds-required").to_string());
                        } else {
                            // Move secret directly into SecretStdin (wiped on drop) so the
                            // UI buffer is emptied immediately without persisting or logging.
                            let raw_secret = std::mem::take(&mut state.registries.login_password);
                            let secret = SecretArg::new(SecretStdin::from_string(raw_secret));
                            let host = state.registries.login_host.clone();
                            let server = if host.eq_ignore_ascii_case(DOCKER_HUB_HOST) {
                                None
                            } else {
                                Some(host)
                            };
                            state.registries.login_busy = true;
                            ctx.pending_cmds.push(AppCommand::RegistryLogin {
                                session: state.registries.login_session.clone(),
                                server,
                                username,
                                password: secret,
                            });
                            close = true;
                        }
                    }
                });
            });
        });

    if close {
        zero_and_clear(&mut state.registries.login_password);
        ui.close_dialog(LOGIN_REGISTRY_DIALOG);
    } else if ui.dialog_dismissed(LOGIN_REGISTRY_DIALOG) {
        zero_and_clear(&mut state.registries.login_password);
    }
}

fn render_logout_dialog(ui: &mut Ui<'_>, state: &mut ViewsState, ctx: &mut ViewContext<'_>) {
    if let Some(host) = state.registries.pending_logout_host.clone() {
        let confirmed = ui
            .alert_dialog(
                LOGOUT_REGISTRY_DIALOG,
                cpui::t!("registries-logout-title", host = host.as_str()),
            )
            .description(cpui::t!("registries-logout-desc"))
            .cancel(cpui::t!("action-cancel"))
            .confirm(cpui::t!("registries-sign-out"))
            .confirmed();
        if confirmed {
            let server = if host.eq_ignore_ascii_case(DOCKER_HUB_HOST) {
                None
            } else {
                Some(host)
            };
            ctx.pending_cmds.push(AppCommand::RegistryLogout {
                session: default_write_session(ctx.session_filter, ctx.snapshot),
                server,
            });
            state.registries.pending_logout_host = None;
        } else if ui.dialog_dismissed(LOGOUT_REGISTRY_DIALOG) {
            state.registries.pending_logout_host = None;
        }
    }
}

fn render_remove_dialog(ui: &mut Ui<'_>, state: &mut ViewsState, ctx: &mut ViewContext<'_>) {
    if let Some(host) = state.registries.pending_remove_host.clone() {
        let confirmed = ui
            .alert_dialog(
                REMOVE_REGISTRY_DIALOG,
                cpui::t!("registries-remove-title", host = host.as_str()),
            )
            .description(cpui::t!("registries-remove-desc"))
            .cancel(cpui::t!("action-cancel"))
            .confirm(cpui::t!("action-remove"))
            .danger()
            .confirmed();
        if confirmed {
            ctx.pending_cmds.push(AppCommand::RegistryRemove { host });
            state.registries.pending_remove_host = None;
        } else if ui.dialog_dismissed(REMOVE_REGISTRY_DIALOG) {
            state.registries.pending_remove_host = None;
        }
    }
}
