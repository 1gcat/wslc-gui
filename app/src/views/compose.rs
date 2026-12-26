use std::collections::BTreeMap;

use cpui::{FileDialog, IconName, Sizing, Ui};
use wslc_core::{COMPOSE_PROJECT_LABEL, CompatibilityReview, ComposeProjectRecord, ReviewSeverity};
use wslc_driver::{SessionTarget, is_remote_volume};

use crate::state::AppCommand;
use crate::theme::SemanticColors;
use crate::views::{
    ViewContext, ViewsState, default_write_session, form_row, session_picker_row,
    show_session_badge,
};
use crate::widgets::{badge_pill, empty_state};

const COMPOSE_FILE_PICKER: &str = "compose-import-file-picker";
const COMPOSE_REVIEW_DIALOG: &str = "compose-review-dialog";
const COMPOSE_DOWN_DIALOG: &str = "compose-down-confirm";
const COMPOSE_REMOVE_DIALOG: &str = "compose-remove-dialog";

/// Ephemeral UI state for the Compose view.
#[derive(Debug, Clone, Default)]
pub struct ComposeViewState {
    pub import_session: SessionTarget,
    pub import_session_initialized: bool,
    pub import_name: String,
    pub import_error: Option<String>,
    pub review_target: Option<(SessionTarget, String)>,
    pub review_loading: bool,
    pub review_data: Option<CompatibilityReview>,
    pub review_error: Option<String>,
    pub review_dialog_pending_open: bool,
    pub preseeded_reviews: BTreeMap<(SessionTarget, String), CompatibilityReview>,
    pub pending_down: Option<(SessionTarget, String)>,
    pub pending_remove: Option<(SessionTarget, String)>,
    pub remove_delete_volumes: bool,
    pub busy_project: Option<(SessionTarget, String)>,
}

