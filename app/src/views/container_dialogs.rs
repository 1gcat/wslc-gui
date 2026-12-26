use cpui::{IconName, Side, Sizing, Ui};
use wslc_core::{SavedRunProfile, parse_docker_run};
use wslc_driver::{RunContainerOptions, SessionTarget};

use crate::state::AppCommand;
use crate::theme::SemanticColors;
use crate::views::{
    ViewContext, ViewsState, active_session_targets, parse_kv_lines, parse_non_empty_lines,
    render_mirror_preview_stacked,
};
use crate::widgets::info_tip;

pub const RUN_CONTAINER_DIALOG_ID: &str = "run-container-dialog";
pub const IMPORT_DOCKER_RUN_DIALOG_ID: &str = "import-docker-run-dialog";

/// Editable form state backing the Run Container Sheet and Saved Run Profiles.
#[derive(Debug, Clone)]
pub struct RunContainerFormState {
    pub session: SessionTarget,
    pub base_options: RunContainerOptions,
    pub image: String,
    pub name: String,
    pub bypass_mirror: bool,
    pub detach: bool,
    pub remove_on_exit: bool,
    pub interactive: bool,
    pub tty: bool,
    pub ports_text: String,
    pub env_text: String,
    pub volumes_text: String,
    pub mounts_text: String,
    pub network: String,
    pub restart: String,
    pub cpus: String,
    pub memory: String,
    pub stop_timeout: String,
    pub cap_add_text: String,
    pub cap_drop_text: String,
    pub gpus: String,
    pub command_text: String,
    pub profile_name: String,
    pub selected_profile: String,
    pub advanced_open: bool,
    pub error: Option<String>,
}

impl Default for RunContainerFormState {
    fn default() -> Self {
        Self {
            session: SessionTarget::Default,
            base_options: RunContainerOptions::default(),
            image: String::new(),
            name: String::new(),
            bypass_mirror: false,
            detach: true,
            remove_on_exit: false,
            interactive: false,
            tty: false,
            ports_text: String::new(),
            env_text: String::new(),
            volumes_text: String::new(),
            mounts_text: String::new(),
            network: String::new(),
            restart: String::new(),
            cpus: String::new(),
            memory: String::new(),
            stop_timeout: String::new(),
            cap_add_text: String::new(),
            cap_drop_text: String::new(),
            gpus: String::new(),
            command_text: String::new(),
            profile_name: String::new(),
            selected_profile: String::new(),
            advanced_open: false,
            error: None,
        }
    }
}

impl RunContainerFormState {
    /// Resets form fields while targeting `session`.
    pub fn reset_for_session(&mut self, session: SessionTarget) {
        *self = Self {
            session,
            ..Self::default()
        };
    }

    /// Prefills the Run Container sheet from a specific image reference.
    pub fn prefill_image(&mut self, session: SessionTarget, image: String) {
        self.reset_for_session(session);
        self.image = image;
    }

