use std::collections::BTreeSet;

use cpui::{FileDialog, IconName, Sizing, Ui};
use wslc_driver::{ImageSummary, ResourceKey};

use crate::state::AppCommand;
use crate::tasks::render_active_pulls_banner;
use crate::theme::SemanticColors;
use crate::views::container_dialogs::RUN_CONTAINER_DIALOG_ID;
use crate::views::image_dialogs::{
    BUILD_IMAGE_DIALOG_ID, IMPORT_IMAGE_DIALOG_ID, PRUNE_IMAGES_DIALOG_ID, PULL_IMAGE_DIALOG_ID,
    PUSH_IMAGE_DIALOG_ID, SAVE_IMAGE_DIALOG_ID, TAG_IMAGE_DIALOG_ID,
};
use crate::views::{
    ViewContext, ViewsState, default_write_session, format_bytes, format_created, format_short_id,
    open_inspect_modal, show_session_badge,
};
use crate::widgets::{badge_pill, empty_state};

const REMOVE_IMAGE_DIALOG: &str = "remove-image-confirm";
const BULK_REMOVE_IMAGES_DIALOG: &str = "bulk-remove-images-confirm";
const LOAD_IMAGE_FILE_DIALOG: &str = "load-image-tar-file";

/// Ephemeral UI state for the Images view.
#[derive(Debug, Clone, Default)]
pub struct ImagesViewState {
    pub search: String,
    pub select_mode: bool,
    pub selected: BTreeSet<ResourceKey>,
    pub pending_remove: Option<ResourceKey>,
    pub pending_bulk_remove: Vec<ResourceKey>,
    pub remove_force: bool,
}

