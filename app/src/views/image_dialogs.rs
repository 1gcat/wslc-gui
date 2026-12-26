use std::path::PathBuf;

use cpui::{FileDialog, IconName, Sizing, Ui};
use wslc_driver::{BuildImageOptions, PullImageOptions, PushImageOptions, SessionTarget};

use crate::state::AppCommand;
use crate::views::{
    ViewContext, ViewsState, default_write_session, form_row, parse_kv_lines, parse_kv_map,
    parse_non_empty_lines, render_mirror_preview_block, session_picker_row,
};
use crate::widgets::info_tip;

pub const PULL_IMAGE_DIALOG_ID: &str = "pull-image-dialog";
pub const BUILD_IMAGE_DIALOG_ID: &str = "build-image-dialog";
pub const TAG_IMAGE_DIALOG_ID: &str = "tag-image-dialog";
pub const PUSH_IMAGE_DIALOG_ID: &str = "push-image-dialog";
pub const SAVE_IMAGE_DIALOG_ID: &str = "save-image-dialog";
pub const IMPORT_IMAGE_DIALOG_ID: &str = "import-image-dialog";
pub const PRUNE_IMAGES_DIALOG_ID: &str = "prune-images-dialog";

const BUILD_CONTEXT_PICKER: &str = "build-context-folder-picker";
const BUILD_DOCKERFILE_PICKER: &str = "build-dockerfile-picker";
const SAVE_IMAGE_TAR_PICKER: &str = "save-image-tar-picker";
const IMPORT_IMAGE_TAR_PICKER: &str = "import-image-tar-picker";

