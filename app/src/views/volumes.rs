use std::collections::BTreeSet;

use cpui::{IconName, Sizing, Ui};
use wslc_driver::{
    CreateVolumeOptions, RemoteStatus, ResourceKey, SessionTarget, VolumeSummary, is_remote_volume,
};

use crate::state::AppCommand;
use crate::theme::SemanticColors;
use crate::views::{
    ViewContext, ViewsState, default_write_session, form_row, open_inspect_modal, parse_kv_map,
    session_picker_row, show_session_badge,
};
use crate::widgets::{badge_pill, empty_state, info_tip};

const CREATE_VOLUME_DIALOG: &str = "create-volume-dialog";
const REMOVE_VOLUME_DIALOG: &str = "remove-volume-confirm";
const BULK_REMOVE_VOLUMES_DIALOG: &str = "bulk-remove-volumes-confirm";
const UNSAFE_WSLCR_DIALOG: &str = "unsafe-wslcr-volume-danger";
const PRUNE_VOLUMES_DIALOG: &str = "prune-volumes-confirm";

/// Ephemeral UI state for the Volumes view.
#[derive(Debug, Clone)]
pub struct VolumesViewState {
    pub search: String,
    pub select_mode: bool,
    pub selected: BTreeSet<ResourceKey>,
    pub create_session: SessionTarget,
    pub create_name: String,
    pub create_driver: String,
    pub create_opts_text: String,
    pub create_labels_text: String,
    pub create_error: Option<String>,
    pub pending_remove: Option<ResourceKey>,
    pub pending_safe_bulk_remove: Vec<ResourceKey>,
    pub pending_unsafe_remove: Option<ResourceKey>,
    pub pending_unsafe_bulk: Vec<ResourceKey>,
    pub prune_all: bool,
}

impl Default for VolumesViewState {
    fn default() -> Self {
        Self {
            search: String::new(),
            select_mode: false,
            selected: BTreeSet::new(),
            create_session: SessionTarget::Default,
            create_name: String::new(),
            create_driver: "guest".to_owned(),
            create_opts_text: String::new(),
            create_labels_text: String::new(),
            create_error: None,
            pending_remove: None,
            pending_safe_bulk_remove: Vec::new(),
            pending_unsafe_remove: None,
            pending_unsafe_bulk: Vec::new(),
            prune_all: false,
        }
    }
}

/// Returns `true` when deleting `key` targets a `wslcr_*` volume without safe
/// `wslc-remote` routing (i.e. remote unavailable/disabled OR non-default session).
#[must_use]
pub fn is_unsafe_wslcr_delete(key: &ResourceKey, remote_status: &RemoteStatus) -> bool {
    if !is_remote_volume(&key.id) {
        return false;
    }
    !key.session.is_default() || !matches!(remote_status, RemoteStatus::Available { .. })
}