    /// Hydrates form fields from a parsed [`RunContainerOptions`] struct (e.g. `docker run` importer or profile).
    pub fn apply_options(&mut self, opts: &RunContainerOptions) {
        self.base_options = opts.clone();
        self.image = opts.image.clone();
        self.name = opts.name.clone().unwrap_or_default();
        self.detach = opts.detach;
        self.remove_on_exit = opts.remove_on_exit;
        self.interactive = opts.interactive;
        self.tty = opts.tty;
        self.ports_text = opts.ports.join("\n");
        self.env_text = opts
            .env
            .iter()
            .map(|(k, v)| {
                if v.is_empty() {
                    k.clone()
                } else {
                    format!("{k}={v}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        self.volumes_text = opts.volumes.join("\n");
        self.mounts_text = opts.mounts.join("\n");
        self.network = opts.networks.first().cloned().unwrap_or_default();
        self.restart = opts.restart.clone().unwrap_or_default();
        self.cpus = opts.cpus.clone().unwrap_or_default();
        self.memory = opts.memory.clone().unwrap_or_default();
        self.stop_timeout = opts.stop_timeout.map(|v| v.to_string()).unwrap_or_default();
        self.cap_add_text = opts.cap_add.join(", ");
        self.cap_drop_text = opts.cap_drop.join(", ");
        self.gpus = opts.gpus.clone().unwrap_or_default();
        self.command_text = format_shell_command(&opts.command);
        self.advanced_open = !opts.mounts.is_empty()
            || opts.cpus.is_some()
            || opts.memory.is_some()
            || opts.stop_timeout.is_some()
            || !opts.cap_add.is_empty()
            || !opts.cap_drop.is_empty()
            || opts.gpus.is_some()
            || !opts.command.is_empty();
        self.error = None;
    }

    /// Validates form fields and builds [`RunContainerOptions`], preserving unmodeled
    /// fields from `base_options` (e.g. secondary networks, labels, workdir, user,
    /// entrypoint, healthcheck, tmpfs, and `extra_args`).
    pub fn to_options(&self) -> Result<RunContainerOptions, String> {
        let image = self.image.trim();
        if image.is_empty() {
            return Err(cpui::t!("run-error-image-required").to_string());
        }
        let stop_timeout = if self.stop_timeout.trim().is_empty() {
            None
        } else {
            Some(
                self.stop_timeout
                    .trim()
                    .parse::<i64>()
                    .map_err(|_| cpui::t!("run-error-stop-timeout").to_string())?,
            )
        };
        let split_csv = |s: &str| -> Vec<String> {
            s.split([',', '\n'])
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        };
        let command = if self.command_text.trim().is_empty() {
            Vec::new()
        } else {
            shlex::split(&self.command_text)
                .ok_or_else(|| cpui::t!("run-error-command-quotes").to_string())?
        };
        let mut networks = Vec::new();
        if let Some(primary) = non_empty(&self.network) {
            networks.push(primary);
            for extra in self.base_options.networks.iter().skip(1) {
                networks.push(extra.clone());
            }
        } else if self.base_options.networks.len() > 1 {
            networks.extend(self.base_options.networks.iter().skip(1).cloned());
        }

        let mut opts = self.base_options.clone();
        opts.image = image.to_owned();
        opts.name = non_empty(&self.name);
        opts.detach = self.detach;
        opts.remove_on_exit = self.remove_on_exit;
        opts.interactive = self.interactive;
        opts.tty = self.tty;
        opts.ports = parse_non_empty_lines(&self.ports_text);
        opts.env = parse_kv_lines(&self.env_text);
        opts.volumes = parse_non_empty_lines(&self.volumes_text);
        opts.mounts = parse_non_empty_lines(&self.mounts_text);
        opts.networks = networks;
        opts.restart = non_empty(&self.restart);
        opts.cpus = non_empty(&self.cpus);
        opts.memory = non_empty(&self.memory);
        opts.stop_timeout = stop_timeout;
        opts.cap_add = split_csv(&self.cap_add_text);
        opts.cap_drop = split_csv(&self.cap_drop_text);
        opts.gpus = non_empty(&self.gpus);
        opts.command = command;
        Ok(opts)
    }
}

/// State for the multiline `docker run` importer dialog.
#[derive(Debug, Clone, Default)]
pub struct ImportDockerRunState {
    pub raw_command: String,
    pub error: Option<String>,
}

/// Renders both the Run Container slide-over sheet and the Import `docker run` dialog.
pub fn render_container_dialogs(
    ui: &mut Ui<'_>,
    state: &mut ViewsState,
    ctx: &mut ViewContext<'_>,
) {
    render_run_container_dialog(ui, state, ctx);
    render_import_docker_run_dialog(ui, state, ctx);
}

fn render_run_container_dialog(ui: &mut Ui<'_>, state: &mut ViewsState, ctx: &mut ViewContext<'_>) {
    let caps = &ctx.snapshot.capabilities;
    let semantic = SemanticColors::palette();
    let is_dark = ui.theme().is_dark();
    let mut should_close = false;
    let mut open_import = false;

    ui.sheet(RUN_CONTAINER_DIALOG_ID)
        .title(cpui::t!("run-dialog-title"))
        .description(cpui::t!("run-dialog-subtitle"))
        .side(Side::Right)
        .size(660)
        .children(|ui| {
            // Pinned utility strip: Saved Run Profiles selector + Import `docker run`.
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                if !state.profiles.is_empty() {
                    let mut options = vec![(
                        String::new(),
                        cpui::t!("run-profile-select-placeholder").to_string(),
                    )];
                    for p in &state.profiles {
                        options.push((p.name.clone(), p.name.clone()));
                    }
                    ui.select(&mut state.run_form.selected_profile, &options)
                        .small()
                        .w(Sizing::FILL);
                    if ui
                        .button(cpui::t!("action-load"))
                        .outline()
                        .small()
                        .disabled(state.run_form.selected_profile.is_empty())
                        .clicked()
                        && let Some(profile) = state
                            .profiles
                            .iter()
                            .find(|p| p.name == state.run_form.selected_profile)
                            .cloned()
                    {
                        state.run_form.session = profile.session;
                        state.run_form.profile_name = profile.name;
                        state.run_form.apply_options(&profile.options);
                    }
                    if ui
                        .button("")
                        .ghost()
                        .small()
                        .icon(IconName::Trash)
                        .icon_only()
                        .aria_label(cpui::t!("run-profile-delete"))
                        .tooltip(cpui::t!("run-profile-delete"))
                        .disabled(state.run_form.selected_profile.is_empty())
                        .clicked()
                    {
                        let name = state.run_form.selected_profile.clone();
                        state.run_form.selected_profile.clear();
                        ctx.pending_cmds.push(AppCommand::DeleteRunProfile(name));
                    }
                } else {
                    ui.spacer();
                }

                if ui
                    .button(cpui::t!("containers-import-btn"))
                    .outline()
                    .small()
                    .icon(IconName::Terminal)
                    .clicked()
                {
                    open_import = true;
                }
            });

            ui.separator();

            // Scrollable structured body with dedicated scrollbar gutter (zero control overlap).
            ui.scroll()
                .w_fill()
                .h(Sizing::FILL)
                .scrollbar_gutter()
                .children(|ui| {
                    let card_bg = ui.theme().surface;
                    let flags_bg = ui.theme().muted;
                    ui.column().w_fill().gap(10).children(|ui| {
                        // Section 1: Basic Configuration.
                        ui.column()
                            .w_fill()
                            .px(12)
                            .py(10)
                            .gap(8)
                            .rounded_md()
                            .bg(card_bg)
                            .bordered()
                            .children(|ui| {
                                ui.text(cpui::t!("run-section-basic"))
                                    .text_sm()
                                    .font_semibold();

                                let sessions = active_session_targets(ctx.snapshot);
                                if sessions.len() > 1 {
                                    let session_opts: Vec<(SessionTarget, String)> = sessions
                                        .into_iter()
                                        .map(|s| {
                                            let lbl = s.display_name().to_owned();
                                            (s, lbl)
                                        })
                                        .collect();
                                    stacked_field(
                                        ui,
                                        cpui::t!("session-filter-label"),
                                        None,
                                        None,
                                        |ui| {
                                            ui.select(&mut state.run_form.session, &session_opts)
                                                .small()
                                                .w_fill();
                                        },
                                    );
                                }

                                // Primary 2-column row: Image (left, first TextInput) + Name (right).
                                ui.grid_cols(2).w_fill().gap(12).children(|ui| {
                                    stacked_field(
                                        ui,
                                        format!("{} *", cpui::t!("run-field-image")),
                                        None,
                                        None,
                                        |ui| {
                                            ui.text_input(&mut state.run_form.image)
                                                .placeholder("nginx:alpine")
                                                .mono()
                                                .small()
                                                .w_fill();
                                        },
                                    );
                                    stacked_field(
                                        ui,
                                        cpui::t!("run-field-name"),
                                        None,
                                        None,
                                        |ui| {
                                            ui.text_input(&mut state.run_form.name)
                                                .placeholder("my-container")
                                                .mono()
                                                .small()
                                                .w_fill();
                                        },
                                    );
                                });

                                // Full-width live Registry Mirror preview directly below Image.
                                render_mirror_preview_stacked(
                                    ui,
                                    &state.run_form.image,
                                    ctx.config,
                                    &mut state.run_form.bypass_mirror,
                                );

                                // Runtime flags pill strip.
                                ui.row()
                                    .w_fill()
                                    .px(10)
                                    .py(8)
                                    .gap(14)
                                    .items_center()
                                    .rounded_sm()
                                    .bg(flags_bg)
                                    .children(|ui| {
                                        ui.text(cpui::t!("run-flags-label")).text_sm().muted();
                                        ui.checkbox(&mut state.run_form.detach, "-d");
                                        ui.row().gap(4).items_center().children(|ui| {
                                            ui.checkbox(&mut state.run_form.remove_on_exit, "--rm");
                                            info_tip(
                                                ui,
                                                "tip-run-rm",
                                                "--rm",
                                                &cpui::t!("run-tip-rm").to_string(),
                                            );
                                        });
                                        ui.checkbox(&mut state.run_form.interactive, "-i");
                                        ui.checkbox(&mut state.run_form.tty, "-t");
                                    });
                            });

                        // Section 2: Ports, Environment & Storage.
                        ui.column()
                            .w_fill()
                            .px(12)
                            .py(10)
                            .gap(8)
                            .rounded_md()
                            .bg(card_bg)
                            .bordered()
                            .children(|ui| {
                                ui.text(cpui::t!("run-section-network-storage"))
                                    .text_sm()
                                    .font_semibold();

                                let one_per_line = cpui::t!("run-hint-one-per-line").to_string();
                                let kv_per_line = cpui::t!("run-hint-kv-per-line").to_string();

                                ui.grid_cols(2).w_fill().gap(12).children(|ui| {
                                    stacked_field(
                                        ui,
                                        cpui::t!("run-field-ports"),
                                        Some(one_per_line.as_str()),
                                        None,
                                        |ui| {
                                            ui.textarea(&mut state.run_form.ports_text)
                                                .placeholder("8080:80")
                                                .mono()
                                                .multiline(2)
                                                .small()
                                                .w_fill();
                                        },
                                    );
                                    stacked_field(
                                        ui,
                                        cpui::t!("run-field-env"),
                                        Some(kv_per_line.as_str()),
                                        None,
                                        |ui| {
                                            ui.textarea(&mut state.run_form.env_text)
                                                .placeholder("NODE_ENV=production")
                                                .mono()
                                                .multiline(2)
                                                .small()
                                                .w_fill();
                                        },
                                    );
                                });

                                stacked_field(
                                    ui,
                                    cpui::t!("run-field-volumes"),
                                    Some(one_per_line.as_str()),
                                    None,
                                    |ui| {
                                        ui.textarea(&mut state.run_form.volumes_text)
                                            .placeholder("data:/var/lib/data")
                                            .mono()
                                            .multiline(2)
                                            .small()
                                            .w_fill();
                                    },
                                );

                                if caps.supports_run_restart() {
                                    let restart_opts = [
                                        (
                                            String::new(),
                                            cpui::t!("run-restart-default").to_string(),
                                        ),
                                        ("no".to_owned(), "no".to_owned()),
                                        ("always".to_owned(), "always".to_owned()),
                                        ("unless-stopped".to_owned(), "unless-stopped".to_owned()),
                                        ("on-failure".to_owned(), "on-failure".to_owned()),
                                    ];
                                    let restart_tip = cpui::t!("run-tip-restart").to_string();
                                    ui.grid_cols(2).w_fill().gap(12).children(|ui| {
                                        stacked_field(
                                            ui,
                                            cpui::t!("run-field-network"),
                                            None,
                                            None,
                                            |ui| {
                                                ui.text_input(&mut state.run_form.network)
                                                    .placeholder("bridge")
                                                    .mono()
                                                    .small()
                                                    .w_fill();
                                            },
                                        );
                                        stacked_field(
                                            ui,
                                            cpui::t!("run-field-restart"),
                                            None,
                                            Some((
                                                "tip-run-restart",
                                                "--restart",
                                                restart_tip.as_str(),
                                            )),
                                            |ui| {
                                                ui.select(
                                                    &mut state.run_form.restart,
                                                    &restart_opts,
                                                )
                                                .small()
                                                .w_fill();
                                            },
                                        );
                                    });
                                } else {
                                    stacked_field(
                                        ui,
                                        cpui::t!("run-field-network"),
                                        None,
                                        None,
                                        |ui| {
                                            ui.text_input(&mut state.run_form.network)
                                                .placeholder("bridge")
                                                .mono()
                                                .small()
                                                .w_fill();
                                        },
                                    );
                                }
                            });

                        // Section 3: Collapsible Advanced Options (Resources, Mounts, Capabilities & Command).
                        ui.collapsible(cpui::t!("run-section-advanced"))
                            .open(&mut state.run_form.advanced_open)
                            .children(|ui| {
                                ui.column()
                                    .w_fill()
                                    .p(12)
                                    .gap(10)
                                    .rounded_md()
                                    .bg(card_bg)
                                    .bordered()
                                    .children(|ui| {
                                        // Resources: CPUs + Memory aligned 2-column grid.
                                        ui.grid_cols(2).w_fill().gap(12).children(|ui| {
                                            stacked_field(
                                                ui,
                                                cpui::t!("run-field-cpus"),
                                                None,
                                                None,
                                                |ui| {
                                                    ui.text_input(&mut state.run_form.cpus)
                                                        .placeholder("2")
                                                        .mono()
                                                        .small()
                                                        .w_fill();
                                                },
                                            );
                                            stacked_field(
                                                ui,
                                                cpui::t!("run-field-memory"),
                                                None,
                                                None,
                                                |ui| {
                                                    ui.text_input(&mut state.run_form.memory)
                                                        .placeholder("512m")
                                                        .mono()
                                                        .small()
                                                        .w_fill();
                                                },
                                            );
                                        });

                                        // Stop timeout + GPUs aligned 2-column grid.
                                        let gpus_tip = cpui::t!("run-tip-gpus").to_string();
                                        if caps.supports_run_stop_timeout() {
                                            let stop_tip =
                                                cpui::t!("run-tip-stop-timeout").to_string();
                                            ui.grid_cols(2).w_fill().gap(12).children(|ui| {
                                                stacked_field(
                                                    ui,
                                                    cpui::t!("run-field-stop-timeout"),
                                                    None,
                                                    Some((
                                                        "tip-run-stop-timeout",
                                                        "--stop-timeout",
                                                        stop_tip.as_str(),
                                                    )),
                                                    |ui| {
                                                        ui.text_input(
                                                            &mut state.run_form.stop_timeout,
                                                        )
                                                        .placeholder("10")
                                                        .mono()
                                                        .small()
                                                        .w_fill();
                                                    },
                                                );
                                                stacked_field(
                                                    ui,
                                                    cpui::t!("run-field-gpus"),
                                                    None,
                                                    Some((
                                                        "tip-run-gpus",
                                                        "--gpus",
                                                        gpus_tip.as_str(),
                                                    )),
                                                    |ui| {
                                                        ui.text_input(&mut state.run_form.gpus)
                                                            .placeholder("all")
                                                            .mono()
                                                            .small()
                                                            .w_fill();
                                                    },
                                                );
                                            });
                                        } else {
                                            stacked_field(
                                                ui,
                                                cpui::t!("run-field-gpus"),
                                                None,
                                                Some(("tip-run-gpus", "--gpus", gpus_tip.as_str())),
                                                |ui| {
                                                    ui.text_input(&mut state.run_form.gpus)
                                                        .placeholder("all")
                                                        .mono()
                                                        .small()
                                                        .w_fill();
                                                },
                                            );
                                        }

                                        // Capabilities: Cap add + Cap drop aligned 2-column grid.
                                        let cap_tip = cpui::t!("run-tip-cap-add").to_string();
                                        ui.grid_cols(2).w_fill().gap(12).children(|ui| {
                                            stacked_field(
                                                ui,
                                                cpui::t!("run-field-cap-add"),
                                                None,
                                                Some((
                                                    "tip-run-cap-add",
                                                    "--cap-add",
                                                    cap_tip.as_str(),
                                                )),
                                                |ui| {
                                                    ui.text_input(&mut state.run_form.cap_add_text)
                                                        .placeholder("NET_ADMIN, SYS_TIME")
                                                        .mono()
                                                        .small()
                                                        .w_fill();
                                                },
                                            );
                                            stacked_field(
                                                ui,
                                                cpui::t!("run-field-cap-drop"),
                                                None,
                                                None,
                                                |ui| {
                                                    ui.text_input(
                                                        &mut state.run_form.cap_drop_text,
                                                    )
                                                    .placeholder("ALL")
                                                    .mono()
                                                    .small()
                                                    .w_fill();
                                                },
                                            );
                                        });

                                        // Capability-gated --mount field.
                                        if caps.supports_run_mount() {
                                            let mount_tip = cpui::t!("run-tip-mount").to_string();
                                            stacked_field(
                                                ui,
                                                cpui::t!("run-field-mounts"),
                                                None,
                                                Some((
                                                    "tip-run-mount",
                                                    "--mount",
                                                    mount_tip.as_str(),
                                                )),
                                                |ui| {
                                                    ui.textarea(&mut state.run_form.mounts_text)
                                                        .placeholder(
                                                            "type=bind,source=C:\\src,target=/app",
                                                        )
                                                        .mono()
                                                        .multiline(2)
                                                        .small()
                                                        .w_fill();
                                                },
                                            );
                                        }

                                        stacked_field(
                                            ui,
                                            cpui::t!("run-field-command"),
                                            None,
                                            None,
                                            |ui| {
                                                ui.text_input(&mut state.run_form.command_text)
                                                    .placeholder("--port 8080")
                                                    .mono()
                                                    .small()
                                                    .w_fill();
                                            },
                                        );
                                    });
                            });
                    });
                });

            // Pinned validation error callout (always visible even if scrolled up).
            // Pinned compact footer group (error banner + Save Profile + primary actions) so
            // sheet gap spacing stays tight and never crowds the form on 560px-tall windows.
            ui.column().w_fill().gap(8).children(|ui| {
                if let Some(err) = &state.run_form.error {
                    ui.row()
                        .w_fill()
                        .px(10)
                        .py(8)
                        .gap(8)
                        .items_center()
                        .rounded_sm()
                        .bg(SemanticColors::pill_bg(semantic.rose, is_dark))
                        .border(1, semantic.rose.alpha(0.45))
                        .children(|ui| {
                            ui.icon(IconName::Error).size(15).text_color(semantic.rose);
                            ui.text(err)
                                .text_sm()
                                .text_color(SemanticColors::pill_fg(semantic.rose, is_dark))
                                .w(Sizing::FILL);
                        });
                }

                ui.separator();

                // Pinned Save Profile row.
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text_input(&mut state.run_form.profile_name)
                        .placeholder(cpui::t!("run-profile-name-placeholder"))
                        .small()
                        .w(Sizing::FILL);
                    if ui
                        .button(cpui::t!("run-profile-save"))
                        .outline()
                        .small()
                        .icon(IconName::Save)
                        .clicked()
                    {
                        let p_name = state.run_form.profile_name.trim().to_owned();
                        if p_name.is_empty() {
                            state.run_form.error =
                                Some(cpui::t!("run-error-profile-name").to_string());
                        } else {
                            match state.run_form.to_options() {
                                Ok(options) => {
                                    let profile = SavedRunProfile {
                                        name: p_name,
                                        session: state.run_form.session.clone(),
                                        options,
                                        updated_at: None,
                                    };
                                    state.run_form.error = None;
                                    ctx.pending_cmds.push(AppCommand::SaveRunProfile(profile));
                                }
                                Err(err) => {
                                    reveal_advanced_if_needed(&mut state.run_form, &err);
                                    state.run_form.error = Some(err);
                                }
                            }
                        }
                    }
                });

                // Pinned primary footer actions.
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.spacer();
                    if ui
                        .button(cpui::t!("action-cancel"))
                        .outline()
                        .small()
                        .clicked()
                    {
                        should_close = true;
                    }
                    if ui
                        .button(cpui::t!("containers-run-btn"))
                        .primary()
                        .small()
                        .icon(IconName::Play)
                        .clicked()
                    {
                        match state.run_form.to_options() {
                            Ok(options) => {
                                ctx.pending_cmds.push(AppCommand::RunContainer {
                                    session: state.run_form.session.clone(),
                                    options,
                                    bypass_mirror: state.run_form.bypass_mirror,
                                });
                                should_close = true;
                            }
                            Err(err) => {
                                reveal_advanced_if_needed(&mut state.run_form, &err);
                                state.run_form.error = Some(err);
                            }
                        }
                    }
                });
            });
        });

    if open_import {
        ui.close_dialog(RUN_CONTAINER_DIALOG_ID);
        ui.open_dialog(IMPORT_DOCKER_RUN_DIALOG_ID);
    } else if should_close {
        ui.close_dialog(RUN_CONTAINER_DIALOG_ID);
    }
}