#[derive(Debug, Clone, Default)]
pub struct PullImageFormState {
    pub session: SessionTarget,
    pub image: String,
    pub all_tags: bool,
    pub bypass_mirror: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct BuildImageFormState {
    pub session: SessionTarget,
    pub context_dir: String,
    pub dockerfile: String,
    pub tags_text: String,
    pub build_args_text: String,
    pub labels_text: String,
    pub target: String,
    pub no_cache: bool,
    pub pull: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct TagImageFormState {
    pub session: SessionTarget,
    pub source: String,
    pub target: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct PushImageFormState {
    pub session: SessionTarget,
    pub image: String,
    pub all_tags: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct SaveImageFormState {
    pub session: SessionTarget,
    pub images: String,
    pub output_path: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ImportImageFormState {
    pub session: SessionTarget,
    pub tarball_path: String,
    pub image_ref: String,
    pub error: Option<String>,
}

/// Renders all Image dialogs (Pull, Build, Tag, Push, Save, Import, Prune).
pub fn render_image_dialogs(ui: &mut Ui<'_>, state: &mut ViewsState, ctx: &mut ViewContext<'_>) {
    // Handle file dialog picks.
    if let Some([dir]) = ui.file_dialog_result(BUILD_CONTEXT_PICKER) {
        state.build_form.context_dir = dir.display().to_string();
    }
    if let Some([file]) = ui.file_dialog_result(BUILD_DOCKERFILE_PICKER) {
        state.build_form.dockerfile = file.display().to_string();
    }
    if let Some([file]) = ui.file_dialog_result(SAVE_IMAGE_TAR_PICKER) {
        state.save_form.output_path = file.display().to_string();
    }
    if let Some([file]) = ui.file_dialog_result(IMPORT_IMAGE_TAR_PICKER) {
        state.import_image_form.tarball_path = file.display().to_string();
    }

    render_pull_dialog(ui, state, ctx);
    render_build_dialog(ui, state, ctx);
    render_tag_dialog(ui, state, ctx);
    render_push_dialog(ui, state, ctx);
    render_save_dialog(ui, state, ctx);
    render_import_dialog(ui, state, ctx);

    let prune_session = default_write_session(ctx.session_filter, ctx.snapshot);
    if ui
        .alert_dialog(PRUNE_IMAGES_DIALOG_ID, cpui::t!("images-prune-title"))
        .description(cpui::t!(
            "images-prune-desc",
            session = prune_session.display_name()
        ))
        .cancel(cpui::t!("action-cancel"))
        .confirm(cpui::t!("action-prune"))
        .danger()
        .confirmed()
    {
        ctx.pending_cmds.push(AppCommand::PruneImages {
            session: prune_session,
            all: false,
        });
    }
}

fn render_pull_dialog(ui: &mut Ui<'_>, state: &mut ViewsState, ctx: &mut ViewContext<'_>) {
    let supports_all_tags = ctx.snapshot.capabilities.supports_image_all_tags();
    let mut close = false;

    ui.dialog(PULL_IMAGE_DIALOG_ID)
        .title(cpui::t!("images-pull-title"))
        .children(|ui| {
            ui.column().w_fill().gap(10).children(|ui| {
                session_picker_row(ui, ctx.snapshot, &mut state.pull_form.session);
                form_row(ui, cpui::t!("run-field-image"), |ui| {
                    ui.text_input(&mut state.pull_form.image)
                        .placeholder("alpine:latest")
                        .mono()
                        .small()
                        .w_fill();
                });

                render_mirror_preview_block(
                    ui,
                    &state.pull_form.image,
                    ctx.config,
                    &mut state.pull_form.bypass_mirror,
                );

                if supports_all_tags {
                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                        ui.checkbox(&mut state.pull_form.all_tags, "--all-tags");
                        info_tip(
                            ui,
                            "tip-pull-all-tags",
                            "--all-tags",
                            &cpui::t!("images-tip-all-tags").to_string(),
                        );
                    });
                }

                if let Some(err) = &state.pull_form.error {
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
                        .button(cpui::t!("images-pull-btn"))
                        .primary()
                        .small()
                        .icon(IconName::Download)
                        .clicked()
                    {
                        let image = state.pull_form.image.trim();
                        if image.is_empty() {
                            state.pull_form.error =
                                Some(cpui::t!("run-error-image-required").to_string());
                        } else {
                            ctx.pending_cmds.push(AppCommand::PullImage {
                                task_id: None,
                                session: state.pull_form.session.clone(),
                                options: PullImageOptions {
                                    image: image.to_owned(),
                                    all_tags: supports_all_tags && state.pull_form.all_tags,
                                    quiet: false,
                                },
                                bypass_mirror: state.pull_form.bypass_mirror,
                            });
                            close = true;
                        }
                    }
                });
            });
        });

    if close {
        ui.close_dialog(PULL_IMAGE_DIALOG_ID);
    }
}

fn render_build_dialog(ui: &mut Ui<'_>, state: &mut ViewsState, ctx: &mut ViewContext<'_>) {
    let mut close = false;

    ui.dialog(BUILD_IMAGE_DIALOG_ID)
        .title(cpui::t!("images-build-title"))
        .children(|ui| {
            ui.column().w_fill().gap(10).children(|ui| {
                session_picker_row(ui, ctx.snapshot, &mut state.build_form.session);

                form_row(ui, cpui::t!("build-field-context"), |ui| {
                    ui.text_input(&mut state.build_form.context_dir)
                        .placeholder("C:\\proj")
                        .mono()
                        .small()
                        .w(Sizing::FILL);
                    if ui
                        .button(cpui::t!("action-browse"))
                        .outline()
                        .small()
                        .clicked()
                    {
                        ui.show_file_dialog(
                            BUILD_CONTEXT_PICKER,
                            FileDialog::open_folder()
                                .title(cpui::t!("build-field-context").to_string()),
                        );
                    }
                });

                form_row(ui, cpui::t!("build-field-dockerfile"), |ui| {
                    ui.text_input(&mut state.build_form.dockerfile)
                        .placeholder("Dockerfile")
                        .mono()
                        .small()
                        .w(Sizing::FILL);
                    if ui
                        .button(cpui::t!("action-browse"))
                        .outline()
                        .small()
                        .clicked()
                    {
                        ui.show_file_dialog(
                            BUILD_DOCKERFILE_PICKER,
                            FileDialog::open_file()
                                .title(cpui::t!("build-field-dockerfile").to_string()),
                        );
                    }
                });

                form_row(ui, cpui::t!("build-field-tags"), |ui| {
                    ui.textarea(&mut state.build_form.tags_text)
                        .placeholder("myapp:latest")
                        .mono()
                        .multiline(2)
                        .small()
                        .w_fill();
                });

                form_row(ui, cpui::t!("build-field-args"), |ui| {
                    ui.textarea(&mut state.build_form.build_args_text)
                        .placeholder("VERSION=1.0")
                        .mono()
                        .multiline(2)
                        .small()
                        .w_fill();
                });

                form_row(ui, cpui::t!("build-field-target"), |ui| {
                    ui.text_input(&mut state.build_form.target)
                        .placeholder("builder")
                        .mono()
                        .small()
                        .w_fill();
                });

                form_row(ui, cpui::t!("build-field-labels"), |ui| {
                    ui.textarea(&mut state.build_form.labels_text)
                        .placeholder("org.example.env=dev")
                        .mono()
                        .multiline(2)
                        .small()
                        .w_fill();
                });

                ui.row().w_fill().gap(16).items_center().children(|ui| {
                    ui.checkbox(&mut state.build_form.no_cache, "--no-cache");
                    ui.checkbox(&mut state.build_form.pull, "--pull");
                });

                if let Some(err) = &state.build_form.error {
                    let danger = ui.theme().danger;
                    ui.text(err).text_sm().text_color(danger);
                }
            });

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
                    .button(cpui::t!("images-build-btn"))
                    .primary()
                    .small()
                    .icon(IconName::FileDocker)
                    .clicked()
                {
                    let ctx_dir = state.build_form.context_dir.trim();
                    let dockerfile = state.build_form.dockerfile.trim();
                    if ctx_dir.is_empty() || ctx_dir == "-" {
                        state.build_form.error =
                            Some(cpui::t!("build-error-invalid-context").to_string());
                    } else if dockerfile == "-" {
                        state.build_form.error =
                            Some(cpui::t!("build-error-stdin-dockerfile").to_string());
                    } else {
                        ctx.pending_cmds.push(AppCommand::BuildImage {
                            session: state.build_form.session.clone(),
                            options: BuildImageOptions {
                                context_dir: ctx_dir.to_owned(),
                                dockerfile: if dockerfile.is_empty() {
                                    None
                                } else {
                                    Some(dockerfile.to_owned())
                                },
                                tags: parse_non_empty_lines(&state.build_form.tags_text),
                                build_args: parse_kv_lines(&state.build_form.build_args_text),
                                labels: parse_kv_map(&state.build_form.labels_text),
                                target: if state.build_form.target.trim().is_empty() {
                                    None
                                } else {
                                    Some(state.build_form.target.trim().to_owned())
                                },
                                no_cache: state.build_form.no_cache,
                                pull: state.build_form.pull,
                                progress: None,
                            },
                        });
                        close = true;
                    }
                }
            });
        });