/// Renders the Volumes view with `wslcr_*` NFS badges, Exact vs Unknown usage tracking,
/// Create dialog (`guest`/`vhd`), Inspect modal, Prune, and host-data-loss safety dialogs.
pub fn render_volumes(ui: &mut Ui<'_>, state: &mut ViewsState, ctx: &mut ViewContext<'_>) {
    let semantic = SemanticColors::palette();
    let is_dark = ui.theme().is_dark();
    let show_session = show_session_badge(ctx.snapshot);

    // Header + action toolbar.
    ui.row().w_fill().items_center().gap(8).children(|ui| {
        ui.column().w(Sizing::FILL).gap(4).children(|ui| {
            ui.heading(cpui::t!("nav-volumes"));
            ui.text(cpui::t!("volumes-subtitle")).muted().text_sm();
        });
        if ui
            .button(cpui::t!("volumes-create-btn"))
            .primary()
            .small()
            .icon(IconName::Plus)
            .clicked()
        {
            state.volumes.create_session = default_write_session(ctx.session_filter, ctx.snapshot);
            state.volumes.create_name.clear();
            state.volumes.create_driver = "guest".to_owned();
            state.volumes.create_opts_text.clear();
            state.volumes.create_labels_text.clear();
            state.volumes.create_error = None;
            ui.open_dialog(CREATE_VOLUME_DIALOG);
        }
        let select_lbl = if state.volumes.select_mode {
            cpui::t!("action-done")
        } else {
            cpui::t!("action-select")
        };
        if ui
            .button(select_lbl)
            .outline()
            .small()
            .icon(IconName::SquareCheck)
            .clicked()
        {
            state.volumes.select_mode = !state.volumes.select_mode;
            if !state.volumes.select_mode {
                state.volumes.selected.clear();
            }
        }
        if ui
            .button(cpui::t!("action-refresh"))
            .outline()
            .small()
            .icon(IconName::Refresh)
            .clicked()
        {
            ctx.pending_cmds.push(AppCommand::Refresh);
        }
        if ui
            .button(cpui::t!("action-prune"))
            .outline()
            .small()
            .icon(IconName::Trash)
            .clicked()
        {
            state.volumes.prune_all = false;
            ui.open_dialog(PRUNE_VOLUMES_DIALOG);
        }
    });

    ui.row().w_fill().gap(10).items_center().children(|ui| {
        ui.text_input(&mut state.volumes.search)
            .placeholder(cpui::t!("volumes-search-placeholder"))
            .icon(IconName::Search)
            .small()
            .w(280);
    });

    let needle = state.volumes.search.trim().to_ascii_lowercase();
    let rows: Vec<(ResourceKey, VolumeSummary)> = ctx
        .snapshot
        .volumes
        .iter()
        .filter(|(k, vol)| {
            if !ctx.session_filter.matches(&k.session) {
                return false;
            }
            if !needle.is_empty() {
                let hay = format!("{} {} {}", vol.name, vol.driver, k.session.display_name())
                    .to_ascii_lowercase();
                if !hay.contains(&needle) {
                    return false;
                }
            }
            true
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

    let visible_keys: BTreeSet<ResourceKey> = rows.iter().map(|(k, _)| k.clone()).collect();
    state.volumes.selected.retain(|k| visible_keys.contains(k));

    // Bulk bar.
    if state.volumes.select_mode {
        let count = state.volumes.selected.len();
        let selected_keys: Vec<ResourceKey> = state.volumes.selected.iter().cloned().collect();
        ui.row()
            .w_fill()
            .px(12)
            .py(8)
            .gap(8)
            .items_center()
            .rounded_sm()
            .bg(SemanticColors::pill_bg(semantic.cyan, is_dark))
            .border(1, semantic.cyan)
            .children(|ui| {
                ui.text(cpui::t!("common-selected-count", count = count))
                    .text_sm()
                    .font_semibold();
                ui.spacer();
                if ui
                    .button(cpui::t!("volumes-bulk-remove"))
                    .danger()
                    .small()
                    .icon(IconName::Trash)
                    .disabled(count == 0)
                    .clicked()
                {
                    let mut safe_keys = Vec::new();
                    let mut unsafe_keys = Vec::new();
                    for key in selected_keys {
                        if is_unsafe_wslcr_delete(&key, &state.remote_status) {
                            unsafe_keys.push(key);
                        } else {
                            safe_keys.push(key);
                        }
                    }
                    state.volumes.pending_remove = None;
                    state.volumes.pending_unsafe_remove = None;
                    state.volumes.pending_safe_bulk_remove = safe_keys;
                    state.volumes.pending_unsafe_bulk = unsafe_keys;
                    if !state.volumes.pending_unsafe_bulk.is_empty() {
                        ui.open_dialog(UNSAFE_WSLCR_DIALOG);
                    } else if !state.volumes.pending_safe_bulk_remove.is_empty() {
                        ui.open_dialog(BULK_REMOVE_VOLUMES_DIALOG);
                    }
                }
                if ui
                    .button(cpui::t!("action-clear"))
                    .ghost()
                    .small()
                    .disabled(count == 0)
                    .clicked()
                {
                    state.volumes.selected.clear();
                }
            });
    }

    if rows.is_empty() {
        empty_state(
            ui,
            IconName::HardDrive,
            cpui::t!("volumes-empty-title"),
            cpui::t!("volumes-empty-sub"),
        );
    } else {
        ui.card().w_fill().p(12).gap(6).children(|ui| {
            // Header row.
            ui.row()
                .w_fill()
                .px(6)
                .py(4)
                .gap(8)
                .items_center()
                .children(|ui| {
                    ui.text(cpui::t!("dashboard-col-name"))
                        .text_sm()
                        .muted()
                        .w(Sizing::FILL);
                    ui.text(cpui::t!("volumes-col-driver"))
                        .text_sm()
                        .muted()
                        .w(88);
                    ui.text(cpui::t!("volumes-col-used-by"))
                        .text_sm()
                        .muted()
                        .w(120);
                    if show_session {
                        ui.text(cpui::t!("dashboard-col-session"))
                            .text_sm()
                            .muted()
                            .w(88);
                    }
                    ui.text(cpui::t!("common-actions")).text_sm().muted().w(150);
                });
            ui.separator();

            for (key, vol) in rows {
                let remote = is_remote_volume(&vol.name);
                let container_list_failed = ctx
                    .snapshot
                    .partial_errors
                    .iter()
                    .any(|e| e.session == key.session && e.operation == "container_list");
                let users = ctx
                    .snapshot
                    .volume_users
                    .get(&key)
                    .map(Vec::len)
                    .unwrap_or(0);
                let usage_label = if container_list_failed {
                    cpui::t!("volumes-usage-unknown").to_string()
                } else if users == 0 {
                    cpui::t!("volumes-usage-unused").to_string()
                } else {
                    cpui::t!("volumes-usage-count", count = users).to_string()
                };

                ui.key(&key, |ui| {
                    ui.row()
                        .w_fill()
                        .px(6)
                        .py(6)
                        .gap(8)
                        .items_center()
                        .children(|ui| {
                            ui.row()
                                .w(Sizing::FILL)
                                .gap(8)
                                .items_center()
                                .children(|ui| {
                                    if state.volumes.select_mode {
                                        let mut checked = state.volumes.selected.contains(&key);
                                        if ui
                                            .checkbox(&mut checked, "")
                                            .aria_label(format!("Select {}", vol.name))
                                            .changed()
                                        {
                                            if checked {
                                                state.volumes.selected.insert(key.clone());
                                            } else {
                                                state.volumes.selected.remove(&key);
                                            }
                                        }
                                    }
                                    ui.text(&vol.name).mono().font_medium().text_sm().truncate();
                                    if remote {
                                        badge_pill(
                                            ui,
                                            cpui::t!("volumes-nfs-badge"),
                                            SemanticColors::pill_bg(semantic.violet, is_dark),
                                            SemanticColors::pill_fg(semantic.violet, is_dark),
                                        );
                                        info_tip(
                                            ui,
                                            format!("tip-wslcr-{}", vol.name),
                                            "wslcr_*",
                                            &cpui::t!("volumes-nfs-tip").to_string(),
                                        );
                                    }
                                });
                            ui.text(if vol.driver.is_empty() {
                                "—"
                            } else {
                                vol.driver.as_str()
                            })
                            .w(88)
                            .text_sm()
                            .muted();
                            let usage_fg = if container_list_failed {
                                semantic.amber
                            } else {
                                ui.theme().muted_foreground
                            };
                            ui.text(usage_label).w(120).text_sm().text_color(usage_fg);
                            if show_session {
                                ui.row().w(88).children(|ui| {
                                    badge_pill(
                                        ui,
                                        key.session.display_name(),
                                        ui.theme().muted,
                                        ui.theme().muted_foreground,
                                    );
                                });
                            }
                            ui.row().w(150).gap(4).items_center().children(|ui| {
                                if ui
                                    .button(cpui::t!("action-inspect"))
                                    .ghost()
                                    .small()
                                    .clicked()
                                {
                                    open_inspect_modal(
                                        ui,
                                        &mut state.inspect_modal,
                                        format!("{} — {}", cpui::t!("action-inspect"), vol.name),
                                        key.clone(),
                                    );
                                    ctx.pending_cmds
                                        .push(AppCommand::InspectVolume(key.clone()));
                                }
                                if ui
                                    .button(cpui::t!("action-remove"))
                                    .outline()
                                    .small()
                                    .icon(IconName::Trash)
                                    .clicked()
                                {
                                    if is_unsafe_wslcr_delete(&key, &state.remote_status) {
                                        state.volumes.pending_remove = None;
                                        state.volumes.pending_unsafe_bulk.clear();
                                        state.volumes.pending_safe_bulk_remove.clear();
                                        state.volumes.pending_unsafe_remove = Some(key.clone());
                                        ui.open_dialog(UNSAFE_WSLCR_DIALOG);
                                    } else {
                                        state.volumes.pending_unsafe_remove = None;
                                        state.volumes.pending_unsafe_bulk.clear();
                                        state.volumes.pending_safe_bulk_remove.clear();
                                        state.volumes.pending_remove = Some(key.clone());
                                        ui.open_dialog(REMOVE_VOLUME_DIALOG);
                                    }
                                }
                            });
                        });
                });
            }
        });
    }

    // Create volume dialog.
    let mut close_create = false;
    let driver_opts = [
        ("guest".to_owned(), "guest".to_owned()),
        ("vhd".to_owned(), "vhd".to_owned()),
    ];
    ui.dialog(CREATE_VOLUME_DIALOG)
        .title(cpui::t!("volumes-create-title"))
        .children(|ui| {
            ui.column().w_fill().gap(10).children(|ui| {
                session_picker_row(ui, ctx.snapshot, &mut state.volumes.create_session);
                form_row(ui, cpui::t!("dashboard-col-name"), |ui| {
                    ui.text_input(&mut state.volumes.create_name)
                        .placeholder("app-data")
                        .mono()
                        .small()
                        .w_fill();
                });
                form_row(ui, cpui::t!("volumes-col-driver"), |ui| {
                    ui.select(&mut state.volumes.create_driver, &driver_opts)
                        .small()
                        .w(Sizing::FILL);
                });
                form_row(ui, cpui::t!("common-driver-opts"), |ui| {
                    ui.textarea(&mut state.volumes.create_opts_text)
                        .placeholder("key=value")
                        .mono()
                        .multiline(2)
                        .small()
                        .w_fill();
                });
                form_row(ui, cpui::t!("common-labels"), |ui| {
                    ui.textarea(&mut state.volumes.create_labels_text)
                        .placeholder("env=dev")
                        .mono()
                        .multiline(2)
                        .small()
                        .w_fill();
                });
                if let Some(err) = &state.volumes.create_error {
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
                        close_create = true;
                    }
                    if ui
                        .button(cpui::t!("volumes-create-btn"))
                        .primary()
                        .small()
                        .clicked()
                    {
                        let name = state.volumes.create_name.trim();
                        ctx.pending_cmds.push(AppCommand::CreateVolume {
                            session: state.volumes.create_session.clone(),
                            options: CreateVolumeOptions {
                                name: if name.is_empty() {
                                    None
                                } else {
                                    Some(name.to_owned())
                                },
                                driver: Some(state.volumes.create_driver.clone()),
                                driver_opts: parse_kv_map(&state.volumes.create_opts_text),
                                labels: parse_kv_map(&state.volumes.create_labels_text),
                            },
                        });
                        close_create = true;
                    }
                });
            });
        });
    if close_create {
        ui.close_dialog(CREATE_VOLUME_DIALOG);
    }

    // Standard remove confirm dialog (safe volumes).
    if let Some(rm_key) = state.volumes.pending_remove.clone() {
        let confirmed = ui
            .alert_dialog(
                REMOVE_VOLUME_DIALOG,
                cpui::t!("volumes-remove-title", name = rm_key.id.as_str()),
            )
            .description(cpui::t!("volumes-remove-desc"))
            .cancel(cpui::t!("action-cancel"))
            .confirm(cpui::t!("action-remove"))
            .danger()
            .confirmed();
        if confirmed {
            ctx.pending_cmds.push(AppCommand::RemoveVolume {
                key: rm_key,
                force: false,
                force_unsafe_raw: false,
            });
            state.volumes.pending_remove = None;
        } else if ui.dialog_dismissed(REMOVE_VOLUME_DIALOG) {
            state.volumes.pending_remove = None;
        }
    }

    // Standard bulk remove confirm dialog (only safe volumes).
    if state.volumes.pending_unsafe_bulk.is_empty()
        && !state.volumes.pending_safe_bulk_remove.is_empty()
    {
        let count = state.volumes.pending_safe_bulk_remove.len();
        let confirmed = ui
            .alert_dialog(
                BULK_REMOVE_VOLUMES_DIALOG,
                cpui::t!("volumes-bulk-remove-title", count = count),
            )
            .description(cpui::t!("volumes-bulk-remove-desc"))
            .cancel(cpui::t!("action-cancel"))
            .confirm(cpui::t!("action-remove"))
            .danger()
            .confirmed();
        if confirmed {
            for key in state.volumes.pending_safe_bulk_remove.drain(..) {
                ctx.pending_cmds.push(AppCommand::RemoveVolume {
                    key,
                    force: false,
                    force_unsafe_raw: false,
                });
            }
            state.volumes.selected.clear();
        } else if ui.dialog_dismissed(BULK_REMOVE_VOLUMES_DIALOG) {
            state.volumes.pending_safe_bulk_remove.clear();
        }
    }

    // CRITICAL SAFETY DIALOG: explicit warning before raw deletion of wslcr_* volumes.
    if state.volumes.pending_unsafe_remove.is_some()
        || !state.volumes.pending_unsafe_bulk.is_empty()
    {
        let target_label = if let Some(ref single) = state.volumes.pending_unsafe_remove {
            single.id.clone()
        } else {
            state
                .volumes
                .pending_unsafe_bulk
                .iter()
                .map(|k| k.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let confirmed = ui
            .alert_dialog(UNSAFE_WSLCR_DIALOG, cpui::t!("volumes-unsafe-delete-title"))
            .description(cpui::t!("volumes-unsafe-delete-desc", name = target_label))
            .cancel(cpui::t!("action-cancel"))
            .confirm(cpui::t!("volumes-unsafe-delete-confirm"))
            .danger()
            .confirmed();
        if confirmed {
            if let Some(key) = state.volumes.pending_unsafe_remove.take() {
                ctx.pending_cmds.push(AppCommand::RemoveVolume {
                    key,
                    force: false,
                    force_unsafe_raw: true,
                });
            }
            for key in state.volumes.pending_unsafe_bulk.drain(..) {
                ctx.pending_cmds.push(AppCommand::RemoveVolume {
                    key,
                    force: false,
                    force_unsafe_raw: true,
                });
            }
            for key in state.volumes.pending_safe_bulk_remove.drain(..) {
                ctx.pending_cmds.push(AppCommand::RemoveVolume {
                    key,
                    force: false,
                    force_unsafe_raw: false,
                });
            }
            state.volumes.selected.clear();
        } else if ui.dialog_dismissed(UNSAFE_WSLCR_DIALOG) {
            state.volumes.pending_unsafe_remove = None;
            state.volumes.pending_unsafe_bulk.clear();
            state.volumes.pending_safe_bulk_remove.clear();
        }
    }

    // Prune volumes confirm dialog (warns if wslcr_* exists in target session).
    let prune_session = default_write_session(ctx.session_filter, ctx.snapshot);
    let has_remote = ctx
        .snapshot
        .volumes
        .iter()
        .any(|(k, v)| k.session == prune_session && is_remote_volume(&v.name));
    let unsafe_prune = has_remote
        && (!prune_session.is_default()
            || !matches!(state.remote_status, RemoteStatus::Available { .. }));
    let prune_desc = if unsafe_prune {
        cpui::t!("volumes-unsafe-delete-desc", name = "wslcr_*").to_string()
    } else {
        cpui::t!("volumes-prune-desc", session = prune_session.display_name()).to_string()
    };
    if ui
        .alert_dialog(PRUNE_VOLUMES_DIALOG, cpui::t!("volumes-prune-title"))
        .description(prune_desc)
        .cancel(cpui::t!("action-cancel"))
        .confirm(cpui::t!("action-prune"))
        .danger()
        .confirmed()
    {
        ctx.pending_cmds.push(AppCommand::PruneVolumes {
            session: prune_session,
            all: state.volumes.prune_all,
            force_unsafe_raw: unsafe_prune,
        });
    }
}
