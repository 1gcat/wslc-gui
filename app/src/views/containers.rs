use std::collections::{BTreeMap, BTreeSet};

use cpui::{FileDialog, IconName, Sizing, Ui};
use wslc_core::COMPOSE_PROJECT_LABEL;
use wslc_driver::{ContainerSummary, ResourceKey};

use crate::state::{AppCommand, NavPage};
use crate::theme::SemanticColors;
use crate::views::container_dialogs::{IMPORT_DOCKER_RUN_DIALOG_ID, RUN_CONTAINER_DIALOG_ID};
use crate::views::{
    ViewContext, ViewsState, default_write_session, format_bytes, show_session_badge, state_tone,
};
use crate::widgets::{StatusTone, badge_pill, empty_state, status_dot};

const REMOVE_CONTAINER_DIALOG: &str = "remove-container-confirm";
const BULK_REMOVE_CONTAINERS_DIALOG: &str = "bulk-remove-containers-confirm";
const PRUNE_CONTAINERS_DIALOG: &str = "prune-containers-confirm";
const ATTACH_CONTAINER_DIALOG: &str = "attach-container-confirm";
const EXPORT_FILE_DIALOG: &str = "export-container-tar";

/// Sort modes available on the Containers view.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ContainerSort {
    #[default]
    Name,
    State,
    Image,
    Created,
    Size,
}

/// Ephemeral state for the Containers list view.
#[derive(Debug, Clone)]
pub struct ContainersViewState {
    pub search: String,
    pub show_stopped: bool,
    pub sort: ContainerSort,
    pub select_mode: bool,
    pub selected: BTreeSet<ResourceKey>,
    pub pending_remove: Option<ResourceKey>,
    pub pending_bulk_remove: Vec<ResourceKey>,
    pub remove_force: bool,
    pub pending_attach: Option<ResourceKey>,
    pub pending_export: Option<ResourceKey>,
    pub collapsed_groups: BTreeSet<String>,
}

impl Default for ContainersViewState {
    fn default() -> Self {
        Self {
            search: String::new(),
            show_stopped: true,
            sort: ContainerSort::Name,
            select_mode: false,
            selected: BTreeSet::new(),
            pending_remove: None,
            pending_bulk_remove: Vec::new(),
            remove_force: false,
            pending_attach: None,
            pending_export: None,
            collapsed_groups: BTreeSet::new(),
        }
    }
}