    if close {
        ui.close_dialog(BUILD_IMAGE_DIALOG_ID);
    }
}

fn render_tag_dialog(ui: &mut Ui<'_>, state: &mut ViewsState, ctx: &mut ViewContext<'_>) {
    let mut close = false;
    ui.dialog(TAG_IMAGE_DIALOG_ID)
        .title(cpui::t!("images-tag-title"))
        .children(|ui| {
            ui.column().w(420).gap(10).children(|ui| {
                form_row(ui, cpui::t!("tag-field-source"), |ui| {
                    ui.text_input(&mut state.tag_form.source)
                        .mono()
                        .small()
                        .read_only()
                        .w_fill();
                });
                form_row(ui, cpui::t!("tag-field-target"), |ui| {
                    ui.text_input(&mut state.tag_form.target)
                        .placeholder("myrepo/myapp:v1")
                        .mono()
                        .small()
                        .w_fill();
                });
                if let Some(err) = &state.tag_form.error {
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
                        .button(cpui::t!("images-tag-btn"))
                        .primary()
                        .small()
                        .clicked()
                    {
                        if state.tag_form.target.trim().is_empty() {
                            state.tag_form.error =
                                Some(cpui::t!("run-error-image-required").to_string());
                        } else {
                            ctx.pending_cmds.push(AppCommand::TagImage {
                                session: state.tag_form.session.clone(),
                                source: state.tag_form.source.trim().to_owned(),
                                target: state.tag_form.target.trim().to_owned(),
                            });
                            close = true;
                        }
                    }
                });
            });
        });
    if close {
        ui.close_dialog(TAG_IMAGE_DIALOG_ID);
    }
}

fn render_push_dialog(ui: &mut Ui<'_>, state: &mut ViewsState, ctx: &mut ViewContext<'_>) {
    let supports_all_tags = ctx
        .snapshot
        .capabilities
        .supports_flag("image push", "all-tags");
    let mut close = false;
    ui.dialog(PUSH_IMAGE_DIALOG_ID)
        .title(cpui::t!("images-push-title"))
        .children(|ui| {
            ui.column().w(420).gap(10).children(|ui| {
                form_row(ui, cpui::t!("run-field-image"), |ui| {
                    ui.text_input(&mut state.push_form.image)
                        .mono()
                        .small()
                        .w_fill();
                });
                if supports_all_tags {
                    ui.checkbox(&mut state.push_form.all_tags, "--all-tags");
                }
                if let Some(err) = &state.push_form.error {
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
                        .button(cpui::t!("images-push-btn"))
                        .primary()
                        .small()
                        .clicked()
                    {
                        let image = state.push_form.image.trim();
                        if image.is_empty() {
                            state.push_form.error =
                                Some(cpui::t!("run-error-image-required").to_string());
                        } else {
                            state.push_form.error = None;
                            ctx.pending_cmds.push(AppCommand::PushImage {
                                session: state.push_form.session.clone(),
                                options: PushImageOptions {
                                    image: image.to_owned(),
                                    all_tags: supports_all_tags && state.push_form.all_tags,
                                    quiet: false,
                                },
                            });
                            close = true;
                        }
                    }
                });
            });
        });
    if close {
        ui.close_dialog(PUSH_IMAGE_DIALOG_ID);
    }
}