/// Renders the Compose view with file picker import, project lifecycle controls,
/// Compatibility Review modal (blocking Apply when `has_blockers`), Down confirm,
/// and Remove dialog with `delete_volumes` checkbox & `wslcr_*` safety warning.
pub fn render_compose(ui: &mut Ui<'_>, state: &mut ViewsState, ctx: &mut ViewContext<'_>) {
    let semantic = SemanticColors::palette();
    let is_dark = ui.theme().is_dark();
    let show_session = show_session_badge(ctx.snapshot);

    if !state.compose.import_session_initialized {
        state.compose.import_session = default_write_session(ctx.session_filter, ctx.snapshot);
        state.compose.import_session_initialized = true;
    }

    if let Some([file]) = ui.file_dialog_result(COMPOSE_FILE_PICKER) {
        let name = state.compose.import_name.trim();
        let project_name = if name.is_empty() {
            None
        } else {
            Some(name.to_owned())
        };
        state.compose.import_error = None;
        ctx.pending_cmds.push(AppCommand::ComposeImportFile {
            path: file.to_path_buf(),
            project_name,
            session: state.compose.import_session.clone(),
        });
        state.compose.import_name.clear();
    }

    if state.compose.review_dialog_pending_open {
        state.compose.review_dialog_pending_open = false;
        ui.open_dialog(COMPOSE_REVIEW_DIALOG);
    }

    // Header + import bar.
    ui.row().w_fill().items_center().gap(8).children(|ui| {
        ui.column().w(Sizing::FILL).gap(4).children(|ui| {
            ui.heading(cpui::t!("nav-compose"));
            ui.text(cpui::t!("compose-subtitle")).muted().text_sm();
        });
        if ui
            .button(cpui::t!("action-refresh"))
            .outline()
            .small()
            .icon(IconName::Refresh)
            .clicked()
        {
            ctx.pending_cmds.push(AppCommand::Refresh);
        }
    });

    ui.card().w_fill().p(14).gap(10).children(|ui| {
        ui.text(cpui::t!("compose-import-title")).font_semibold();
        session_picker_row(ui, ctx.snapshot, &mut state.compose.import_session);
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            ui.text_input(&mut state.compose.import_name)
                .placeholder(cpui::t!("compose-import-name-placeholder"))
                .small()
                .w(240);
            if ui
                .button(cpui::t!("compose-import-btn"))
                .primary()
                .small()
                .icon(IconName::FileDocker)
                .clicked()
            {
                let filter_label = cpui::t!("compose-file-filter").to_string();
                ui.show_file_dialog(
                    COMPOSE_FILE_PICKER,
                    FileDialog::open_file()
                        .title(cpui::t!("compose-import-btn").to_string())
                        .filter(filter_label, &["yml", "yaml"]),
                );
            }
        });
        if let Some(err) = &state.compose.import_error {
            let danger = ui.theme().danger;
            ui.text(err).text_sm().text_color(danger);
        }
    });

    let projects: Vec<ComposeProjectRecord> = ctx
        .snapshot
        .compose_projects
        .iter()
        .filter(|p| ctx.session_filter.matches(&p.session))
        .cloned()
        .collect();

    if projects.is_empty() {
        empty_state(
            ui,
            IconName::Cube,
            cpui::t!("compose-empty-title"),
            cpui::t!("compose-empty-sub"),
        );
    } else {
        for project in projects {
            let key = (project.session.clone(), project.name.clone());
            let is_busy = state.compose.busy_project.as_ref() == Some(&key);
            let matching_containers: Vec<_> = ctx
                .snapshot
                .containers
                .iter()
                .filter(|(ck, c)| {
                    ck.session == project.session
                        && c.labels.get(COMPOSE_PROJECT_LABEL) == Some(&project.name)
                })
                .collect();
            let total_live = matching_containers.len();
            let running_live = matching_containers
                .iter()
                .filter(|(_, c)| c.state.is_running())
                .count();
            let service_names: Vec<&str> =
                project.spec.services.keys().map(String::as_str).collect();
            let services_summary = if service_names.is_empty() {
                cpui::t!("compose-no-services").to_string()
            } else {
                service_names.join(", ")
            };
            let status_color = if running_live > 0 && running_live == total_live {
                semantic.emerald
            } else if running_live > 0 {
                semantic.amber
            } else {
                semantic.slate_muted
            };

            ui.key(&key, |ui| {
                ui.card().w_fill().p(14).gap(10).children(|ui| {
                    ui.row().w_fill().items_center().gap(8).children(|ui| {
                        ui.icon(IconName::Cube).size(18).text_color(semantic.indigo);
                        ui.text(&project.name).font_semibold();
                        if show_session {
                            badge_pill(
                                ui,
                                project.session.display_name(),
                                ui.theme().muted,
                                ui.theme().muted_foreground,
                            );
                        }
                        badge_pill(
                            ui,
                            cpui::t!(
                                "compose-running-summary",
                                running = running_live,
                                total = if total_live > 0 {
                                    total_live
                                } else {
                                    project.spec.services.len()
                                }
                            ),
                            SemanticColors::pill_bg(status_color, is_dark),
                            SemanticColors::pill_fg(status_color, is_dark),
                        );
                        ui.spacer();
                        if is_busy {
                            ui.spinner();
                        }
                    });

                    ui.column().w_fill().gap(2).children(|ui| {
                        ui.text(project.source_path.display().to_string())
                            .mono()
                            .text_sm()
                            .muted()
                            .truncate();
                        ui.text(cpui::t!(
                            "compose-services-summary",
                            services = services_summary
                        ))
                        .text_sm()
                        .muted();
                    });

                    ui.row().w_fill().gap(6).items_center().children(|ui| {
                        if ui
                            .button(cpui::t!("compose-action-review-up"))
                            .primary()
                            .small()
                            .icon(IconName::Play)
                            .disabled(is_busy)
                            .clicked()
                        {
                            state.compose.review_target = Some(key.clone());
                            state.compose.review_error = None;
                            if let Some(preseeded) =
                                state.compose.preseeded_reviews.get(&key).cloned()
                            {
                                state.compose.review_loading = false;
                                state.compose.review_data = Some(preseeded);
                            } else {
                                state.compose.review_loading = true;
                                state.compose.review_data = None;
                                ctx.pending_cmds.push(AppCommand::ComposeReview {
                                    session: project.session.clone(),
                                    name: project.name.clone(),
                                });
                            }
                            ui.open_dialog(COMPOSE_REVIEW_DIALOG);
                        }
                        if ui
                            .button(cpui::t!("action-stop"))
                            .outline()
                            .small()
                            .icon(IconName::Stop)
                            .disabled(is_busy)
                            .clicked()
                        {
                            state.compose.busy_project = Some(key.clone());
                            ctx.pending_cmds.push(AppCommand::ComposeStop {
                                session: project.session.clone(),
                                name: project.name.clone(),
                            });
                        }
                        if ui
                            .button(cpui::t!("action-restart"))
                            .outline()
                            .small()
                            .icon(IconName::Refresh)
                            .disabled(is_busy)
                            .clicked()
                        {
                            state.compose.busy_project = Some(key.clone());
                            ctx.pending_cmds.push(AppCommand::ComposeRestart {
                                session: project.session.clone(),
                                name: project.name.clone(),
                            });
                        }
                        if ui
                            .button(cpui::t!("compose-action-rebuild"))
                            .outline()
                            .small()
                            .icon(IconName::Layers)
                            .disabled(is_busy)
                            .clicked()
                        {
                            state.compose.busy_project = Some(key.clone());
                            ctx.pending_cmds.push(AppCommand::ComposeRebuild {
                                session: project.session.clone(),
                                name: project.name.clone(),
                            });
                        }
                        if ui
                            .button(cpui::t!("compose-action-down"))
                            .outline()
                            .small()
                            .disabled(is_busy)
                            .clicked()
                        {
                            state.compose.pending_down = Some(key.clone());
                            ui.open_dialog(COMPOSE_DOWN_DIALOG);
                        }
                        ui.spacer();
                        if ui
                            .button(cpui::t!("action-remove"))
                            .danger()
                            .outline()
                            .small()
                            .icon(IconName::Trash)
                            .disabled(is_busy)
                            .clicked()
                        {
                            state.compose.pending_remove = Some(key.clone());
                            state.compose.remove_delete_volumes = false;
                            ui.open_dialog(COMPOSE_REMOVE_DIALOG);
                        }
                    });
                });
            });
        }
    }

    render_review_dialog(ui, state, ctx);
    render_down_dialog(ui, state, ctx);
    render_remove_dialog(ui, state, ctx);
}