/// Renders the Containers view grouped by Compose Project vs Standalone, with search,
/// sort, Show Stopped toggle, Select bulk actions, and context-aware row actions.
pub fn render_containers(ui: &mut Ui<'_>, state: &mut ViewsState, ctx: &mut ViewContext<'_>) {
    let semantic = SemanticColors::palette();
    let is_dark = ui.theme().is_dark();
    let show_session = show_session_badge(ctx.snapshot);

    // Handle export tarball file dialog result.
    if let Some([path]) = ui.file_dialog_result(EXPORT_FILE_DIALOG)
        && let Some(key) = state.containers.pending_export.take()
    {
        ctx.pending_cmds.push(AppCommand::ExportContainer {
            key,
            output_path: path.clone(),
        });
    }

    // Header + action toolbar.
    ui.row().w_fill().items_center().gap(10).children(|ui| {
        ui.column().w(Sizing::FILL).gap(4).children(|ui| {
            ui.heading(cpui::t!("nav-containers"));
            ui.text(cpui::t!("containers-subtitle")).muted().text_sm();
        });
        if ui
            .button(cpui::t!("containers-run-btn"))
            .primary()
            .small()
            .icon(IconName::Plus)
            .clicked()
        {
            let target = default_write_session(ctx.session_filter, ctx.snapshot);
            state.run_form.reset_for_session(target);
            ui.open_dialog(RUN_CONTAINER_DIALOG_ID);
        }
        if ui
            .button(cpui::t!("containers-import-btn"))
            .outline()
            .small()
            .icon(IconName::Terminal)
            .clicked()
        {
            state.import_docker_run.error = None;
            ui.open_dialog(IMPORT_DOCKER_RUN_DIALOG_ID);
        }
        let select_label = if state.containers.select_mode {
            cpui::t!("action-done")
        } else {
            cpui::t!("action-select")
        };
        if ui
            .button(select_label)
            .outline()
            .small()
            .icon(IconName::SquareCheck)
            .clicked()
        {
            state.containers.select_mode = !state.containers.select_mode;
            if !state.containers.select_mode {
                state.containers.selected.clear();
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
            .button(cpui::t!("containers-prune-btn"))
            .outline()
            .small()
            .icon(IconName::Trash)
            .clicked()
        {
            ui.open_dialog(PRUNE_CONTAINERS_DIALOG);
        }
    });

    // Filter, show-stopped, and sort bar.
    let sort_options = [
        (ContainerSort::Name, cpui::t!("sort-name").to_string()),
        (ContainerSort::State, cpui::t!("sort-state").to_string()),
        (ContainerSort::Image, cpui::t!("sort-image").to_string()),
        (ContainerSort::Created, cpui::t!("sort-created").to_string()),
        (ContainerSort::Size, cpui::t!("sort-size").to_string()),
    ];
    ui.row().w_fill().gap(10).items_center().children(|ui| {
        ui.text_input(&mut state.containers.search)
            .placeholder(cpui::t!("containers-search-placeholder"))
            .small()
            .icon(IconName::Search)
            .w(280);
        ui.switch(
            &mut state.containers.show_stopped,
            cpui::t!("containers-show-stopped"),
        );
        ui.spacer();
        ui.text(cpui::t!("common-sort")).text_sm().muted();
        ui.select(&mut state.containers.sort, &sort_options)
            .small()
            .w(128);
    });

    // Filter + sort rows before rendering the bulk bar so selections never target hidden rows.
    let needle = state.containers.search.trim().to_ascii_lowercase();
    let mut rows: Vec<(ResourceKey, ContainerSummary)> = ctx
        .snapshot
        .containers
        .iter()
        .filter(|(k, c)| {
            if !ctx.session_filter.matches(&k.session) {
                return false;
            }
            if !state.containers.show_stopped && !c.state.is_running() {
                return false;
            }
            if !needle.is_empty() {
                let project = c
                    .labels
                    .get(COMPOSE_PROJECT_LABEL)
                    .map(String::as_str)
                    .unwrap_or("");
                let hay = format!(
                    "{} {} {} {} {}",
                    c.name,
                    c.id,
                    c.image,
                    project,
                    k.session.display_name()
                )
                .to_ascii_lowercase();
                if !hay.contains(&needle) {
                    return false;
                }
            }
            true
        })
        .map(|(k, c)| (k.clone(), c.clone()))
        .collect();

    sort_containers(&mut rows, state.containers.sort);

    let visible_keys: BTreeSet<ResourceKey> = rows.iter().map(|(k, _)| k.clone()).collect();
    state
        .containers
        .selected
        .retain(|k| visible_keys.contains(k));

    // Bulk action toolbar while Select mode is enabled.
    if state.containers.select_mode {
        let count = state.containers.selected.len();
        let selected_keys: Vec<ResourceKey> = state.containers.selected.iter().cloned().collect();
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
                    .button(cpui::t!("containers-bulk-start"))
                    .outline()
                    .small()
                    .icon(IconName::Play)
                    .disabled(count == 0)
                    .clicked()
                {
                    for key in &selected_keys {
                        if ctx
                            .snapshot
                            .containers
                            .get(key)
                            .is_some_and(|c| !c.state.is_running())
                        {
                            ctx.pending_cmds
                                .push(AppCommand::StartContainer(key.clone()));
                        }
                    }
                    state.containers.selected.clear();
                }
                if ui
                    .button(cpui::t!("containers-bulk-stop"))
                    .outline()
                    .small()
                    .icon(IconName::Stop)
                    .disabled(count == 0)
                    .clicked()
                {
                    for key in &selected_keys {
                        if ctx
                            .snapshot
                            .containers
                            .get(key)
                            .is_some_and(|c| c.state.is_running())
                        {
                            ctx.pending_cmds
                                .push(AppCommand::StopContainer(key.clone()));
                        }
                    }
                    state.containers.selected.clear();
                }
                if ui
                    .button(cpui::t!("containers-bulk-remove"))
                    .danger()
                    .small()
                    .icon(IconName::Trash)
                    .disabled(count == 0)
                    .clicked()
                {
                    state.containers.pending_bulk_remove = selected_keys;
                    ui.open_dialog(BULK_REMOVE_CONTAINERS_DIALOG);
                }
                if ui
                    .button(cpui::t!("action-clear"))
                    .ghost()
                    .small()
                    .disabled(count == 0)
                    .clicked()
                {
                    state.containers.selected.clear();
                }
            });
    }

    if rows.is_empty() {
        empty_state(
            ui,
            IconName::Package,
            cpui::t!("containers-empty-title"),
            cpui::t!("containers-empty-sub"),
        );
    } else {
        // Group into Compose projects vs Standalone.
        let mut compose_groups: BTreeMap<String, Vec<(ResourceKey, ContainerSummary)>> =
            BTreeMap::new();
        let mut standalone: Vec<(ResourceKey, ContainerSummary)> = Vec::new();
        for (key, summary) in rows {
            if let Some(project) = summary
                .labels
                .get(COMPOSE_PROJECT_LABEL)
                .map(|p| p.trim())
                .filter(|p| !p.is_empty())
            {
                compose_groups
                    .entry(project.to_owned())
                    .or_default()
                    .push((key, summary));
            } else {
                standalone.push((key, summary));
            }
        }

        for (project_name, members) in compose_groups {
            let group_key = format!("compose:{project_name}");
            render_group_card(
                ui,
                state,
                ctx,
                &group_key,
                &project_name,
                true,
                &members,
                show_session,
            );
        }

        if !standalone.is_empty() {
            let label = cpui::t!("containers-group-standalone").to_string();
            render_group_card(
                ui,
                state,
                ctx,
                "standalone",
                &label,
                false,
                &standalone,
                show_session,
            );
        }
    }

    // Confirm remove container dialog.
    if let Some(remove_key) = state.containers.pending_remove.clone() {
        let name = ctx
            .snapshot
            .containers
            .get(&remove_key)
            .map(|c| c.name.as_str())
            .unwrap_or(remove_key.id.as_str());
        if ui
            .alert_dialog(
                REMOVE_CONTAINER_DIALOG,
                cpui::t!("containers-remove-title", name = name),
            )
            .description(cpui::t!("containers-remove-desc"))
            .cancel(cpui::t!("action-cancel"))
            .confirm(cpui::t!("action-remove"))
            .danger()
            .confirmed()
        {
            ctx.pending_cmds.push(AppCommand::RemoveContainer {
                key: remove_key,
                force: state.containers.remove_force,
            });
            state.containers.pending_remove = None;
        }
    }

    // Confirm bulk remove containers dialog.
    if !state.containers.pending_bulk_remove.is_empty() {
        let count = state.containers.pending_bulk_remove.len();
        if ui
            .alert_dialog(
                BULK_REMOVE_CONTAINERS_DIALOG,
                cpui::t!("containers-bulk-remove-title", count = count),
            )
            .description(cpui::t!("containers-bulk-remove-desc"))
            .cancel(cpui::t!("action-cancel"))
            .confirm(cpui::t!("action-remove"))
            .danger()
            .confirmed()
        {
            for key in state.containers.pending_bulk_remove.drain(..) {
                let force = ctx
                    .snapshot
                    .containers
                    .get(&key)
                    .is_some_and(|c| c.state.is_running());
                ctx.pending_cmds
                    .push(AppCommand::RemoveContainer { key, force });
            }
            state.containers.selected.clear();
        }
    }

    // Confirm attach dialog.
    if let Some(attach_key) = state.containers.pending_attach.clone() {
        let name = ctx
            .snapshot
            .containers
            .get(&attach_key)
            .map(|c| c.name.as_str())
            .unwrap_or(attach_key.id.as_str());
        if ui
            .alert_dialog(
                ATTACH_CONTAINER_DIALOG,
                cpui::t!("containers-attach-title", name = name),
            )
            .description(cpui::t!("containers-attach-desc"))
            .cancel(cpui::t!("action-cancel"))
            .confirm(cpui::t!("action-attach"))
            .confirmed()
        {
            ctx.pending_cmds
                .push(AppCommand::AttachInteractive(attach_key));
            state.containers.pending_attach = None;
        }
    }

    // Confirm prune stopped containers dialog.
    let prune_session = default_write_session(ctx.session_filter, ctx.snapshot);
    if ui
        .alert_dialog(PRUNE_CONTAINERS_DIALOG, cpui::t!("containers-prune-title"))
        .description(cpui::t!(
            "containers-prune-desc",
            session = prune_session.display_name()
        ))
        .cancel(cpui::t!("action-cancel"))
        .confirm(cpui::t!("action-prune"))
        .danger()
        .confirmed()
    {
        ctx.pending_cmds.push(AppCommand::PruneContainers {
            session: prune_session,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn render_group_card(
    ui: &mut Ui<'_>,
    state: &mut ViewsState,
    ctx: &mut ViewContext<'_>,
    group_key: &str,
    group_title: &str,
    is_compose: bool,
    members: &[(ResourceKey, ContainerSummary)],
    show_session: bool,
) {
    let semantic = SemanticColors::palette();
    let is_dark = ui.theme().is_dark();
    let collapsed = state.containers.collapsed_groups.contains(group_key);

    ui.key(group_key, |ui| {
        ui.card().w_fill().p(12).gap(6).children(|ui| {
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                let chevron = if collapsed {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                };
                if ui
                    .button("")
                    .ghost()
                    .small()
                    .icon(chevron)
                    .icon_only()
                    .aria_label(group_title)
                    .tooltip(group_title)
                    .clicked()
                {
                    if collapsed {
                        state.containers.collapsed_groups.remove(group_key);
                    } else {
                        state
                            .containers
                            .collapsed_groups
                            .insert(group_key.to_owned());
                    }
                }
                if is_compose {
                    ui.icon(IconName::Cube).size(16).text_color(semantic.indigo);
                    badge_pill(
                        ui,
                        cpui::t!("containers-group-compose-badge"),
                        SemanticColors::pill_bg(semantic.indigo, is_dark),
                        SemanticColors::pill_fg(semantic.indigo, is_dark),
                    );
                }
                ui.text(group_title).font_semibold();
                badge_pill(
                    ui,
                    members.len().to_string(),
                    ui.theme().muted,
                    ui.theme().muted_foreground,
                );
                ui.spacer();

                if is_compose {
                    let any_stopped = members.iter().any(|(_, c)| !c.state.is_running());
                    let any_running = members.iter().any(|(_, c)| c.state.is_running());
                    if any_stopped {
                        let lbl = cpui::t!("action-start").to_string();
                        if ui
                            .button("")
                            .ghost()
                            .small()
                            .icon(IconName::Play)
                            .icon_only()
                            .aria_label(format!("{lbl} {group_title}"))
                            .tooltip(&lbl)
                            .clicked()
                        {
                            for (key, c) in members {
                                if !c.state.is_running() {
                                    ctx.pending_cmds
                                        .push(AppCommand::StartContainer(key.clone()));
                                }
                            }
                        }
                    }
                    if any_running {
                        let restart_lbl = cpui::t!("action-restart").to_string();
                        if ui
                            .button("")
                            .ghost()
                            .small()
                            .icon(IconName::Refresh)
                            .icon_only()
                            .aria_label(format!("{restart_lbl} {group_title}"))
                            .tooltip(&restart_lbl)
                            .clicked()
                        {
                            for (key, c) in members {
                                if c.state.is_running() {
                                    ctx.pending_cmds
                                        .push(AppCommand::RestartContainer(key.clone()));
                                }
                            }
                        }
                        let stop_lbl = cpui::t!("action-stop").to_string();
                        if ui
                            .button("")
                            .ghost()
                            .small()
                            .icon(IconName::Stop)
                            .icon_only()
                            .aria_label(format!("{stop_lbl} {group_title}"))
                            .tooltip(&stop_lbl)
                            .clicked()
                        {
                            for (key, c) in members {
                                if c.state.is_running() {
                                    ctx.pending_cmds
                                        .push(AppCommand::StopContainer(key.clone()));
                                }
                            }
                        }
                    }
                }
            });

            if !collapsed {
                ui.separator();
                for (key, container) in members {
                    render_container_row(ui, state, ctx, key, container, show_session);
                }
            }
        });
    });
}

fn render_container_row(
    ui: &mut Ui<'_>,
    state: &mut ViewsState,
    ctx: &mut ViewContext<'_>,
    key: &ResourceKey,
    container: &ContainerSummary,
    show_session: bool,
) {
    let semantic = SemanticColors::palette();
    let is_dark = ui.theme().is_dark();
    let is_running = container.state.is_running();
    let display_name = if container.name.trim().is_empty() {
        container.id.chars().take(12).collect::<String>()
    } else {
        container.name.clone()
    };
    let ports_text = if container.ports.is_empty() {
        "—".to_owned()
    } else {
        container
            .ports
            .iter()
            .filter_map(|p| match (p.host_port, p.container_port) {
                (Some(h), Some(c)) => Some(format!(":{h}→{c}")),
                (Some(h), None) => Some(format!(":{h}")),
                (None, Some(c)) => Some(format!("{c}/{}", p.protocol)),
                (None, None) => None,
            })
            .take(2)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let size_text = container
        .size_bytes
        .map(format_bytes)
        .unwrap_or_else(|| "—".to_owned());

    ui.key(key, |ui| {
        ui.row()
            .w_fill()
            .px(6)
            .py(6)
            .gap(8)
            .items_center()
            .children(|ui| {
                if state.containers.select_mode {
                    let mut checked = state.containers.selected.contains(key);
                    let aria = cpui::t!("containers-select-item", name = display_name.as_str())
                        .to_string();
                    if ui.checkbox(&mut checked, "").aria_label(aria).changed() {
                        if checked {
                            state.containers.selected.insert(key.clone());
                        } else {
                            state.containers.selected.remove(key);
                        }
                    }
                }

                status_dot(ui, state_tone(container.state));
                if ui
                    .button(&display_name)
                    .ghost()
                    .small()
                    .aria_label(&display_name)
                    .clicked()
                {
                    state.detail.select(key.clone());
                    *ctx.navigate_to = Some(NavPage::ContainerDetail(key.clone()));
                }
                ui.text(&container.image)
                    .text_sm()
                    .muted()
                    .truncate()
                    .w(Sizing::FILL);
                ui.text(ports_text)
                    .mono()
                    .text_sm()
                    .text_color(semantic.cyan)
                    .tabular_nums(true)
                    .w(110)
                    .truncate();
                if show_session {
                    badge_pill(
                        ui,
                        key.session.display_name(),
                        ui.theme().muted,
                        ui.theme().muted_foreground,
                    );
                }
                ui.text(size_text)
                    .mono()
                    .text_sm()
                    .muted()
                    .tabular_nums(true)
                    .w(74);

                let pill_hue = match state_tone(container.state) {
                    StatusTone::Running => semantic.emerald,
                    StatusTone::Starting | StatusTone::Warning => semantic.amber,
                    StatusTone::Error => semantic.rose,
                    _ => semantic.slate_muted,
                };
                badge_pill(
                    ui,
                    container.state.to_string(),
                    SemanticColors::pill_bg(pill_hue, is_dark),
                    SemanticColors::pill_fg(pill_hue, is_dark),
                );

                // Strictly context-aware inline actions: hide inapplicable buttons.
                if is_running {
                    let stop_lbl = cpui::t!("action-stop").to_string();
                    if ui
                        .button("")
                        .ghost()
                        .small()
                        .icon(IconName::Stop)
                        .icon_only()
                        .aria_label(&stop_lbl)
                        .tooltip(&stop_lbl)
                        .clicked()
                    {
                        ctx.pending_cmds
                            .push(AppCommand::StopContainer(key.clone()));
                    }
                    let restart_lbl = cpui::t!("action-restart").to_string();
                    if ui
                        .button("")
                        .ghost()
                        .small()
                        .icon(IconName::Refresh)
                        .icon_only()
                        .aria_label(&restart_lbl)
                        .tooltip(&restart_lbl)
                        .clicked()
                    {
                        ctx.pending_cmds
                            .push(AppCommand::RestartContainer(key.clone()));
                    }
                    let term_lbl = cpui::t!("action-terminal").to_string();
                    if ui
                        .button("")
                        .ghost()
                        .small()
                        .icon(IconName::Terminal)
                        .icon_only()
                        .aria_label(&term_lbl)
                        .tooltip(&term_lbl)
                        .clicked()
                    {
                        ctx.pending_cmds.push(AppCommand::ExecInteractive {
                            key: key.clone(),
                            shell_cmd: vec!["sh".to_owned()],
                        });
                    }
                } else {
                    let start_lbl = cpui::t!("action-start").to_string();
                    if ui
                        .button("")
                        .ghost()
                        .small()
                        .icon(IconName::Play)
                        .icon_only()
                        .aria_label(&start_lbl)
                        .tooltip(&start_lbl)
                        .clicked()
                    {
                        ctx.pending_cmds
                            .push(AppCommand::StartContainer(key.clone()));
                    }
                }

                // Overflow menu with secondary context-aware actions.
                let more_lbl = cpui::t!("common-more-actions").to_string();
                let more_btn = ui
                    .button("")
                    .ghost()
                    .small()
                    .icon(IconName::More)
                    .icon_only()
                    .aria_label(&more_lbl)
                    .tooltip(&more_lbl)
                    .response();
                ui.popover(&more_btn).children(|ui| {
                    ui.column().min_w(168).gap(2).p(4).children(|ui| {
                        if ui
                            .menu_item(cpui::t!("action-inspect"))
                            .icon(IconName::Info)
                            .clicked()
                        {
                            state.detail.select(key.clone());
                            *ctx.navigate_to = Some(NavPage::ContainerDetail(key.clone()));
                            ui.close_popover();
                        }
                        if is_running {
                            if ui
                                .menu_item(cpui::t!("action-attach"))
                                .icon(IconName::Link)
                                .clicked()
                            {
                                state.containers.pending_attach = Some(key.clone());
                                ui.open_dialog(ATTACH_CONTAINER_DIALOG);
                                ui.close_popover();
                            }
                            if ui
                                .menu_item(cpui::t!("action-kill"))
                                .icon(IconName::Ban)
                                .danger()
                                .clicked()
                            {
                                ctx.pending_cmds
                                    .push(AppCommand::KillContainer(key.clone()));
                                ui.close_popover();
                            }
                        }
                        if ui
                            .menu_item(cpui::t!("action-export"))
                            .icon(IconName::Download)
                            .clicked()
                        {
                            state.containers.pending_export = Some(key.clone());
                            ui.show_file_dialog(
                                EXPORT_FILE_DIALOG,
                                FileDialog::save_file()
                                    .title(cpui::t!("containers-export-title").to_string())
                                    .file_name(format!("{display_name}.tar"))
                                    .filter("TAR Archive", &["tar"]),
                            );
                            ui.close_popover();
                        }
                        ui.menu_separator();
                        if ui
                            .menu_item(cpui::t!("action-remove"))
                            .icon(IconName::Trash)
                            .danger()
                            .clicked()
                        {
                            state.containers.pending_remove = Some(key.clone());
                            state.containers.remove_force = is_running;
                            ui.open_dialog(REMOVE_CONTAINER_DIALOG);
                            ui.close_popover();
                        }
                    });
                });
            });
    });
}

fn sort_containers(rows: &mut [(ResourceKey, ContainerSummary)], sort: ContainerSort) {
    rows.sort_by(|(ka, a), (kb, b)| {
        let ord = match sort {
            ContainerSort::Name => a
                .name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase()),
            ContainerSort::State => b
                .state
                .is_running()
                .cmp(&a.state.is_running())
                .then_with(|| a.state.to_string().cmp(&b.state.to_string())),
            ContainerSort::Image => a
                .image
                .to_ascii_lowercase()
                .cmp(&b.image.to_ascii_lowercase()),
            ContainerSort::Created => b.created_at.cmp(&a.created_at),
            ContainerSort::Size => b.size_bytes.cmp(&a.size_bytes),
        };
        ord.then_with(|| ka.cmp(kb))
    });
}