/// Renders the Images list view with search, bulk Select remove, capability-gated digests,
/// and per-row Run / Tag / Push / Save / Inspect / Remove actions.
pub fn render_images(ui: &mut Ui<'_>, state: &mut ViewsState, ctx: &mut ViewContext<'_>) {
    let show_session = show_session_badge(ctx.snapshot);
    let show_digests = ctx.snapshot.capabilities.supports_image_digests();

    if let Some([path]) = ui.file_dialog_result(LOAD_IMAGE_FILE_DIALOG) {
        let session = default_write_session(ctx.session_filter, ctx.snapshot);
        ctx.pending_cmds.push(AppCommand::LoadImage {
            session,
            input_path: path.clone(),
        });
    }

    // Header + action toolbar.
    ui.row().w_fill().items_center().gap(8).children(|ui| {
        ui.column().w(Sizing::FILL).gap(4).children(|ui| {
            ui.heading(cpui::t!("nav-images"));
            ui.text(cpui::t!("images-subtitle")).muted().text_sm();
        });
        if ui
            .button(cpui::t!("images-pull-btn"))
            .primary()
            .small()
            .icon(IconName::Download)
            .clicked()
        {
            state.pull_form.session = default_write_session(ctx.session_filter, ctx.snapshot);
            state.pull_form.error = None;
            ui.open_dialog(PULL_IMAGE_DIALOG_ID);
        }
        if ui
            .button(cpui::t!("images-build-btn"))
            .outline()
            .small()
            .icon(IconName::FileDocker)
            .clicked()
        {
            state.build_form.session = default_write_session(ctx.session_filter, ctx.snapshot);
            state.build_form.error = None;
            ui.open_dialog(BUILD_IMAGE_DIALOG_ID);
        }
        if ui
            .button(cpui::t!("images-load-btn"))
            .outline()
            .small()
            .icon(IconName::Upload)
            .clicked()
        {
            ui.show_file_dialog(
                LOAD_IMAGE_FILE_DIALOG,
                FileDialog::open_file()
                    .title(cpui::t!("images-load-title").to_string())
                    .filter("TAR Archive", &["tar", "tar.gz", "tgz"]),
            );
        }
        if ui
            .button(cpui::t!("images-import-btn"))
            .outline()
            .small()
            .icon(IconName::Archive)
            .clicked()
        {
            state.import_image_form.session =
                default_write_session(ctx.session_filter, ctx.snapshot);
            state.import_image_form.error = None;
            ui.open_dialog(IMPORT_IMAGE_DIALOG_ID);
        }
        let select_lbl = if state.images.select_mode {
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
            state.images.select_mode = !state.images.select_mode;
            if !state.images.select_mode {
                state.images.selected.clear();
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
            ui.open_dialog(PRUNE_IMAGES_DIALOG_ID);
        }
    });

    ui.row().w_fill().gap(10).items_center().children(|ui| {
        ui.text_input(&mut state.images.search)
            .placeholder(cpui::t!("images-search-placeholder"))
            .icon(IconName::Search)
            .small()
            .w(280);
    });

    // Live pull progress banner (running & un-dismissed recent pulls).
    render_active_pulls_banner(ui, &mut state.tasks, ctx.pending_cmds);

    let needle = state.images.search.trim().to_ascii_lowercase();
    let rows: Vec<(ResourceKey, ImageSummary)> = ctx
        .snapshot
        .images
        .iter()
        .filter(|(k, img)| {
            if !ctx.session_filter.matches(&k.session) {
                return false;
            }
            if !needle.is_empty() {
                let hay = format!(
                    "{} {} {} {} {}",
                    img.repository,
                    img.tag,
                    img.id,
                    img.digest.as_deref().unwrap_or(""),
                    k.session.display_name()
                )
                .to_ascii_lowercase();
                if !hay.contains(&needle) {
                    return false;
                }
            }
            true
        })
        .map(|(k, img)| (k.clone(), img.clone()))
        .collect();

    let visible_keys: BTreeSet<ResourceKey> = rows.iter().map(|(k, _)| k.clone()).collect();
    state.images.selected.retain(|k| visible_keys.contains(k));

    // Bulk bar.
    if state.images.select_mode {
        let count = state.images.selected.len();
        let selected_keys: Vec<ResourceKey> = state.images.selected.iter().cloned().collect();
        let semantic = SemanticColors::palette();
        let is_dark = ui.theme().is_dark();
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
                    .button(cpui::t!("images-bulk-remove"))
                    .danger()
                    .small()
                    .icon(IconName::Trash)
                    .disabled(count == 0)
                    .clicked()
                {
                    state.images.pending_bulk_remove = selected_keys;
                    ui.open_dialog(BULK_REMOVE_IMAGES_DIALOG);
                }
                if ui
                    .button(cpui::t!("action-clear"))
                    .ghost()
                    .small()
                    .disabled(count == 0)
                    .clicked()
                {
                    state.images.selected.clear();
                }
            });
    }

    if rows.is_empty() {
        empty_state(
            ui,
            IconName::Layers,
            cpui::t!("images-empty-title"),
            cpui::t!("images-empty-sub"),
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
                    ui.text(cpui::t!("images-col-repo"))
                        .text_sm()
                        .muted()
                        .w(Sizing::FILL);
                    ui.text(cpui::t!("images-col-tag")).text_sm().muted().w(96);
                    ui.text(cpui::t!("images-col-id")).text_sm().muted().w(96);
                    if show_digests {
                        ui.text(cpui::t!("images-col-digest"))
                            .text_sm()
                            .muted()
                            .w(120);
                    }
                    if show_session {
                        ui.text(cpui::t!("dashboard-col-session"))
                            .text_sm()
                            .muted()
                            .w(84);
                    }
                    ui.text(cpui::t!("images-col-size")).text_sm().muted().w(78);
                    ui.text(cpui::t!("images-col-created"))
                        .text_sm()
                        .muted()
                        .w(118);
                    ui.text(cpui::t!("common-actions")).text_sm().muted().w(156);
                });
            ui.separator();

            for (key, img) in rows {
                let image_ref = image_display_ref(&img);
                let repo = if img.repository.trim().is_empty() {
                    "<none>".to_owned()
                } else {
                    img.repository.clone()
                };
                let tag = if img.tag.trim().is_empty() {
                    "<none>".to_owned()
                } else {
                    img.tag.clone()
                };
                let short_id = format_short_id(&img.id);
                let size_text = img
                    .size_bytes
                    .map(format_bytes)
                    .unwrap_or_else(|| "—".to_owned());
                let created_text = format_created(img.created_at);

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
                                    if state.images.select_mode {
                                        let mut checked = state.images.selected.contains(&key);
                                        if ui
                                            .checkbox(&mut checked, "")
                                            .aria_label(format!("Select {image_ref}"))
                                            .changed()
                                        {
                                            if checked {
                                                state.images.selected.insert(key.clone());
                                            } else {
                                                state.images.selected.remove(&key);
                                            }
                                        }
                                    }
                                    ui.text(&repo).font_medium().text_sm().truncate();
                                });
                            ui.row().w(96).children(|ui| {
                                badge_pill(ui, &tag, ui.theme().muted, ui.theme().muted_foreground);
                            });
                            ui.text(&short_id).w(96).mono().text_sm().muted().truncate();
                            if show_digests {
                                let digest_short = img
                                    .digest
                                    .as_deref()
                                    .map(format_short_id)
                                    .unwrap_or_else(|| "—".to_owned());
                                ui.text(digest_short)
                                    .w(120)
                                    .mono()
                                    .text_sm()
                                    .muted()
                                    .truncate();
                            }
                            if show_session {
                                ui.row().w(84).children(|ui| {
                                    badge_pill(
                                        ui,
                                        key.session.display_name(),
                                        ui.theme().muted,
                                        ui.theme().muted_foreground,
                                    );
                                });
                            }
                            ui.text(size_text)
                                .w(78)
                                .mono()
                                .text_sm()
                                .muted()
                                .tabular_nums(true);
                            ui.text(created_text)
                                .w(118)
                                .mono()
                                .text_sm()
                                .muted()
                                .tabular_nums(true);

                            ui.row().w(156).gap(2).items_center().children(|ui| {
                                let run_lbl = cpui::t!("images-run-action").to_string();
                                if ui
                                    .button("")
                                    .ghost()
                                    .small()
                                    .icon(IconName::Play)
                                    .icon_only()
                                    .aria_label(&run_lbl)
                                    .tooltip(&run_lbl)
                                    .clicked()
                                {
                                    state
                                        .run_form
                                        .prefill_image(key.session.clone(), image_ref.clone());
                                    ui.open_dialog(RUN_CONTAINER_DIALOG_ID);
                                }
                                let inspect_lbl = cpui::t!("action-inspect").to_string();
                                if ui
                                    .button("")
                                    .ghost()
                                    .small()
                                    .icon(IconName::Info)
                                    .icon_only()
                                    .aria_label(&inspect_lbl)
                                    .tooltip(&inspect_lbl)
                                    .clicked()
                                {
                                    open_inspect_modal(
                                        ui,
                                        &mut state.inspect_modal,
                                        format!("{} — {image_ref}", cpui::t!("action-inspect")),
                                        key.clone(),
                                    );
                                    ctx.pending_cmds.push(AppCommand::InspectImage(key.clone()));
                                }
                                let more_btn = ui
                                    .button("")
                                    .ghost()
                                    .small()
                                    .icon(IconName::More)
                                    .icon_only()
                                    .aria_label(cpui::t!("common-more-actions"))
                                    .tooltip(cpui::t!("common-more-actions"))
                                    .response();
                                ui.popover(&more_btn).children(|ui| {
                                    ui.column().min_w(160).gap(2).p(4).children(|ui| {
                                        if ui
                                            .menu_item(cpui::t!("images-tag-btn"))
                                            .icon(IconName::Tag)
                                            .clicked()
                                        {
                                            state.tag_form.session = key.session.clone();
                                            state.tag_form.source = image_ref.clone();
                                            state.tag_form.target.clear();
                                            state.tag_form.error = None;
                                            ui.open_dialog(TAG_IMAGE_DIALOG_ID);
                                            ui.close_popover();
                                        }
                                        if ui
                                            .menu_item(cpui::t!("images-push-btn"))
                                            .icon(IconName::Upload)
                                            .clicked()
                                        {
                                            state.push_form.session = key.session.clone();
                                            state.push_form.image = image_ref.clone();
                                            state.push_form.all_tags = false;
                                            state.push_form.error = None;
                                            ui.open_dialog(PUSH_IMAGE_DIALOG_ID);
                                            ui.close_popover();
                                        }
                                        if ui
                                            .menu_item(cpui::t!("images-save-btn"))
                                            .icon(IconName::Save)
                                            .clicked()
                                        {
                                            state.save_form.session = key.session.clone();
                                            state.save_form.images = image_ref.clone();
                                            state.save_form.error = None;
                                            ui.open_dialog(SAVE_IMAGE_DIALOG_ID);
                                            ui.close_popover();
                                        }
                                        ui.menu_separator();
                                        if ui
                                            .menu_item(cpui::t!("action-remove"))
                                            .icon(IconName::Trash)
                                            .danger()
                                            .clicked()
                                        {
                                            state.images.pending_remove = Some(key.clone());
                                            state.images.remove_force = false;
                                            ui.open_dialog(REMOVE_IMAGE_DIALOG);
                                            ui.close_popover();
                                        }
                                    });
                                });
                            });
                        });
                });
            }
        });
    }

    if let Some(rm_key) = state.images.pending_remove.clone()
        && ui
            .alert_dialog(REMOVE_IMAGE_DIALOG, cpui::t!("images-remove-title"))
            .description(cpui::t!(
                "images-remove-desc",
                id = format_short_id(&rm_key.id)
            ))
            .cancel(cpui::t!("action-cancel"))
            .confirm(cpui::t!("action-remove"))
            .danger()
            .confirmed()
    {
        ctx.pending_cmds.push(AppCommand::RemoveImage {
            key: rm_key,
            force: state.images.remove_force,
            no_prune: false,
        });
        state.images.pending_remove = None;
    }

    if !state.images.pending_bulk_remove.is_empty() {
        let count = state.images.pending_bulk_remove.len();
        if ui
            .alert_dialog(
                BULK_REMOVE_IMAGES_DIALOG,
                cpui::t!("images-bulk-remove-title", count = count),
            )
            .description(cpui::t!("images-bulk-remove-desc"))
            .cancel(cpui::t!("action-cancel"))
            .confirm(cpui::t!("action-remove"))
            .danger()
            .confirmed()
        {
            for key in state.images.pending_bulk_remove.drain(..) {
                ctx.pending_cmds.push(AppCommand::RemoveImage {
                    key,
                    force: false,
                    no_prune: false,
                });
            }
            state.images.selected.clear();
        }
    }
}

fn image_display_ref(img: &ImageSummary) -> String {
    if !img.repository.trim().is_empty() && img.repository != "<none>" {
        if !img.tag.trim().is_empty() && img.tag != "<none>" {
            format!("{}:{}", img.repository, img.tag)
        } else {
            img.repository.clone()
        }
    } else if let Some(first_tag) = img.repo_tags.first() {
        first_tag.clone()
    } else {
        img.id.clone()
    }
}