fn render_review_dialog(ui: &mut Ui<'_>, state: &mut ViewsState, ctx: &mut ViewContext<'_>) {
    let semantic = SemanticColors::palette();
    let is_dark = ui.theme().is_dark();
    let mut close_review = false;
    let project_label = state
        .compose
        .review_target
        .as_ref()
        .map(|(s, n)| format!("{n} ({})", s.display_name()))
        .unwrap_or_default();

    ui.dialog(COMPOSE_REVIEW_DIALOG)
        .title(cpui::t!("compose-review-title"))
        .children(|ui| {
            ui.column().w_fill().gap(12).children(|ui| {
                if !project_label.is_empty() {
                    ui.text(project_label).mono().text_sm().muted();
                }

                if state.compose.review_loading {
                    ui.row().gap(8).items_center().children(|ui| {
                        ui.spinner();
                        ui.text(cpui::t!("common-loading")).text_sm().muted();
                    });
                } else if let Some(err) = &state.compose.review_error {
                    let danger = ui.theme().danger;
                    ui.text(err).text_sm().text_color(danger);
                } else if let Some(review) = &state.compose.review_data {
                    let (mut supported, mut approximated, mut ignored, mut blocked) = (0, 0, 0, 0);
                    for item in &review.items {
                        match item.severity {
                            ReviewSeverity::Supported => supported += 1,
                            ReviewSeverity::Approximated => approximated += 1,
                            ReviewSeverity::Ignored => ignored += 1,
                            ReviewSeverity::Blocked => blocked += 1,
                        }
                    }

                    ui.row().w_fill().gap(6).items_center().children(|ui| {
                        badge_pill(
                            ui,
                            cpui::t!("compose-sev-blocked-count", count = blocked),
                            SemanticColors::pill_bg(semantic.rose, is_dark),
                            SemanticColors::pill_fg(semantic.rose, is_dark),
                        );
                        badge_pill(
                            ui,
                            cpui::t!("compose-sev-approx-count", count = approximated),
                            SemanticColors::pill_bg(semantic.amber, is_dark),
                            SemanticColors::pill_fg(semantic.amber, is_dark),
                        );
                        badge_pill(
                            ui,
                            cpui::t!("compose-sev-ignored-count", count = ignored),
                            ui.theme().muted,
                            ui.theme().muted_foreground,
                        );
                        badge_pill(
                            ui,
                            cpui::t!("compose-sev-supported-count", count = supported),
                            SemanticColors::pill_bg(semantic.emerald, is_dark),
                            SemanticColors::pill_fg(semantic.emerald, is_dark),
                        );
                    });

                    if review.has_blockers {
                        ui.row()
                            .w_fill()
                            .p(10)
                            .gap(8)
                            .items_center()
                            .rounded_sm()
                            .bg(SemanticColors::pill_bg(semantic.rose, is_dark))
                            .border(1, semantic.rose)
                            .children(|ui| {
                                ui.icon(IconName::Warning)
                                    .size(16)
                                    .text_color(semantic.rose);
                                ui.text(cpui::t!("compose-review-blocked-banner"))
                                    .text_sm()
                                    .font_medium();
                            });
                    }

                    let mut sorted_items = review.items.clone();
                    sorted_items.sort_by_key(|item| match item.severity {
                        ReviewSeverity::Blocked => 0,
                        ReviewSeverity::Approximated => 1,
                        ReviewSeverity::Ignored => 2,
                        ReviewSeverity::Supported => 3,
                    });

                    let muted_bg = ui.theme().muted;
                    ui.scroll()
                        .w_fill()
                        .h(260)
                        .scrollbar_gutter()
                        .p(8)
                        .gap(6)
                        .rounded_sm()
                        .bg(muted_bg)
                        .bordered()
                        .children(|ui| {
                            if sorted_items.is_empty() {
                                ui.text(cpui::t!("compose-review-clean")).text_sm().muted();
                            } else {
                                for (idx, item) in sorted_items.iter().enumerate() {
                                    let (label, color) = match item.severity {
                                        ReviewSeverity::Blocked => (
                                            cpui::t!("compose-sev-blocked").to_string(),
                                            semantic.rose,
                                        ),
                                        ReviewSeverity::Approximated => (
                                            cpui::t!("compose-sev-approximated").to_string(),
                                            semantic.amber,
                                        ),
                                        ReviewSeverity::Ignored => (
                                            cpui::t!("compose-sev-ignored").to_string(),
                                            semantic.slate_muted,
                                        ),
                                        ReviewSeverity::Supported => (
                                            cpui::t!("compose-sev-supported").to_string(),
                                            semantic.emerald,
                                        ),
                                    };
                                    ui.key(idx, |ui| {
                                        ui.row().w_fill().gap(8).items_center().children(|ui| {
                                            badge_pill(
                                                ui,
                                                label,
                                                SemanticColors::pill_bg(color, is_dark),
                                                SemanticColors::pill_fg(color, is_dark),
                                            );
                                            ui.column().w(Sizing::FILL).gap(1).children(|ui| {
                                                ui.text(format!("{}.{}", item.scope, item.key))
                                                    .mono()
                                                    .text_sm()
                                                    .font_medium();
                                                ui.text(&item.message).text_sm().muted();
                                            });
                                        });
                                    });
                                }
                            }
                        });
                }

                let apply_disabled = state.compose.review_loading
                    || state.compose.review_error.is_some()
                    || state
                        .compose
                        .review_data
                        .as_ref()
                        .is_none_or(|r| r.has_blockers);

                ui.row().w_fill().gap(8).children(|ui| {
                    ui.spacer();
                    if ui
                        .button(cpui::t!("action-cancel"))
                        .outline()
                        .small()
                        .clicked()
                    {
                        close_review = true;
                    }
                    if ui
                        .button(cpui::t!("compose-action-apply-up"))
                        .primary()
                        .small()
                        .icon(IconName::Play)
                        .disabled(apply_disabled)
                        .clicked()
                    {
                        if let Some((session, name)) = state.compose.review_target.clone() {
                            state.compose.busy_project = Some((session.clone(), name.clone()));
                            ctx.pending_cmds
                                .push(AppCommand::ComposeUp { session, name });
                        }
                        close_review = true;
                    }
                });
            });
        });

    if close_review {
        ui.close_dialog(COMPOSE_REVIEW_DIALOG);
    }
}