fn render_save_dialog(ui: &mut Ui<'_>, state: &mut ViewsState, ctx: &mut ViewContext<'_>) {
    let mut close = false;
    ui.dialog(SAVE_IMAGE_DIALOG_ID)
        .title(cpui::t!("images-save-title"))
        .children(|ui| {
            ui.column().w(440).gap(10).children(|ui| {
                form_row(ui, cpui::t!("run-field-image"), |ui| {
                    ui.text_input(&mut state.save_form.images)
                        .mono()
                        .small()
                        .w_fill();
                });
                form_row(ui, cpui::t!("images-tar-path"), |ui| {
                    ui.text_input(&mut state.save_form.output_path)
                        .placeholder("image.tar")
                        .mono()
                        .small()
                        .w(Sizing::FILL);
                    if ui
                        .button(cpui::t!("action-browse"))
                        .outline()
                        .small()
                        .clicked()
                    {
                        ui.show_file_dialog(
                            SAVE_IMAGE_TAR_PICKER,
                            FileDialog::save_file()
                                .file_name("image.tar")
                                .filter("TAR Archive", &["tar"]),
                        );
                    }
                });
                if let Some(err) = &state.save_form.error {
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
                        .button(cpui::t!("images-save-btn"))
                        .primary()
                        .small()
                        .clicked()
                    {
                        let images: Vec<String> = state
                            .save_form
                            .images
                            .split([',', '\n'])
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned)
                            .collect();
                        let out = state.save_form.output_path.trim();
                        if images.is_empty() {
                            state.save_form.error =
                                Some(cpui::t!("run-error-image-required").to_string());
                        } else if out.is_empty() {
                            state.save_form.error =
                                Some(cpui::t!("images-error-tar-path-required").to_string());
                        } else {
                            state.save_form.error = None;
                            ctx.pending_cmds.push(AppCommand::SaveImage {
                                session: state.save_form.session.clone(),
                                images,
                                output_path: PathBuf::from(out),
                            });
                            close = true;
                        }
                    }
                });
            });
        });
    if close {
        ui.close_dialog(SAVE_IMAGE_DIALOG_ID);
    }
}

fn render_import_dialog(ui: &mut Ui<'_>, state: &mut ViewsState, ctx: &mut ViewContext<'_>) {
    let mut close = false;
    ui.dialog(IMPORT_IMAGE_DIALOG_ID)
        .title(cpui::t!("images-import-title"))
        .children(|ui| {
            ui.column().w(440).gap(10).children(|ui| {
                session_picker_row(ui, ctx.snapshot, &mut state.import_image_form.session);
                form_row(ui, cpui::t!("images-tar-path"), |ui| {
                    ui.text_input(&mut state.import_image_form.tarball_path)
                        .placeholder("rootfs.tar")
                        .mono()
                        .small()
                        .w(Sizing::FILL);
                    if ui
                        .button(cpui::t!("action-browse"))
                        .outline()
                        .small()
                        .clicked()
                    {
                        ui.show_file_dialog(
                            IMPORT_IMAGE_TAR_PICKER,
                            FileDialog::open_file()
                                .filter("TAR Archive", &["tar", "tar.gz", "tgz"]),
                        );
                    }
                });
                form_row(ui, cpui::t!("tag-field-target"), |ui| {
                    ui.text_input(&mut state.import_image_form.image_ref)
                        .placeholder("imported:latest")
                        .mono()
                        .small()
                        .w_fill();
                });
                if let Some(err) = &state.import_image_form.error {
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
                        .button(cpui::t!("images-import-btn"))
                        .primary()
                        .small()
                        .clicked()
                    {
                        let path = state.import_image_form.tarball_path.trim();
                        if path.is_empty() {
                            state.import_image_form.error =
                                Some(cpui::t!("images-error-tar-path-required").to_string());
                        } else {
                            state.import_image_form.error = None;
                            let target = state.import_image_form.image_ref.trim();
                            ctx.pending_cmds.push(AppCommand::ImportImage {
                                session: state.import_image_form.session.clone(),
                                tarball_path: PathBuf::from(path),
                                image_ref: if target.is_empty() {
                                    None
                                } else {
                                    Some(target.to_owned())
                                },
                            });
                            close = true;
                        }
                    }
                });
            });
        });
    if close {
        ui.close_dialog(IMPORT_IMAGE_DIALOG_ID);
    }
}