/// Renders a top-aligned form field with an optional right-aligned hint and an optional `(i)`
/// help tip seated beside the label so every control spans 100% column width cleanly.
fn stacked_field(
    ui: &mut Ui<'_>,
    label: impl std::fmt::Display,
    hint: Option<&str>,
    tip: Option<(&str, &str, &str)>,
    control: impl FnOnce(&mut Ui<'_>),
) {
    ui.column().w_fill().gap(4).children(|ui| {
        ui.row()
            .w_fill()
            .min_h(22)
            .gap(4)
            .items_center()
            .children(|ui| {
                ui.text(label).text_sm().font_medium();
                if let Some((tip_id, flag, help_text)) = tip {
                    info_tip(ui, tip_id, flag, help_text);
                }
                if let Some(hint_text) = hint {
                    ui.spacer();
                    ui.text(hint_text).text_sm().muted();
                }
            });
        control(ui);
    });
}

fn reveal_advanced_if_needed(form: &mut RunContainerFormState, err: &str) {
    let stop_err = cpui::t!("run-error-stop-timeout").to_string();
    let quote_err = cpui::t!("run-error-command-quotes").to_string();
    if err == stop_err || err == quote_err {
        form.advanced_open = true;
    }
}

fn render_import_docker_run_dialog(
    ui: &mut Ui<'_>,
    state: &mut ViewsState,
    _ctx: &mut ViewContext<'_>,
) {
    let mut should_close = false;
    let mut open_run_form = false;

    ui.dialog(IMPORT_DOCKER_RUN_DIALOG_ID)
        .title(cpui::t!("import-run-title"))
        .children(|ui| {
            ui.column().w_fill().gap(10).children(|ui| {
                ui.text(cpui::t!("import-run-hint")).text_sm().muted();
                ui.textarea(&mut state.import_docker_run.raw_command)
                    .placeholder("docker run -d -p 8080:80 --name web nginx:alpine")
                    .mono()
                    .multiline(5)
                    .w_fill();
                if let Some(err) = &state.import_docker_run.error {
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
                        should_close = true;
                    }
                    if ui
                        .button(cpui::t!("import-run-parse-btn"))
                        .primary()
                        .small()
                        .clicked()
                    {
                        match parse_docker_run(&state.import_docker_run.raw_command) {
                            Ok(opts) => {
                                state.run_form.apply_options(&opts);
                                state.import_docker_run.error = None;
                                open_run_form = true;
                            }
                            Err(err) => {
                                state.import_docker_run.error = Some(err.to_string());
                            }
                        }
                    }
                });
            });
        });

    if open_run_form {
        ui.close_dialog(IMPORT_DOCKER_RUN_DIALOG_ID);
        ui.open_dialog(RUN_CONTAINER_DIALOG_ID);
    } else if should_close {
        ui.close_dialog(IMPORT_DOCKER_RUN_DIALOG_ID);
    }
}

fn non_empty(s: &str) -> Option<String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// Formats command tokens as a POSIX shell line so `shlex::split` round-trips
/// arguments containing whitespace, quotes, or metacharacters losslessly.
#[must_use]
pub fn format_shell_command(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            let needs_quote = arg.is_empty()
                || arg.chars().any(|ch| {
                    ch.is_whitespace()
                        || matches!(
                            ch,
                            '\'' | '"' | '\\' | '$' | '`' | '&' | '|' | ';' | '(' | ')' | '<' | '>'
                        )
                });
            if needs_quote {
                wslc_driver::shell_quote(arg)
            } else {
                arg.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}