fn render_down_dialog(ui: &mut Ui<'_>, state: &mut ViewsState, ctx: &mut ViewContext<'_>) {
    if let Some((session, name)) = state.compose.pending_down.clone() {
        let confirmed = ui
            .alert_dialog(
                COMPOSE_DOWN_DIALOG,
                cpui::t!("compose-down-title", name = name.as_str()),
            )
            .description(cpui::t!("compose-down-desc"))
            .cancel(cpui::t!("action-cancel"))
            .confirm(cpui::t!("compose-action-down"))
            .confirmed();
        if confirmed {
            state.compose.busy_project = Some((session.clone(), name.clone()));
            ctx.pending_cmds
                .push(AppCommand::ComposeDown { session, name });
            state.compose.pending_down = None;
        } else if ui.dialog_dismissed(COMPOSE_DOWN_DIALOG) {
            state.compose.pending_down = None;
        }
    }
}

fn render_remove_dialog(ui: &mut Ui<'_>, state: &mut ViewsState, ctx: &mut ViewContext<'_>) {
    let semantic = SemanticColors::palette();
    let is_dark = ui.theme().is_dark();
    let Some((session, name)) = state.compose.pending_remove.clone() else {
        return;
    };

    let has_wslcr_volume = ctx
        .snapshot
        .compose_projects
        .iter()
        .find(|p| p.session == session && p.name == name)
        .is_some_and(|project| {
            let declared_remote = project.spec.volumes.iter().any(|(k, v)| {
                let resolved = v.resolved_name(&project.name, k);
                is_remote_volume(k) || is_remote_volume(&resolved)
            });
            let labeled_remote = ctx.snapshot.volumes.iter().any(|(vk, v)| {
                vk.session == session
                    && is_remote_volume(&v.name)
                    && v.labels.get(COMPOSE_PROJECT_LABEL) == Some(&name)
            });
            declared_remote || labeled_remote
        });

    let mut close_remove = false;
    ui.dialog(COMPOSE_REMOVE_DIALOG)
        .title(cpui::t!("compose-remove-title", name = name.as_str()))
        .children(|ui| {
            ui.column().w(440).gap(12).children(|ui| {
                ui.text(cpui::t!("compose-remove-desc")).text_sm().muted();

                form_row(ui, cpui::t!("compose-remove-volumes-label"), |ui| {
                    ui.checkbox(
                        &mut state.compose.remove_delete_volumes,
                        cpui::t!("compose-remove-delete-volumes"),
                    );
                });

                if state.compose.remove_delete_volumes {
                    let banner_color = if has_wslcr_volume {
                        semantic.rose
                    } else {
                        semantic.amber
                    };
                    let msg = if has_wslcr_volume {
                        cpui::t!("compose-remove-wslcr-warning")
                    } else {
                        cpui::t!("compose-remove-volumes-caution")
                    };
                    ui.row()
                        .w_fill()
                        .p(10)
                        .gap(8)
                        .items_center()
                        .rounded_sm()
                        .bg(SemanticColors::pill_bg(banner_color, is_dark))
                        .border(1, banner_color)
                        .children(|ui| {
                            ui.icon(IconName::Warning).size(16).text_color(banner_color);
                            ui.text(msg).text_sm();
                        });
                }

                ui.row().w_fill().gap(8).children(|ui| {
                    ui.spacer();
                    if ui
                        .button(cpui::t!("action-cancel"))
                        .outline()
                        .small()
                        .clicked()
                    {
                        close_remove = true;
                        state.compose.pending_remove = None;
                    }
                    if ui
                        .button(cpui::t!("action-remove"))
                        .danger()
                        .small()
                        .icon(IconName::Trash)
                        .clicked()
                    {
                        state.compose.busy_project = Some((session.clone(), name.clone()));
                        ctx.pending_cmds.push(AppCommand::ComposeRemove {
                            session,
                            name,
                            delete_volumes: state.compose.remove_delete_volumes,
                        });
                        close_remove = true;
                        state.compose.pending_remove = None;
                    }
                });
            });
        });

    if close_remove {
        ui.close_dialog(COMPOSE_REMOVE_DIALOG);
    } else if ui.dialog_dismissed(COMPOSE_REMOVE_DIALOG) {
        state.compose.pending_remove = None;
    }
}
