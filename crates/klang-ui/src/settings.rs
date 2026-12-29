//! Settings view: appearance, profiles, backup and EasyEffects migration, auto-routing rules,
//! undo history, and engine info, as a centred column of quiet setting cards.

use cpui::{FileDialog, IconName, Theme, Ui};
use klang_protocol::{InstallSource, RuleMatchField, VirtualNodeKind};

use crate::routing::{COMMON_MEDIA_ROLES, find_exact_rule, match_field_label};
use crate::state::{
    Fetch, LocalRequest, StripDensity, UI_SCALE_PRESETS, UiCommand, UiState, ui_scale_percent,
};
use crate::theme::ThemeSource;
use crate::widgets::caption;

/// Renders the Settings view.
pub(crate) fn view_settings(state: &mut UiState, ui: &mut Ui<'_>) {
    let theme = ui.theme();
    let mut commands = Vec::new();

    ui.scroll().fill().bg(theme.background).children(|ui| {
        ui.row()
            .w_fill()
            .justify_center()
            .py(24)
            .px(24)
            .children(|ui| {
                ui.column().w_fill().max_w(720).gap(18).children(|ui| {
                    ui.text("Settings")
                        .text_size(18)
                        .font_semibold()
                        .text_color(theme.foreground);
                    render_appearance(state, &theme, ui);
                    render_profiles(state, &theme, &mut commands, ui);
                    crate::settings_transfer::render_backup(state, &theme, ui);
                    crate::settings_transfer::render_easyeffects(state, &theme, ui);
                    render_rules(state, &theme, &mut commands, ui);
                    render_history(state, &theme, &mut commands, ui);
                    render_performance(state, &theme, ui);
                    render_engine(state, &theme, &mut commands, ui);
                });
            });
    });

    for cmd in commands {
        state.push_command(cmd);
    }
}

pub(crate) fn card(theme: &Theme, ui: &mut Ui<'_>, title: &str, body: impl FnOnce(&mut Ui<'_>)) {
    ui.column().w_fill().gap(8).children(|ui| {
        caption(theme, ui, title);
        ui.column()
            .w_fill()
            .bg(theme.background.mix(theme.foreground, 0.03))
            .rounded(8)
            .children(body);
    });
}

pub(crate) fn setting_row(
    theme: &Theme,
    ui: &mut Ui<'_>,
    label: &str,
    description: &str,
    control: impl FnOnce(&mut Ui<'_>),
) {
    ui.row()
        .w_fill()
        .px(16)
        .py(12)
        .items_center()
        .gap(16)
        .children(|ui| {
            ui.column().w_fill().gap(2).children(|ui| {
                ui.text(label).text_size(12).text_color(theme.foreground);
                if !description.is_empty() {
                    ui.text(description)
                        .text_size(11)
                        .text_color(theme.muted_foreground);
                }
            });
            control(ui);
        });
}

/// Where custom themes go, and anything wrong with the ones found.
fn render_theme_files(state: &UiState, theme: &Theme, ui: &mut Ui<'_>) {
    let problems = state.themes.diagnostics();
    if state.theme_dir.is_none() && problems.is_empty() {
        return;
    }
    ui.column().w_fill().px(16).pb(12).gap(6).children(|ui| {
        if let Some(dir) = &state.theme_dir {
            ui.row().w_fill().gap(6).items_center().children(|ui| {
                ui.icon(IconName::Palette)
                    .size(12)
                    .text_color(theme.muted_foreground);
                ui.text("Custom themes:")
                    .text_size(11)
                    .text_color(theme.muted_foreground);
                ui.text(format!("{dir}/*.toml"))
                    .mono()
                    .text_size(11)
                    .truncate()
                    .text_color(theme.foreground);
            });
        }
        for problem in problems {
            ui.row()
                .w_fill()
                .gap(6)
                .px(8)
                .py(6)
                .rounded(6)
                .bg(theme.warning.alpha(0.10))
                .children(|ui| {
                    ui.icon(IconName::Alert).size(12).text_color(theme.warning);
                    ui.text(problem.to_string())
                        .text_size(11)
                        .text_color(theme.foreground);
                });
        }
    });
}

fn render_appearance(state: &mut UiState, theme: &Theme, ui: &mut Ui<'_>) {
    card(theme, ui, "APPEARANCE", |ui| {
        setting_row(
            theme,
            ui,
            "Theme",
            "Colour is reserved for signal: meters, curves, and channel accents.",
            |ui| {
                let options: Vec<(String, String)> = state
                    .themes
                    .themes()
                    .iter()
                    .map(|t| {
                        let label = match t.source {
                            ThemeSource::BuiltIn => t.name.clone(),
                            ThemeSource::User => format!("{} · custom", t.name),
                            ThemeSource::System => format!("{} · system", t.name),
                        };
                        (t.id.clone(), label)
                    })
                    .collect();
                let mut id = state.theme_id().to_owned();
                if ui
                    .select(&mut id, &options)
                    .small()
                    .w(200)
                    .aria_label("Theme")
                    .changed()
                {
                    state.choose_theme(&id);
                }
                if ui
                    .button("Reload themes")
                    .icon(IconName::Refresh)
                    .small()
                    .ghost()
                    .icon_only()
                    .tooltip("Reread theme files")
                    .clicked()
                {
                    state.local_requests.push(LocalRequest::ReloadThemes);
                }
            },
        );
        render_theme_files(state, theme, ui);
        ui.separator();
        setting_row(
            theme,
            ui,
            "Channel density",
            "Compact hides the dB scale, pan, and app list.",
            |ui| {
                let mut density = state.density;
                if ui
                    .segmented(&mut density)
                    .aria_label("Channel density")
                    .small()
                    .children(|g| {
                        for d in [
                            StripDensity::Compact,
                            StripDensity::Standard,
                            StripDensity::Broadcast,
                        ] {
                            g.item(d, d.label());
                        }
                    })
                {
                    state.density = density;
                }
            },
        );
        ui.separator();
        render_ui_scale(state, theme, ui);
        if state.tray.supported {
            ui.separator();
            render_tray(state, theme, ui);
        }
    });
}

fn render_ui_scale(state: &mut UiState, theme: &Theme, ui: &mut Ui<'_>) {
    setting_row(
        theme,
        ui,
        "Interface scale",
        "Scales the interface on top of display DPI · Ctrl+=, Ctrl+-, Ctrl+0.",
        |ui| {
            let mut current_pct = ui_scale_percent(state.ui_scale);
            let mut options: Vec<(u16, String)> = UI_SCALE_PRESETS
                .iter()
                .map(|&preset| {
                    let pct = ui_scale_percent(preset);
                    (pct, format!("{pct}%"))
                })
                .collect();
            if !options.iter().any(|&(pct, _)| pct == current_pct) {
                options.push((current_pct, format!("{current_pct}%")));
                options.sort_by_key(|&(pct, _)| pct);
            }
            ui.row().gap(4).items_center().children(|ui| {
                if ui
                    .button("Zoom out")
                    .icon(IconName::Minus)
                    .small()
                    .ghost()
                    .icon_only()
                    .disabled(!state.can_step_ui_scale_down())
                    .tooltip("Zoom out · Ctrl+-")
                    .clicked()
                {
                    state.step_ui_scale_down();
                }
                if ui
                    .select(&mut current_pct, &options)
                    .small()
                    .w(92)
                    .aria_label("Interface scale")
                    .changed()
                {
                    state.choose_ui_scale(f32::from(current_pct) / 100.0);
                }
                if ui
                    .button("Zoom in")
                    .icon(IconName::Plus)
                    .small()
                    .ghost()
                    .icon_only()
                    .disabled(!state.can_step_ui_scale_up())
                    .tooltip("Zoom in · Ctrl+=")
                    .clicked()
                {
                    state.step_ui_scale_up();
                }
                if ui
                    .button("Reset")
                    .small()
                    .ghost()
                    .disabled(state.is_default_ui_scale())
                    .tooltip("Reset scale to 100% · Ctrl+0")
                    .clicked()
                {
                    state.reset_ui_scale();
                }
            });
        },
    );
}

fn render_tray(state: &mut UiState, theme: &Theme, ui: &mut Ui<'_>) {
    let description = match &state.tray.unavailable {
        Some(reason) if state.tray.enabled => {
            format!("This desktop has no place for status icons: {reason}")
        }
        _ => "Shows Klang in the panel, and keeps it there when the window closes.".to_owned(),
    };
    setting_row(theme, ui, "Tray icon", &description, |ui| {
        let mut on = state.tray.enabled;
        if ui
            .switch(&mut on, "")
            .min_w(36.0)
            .min_h(24.0)
            .aria_label("Tray icon")
            .changed()
        {
            state.toggle_tray();
        }
    });
}

fn render_profiles(
    state: &mut UiState,
    theme: &Theme,
    commands: &mut Vec<UiCommand>,
    ui: &mut Ui<'_>,
) {
    let busy = state.transfer.busy();
    let mut export: Option<(String, std::path::PathBuf)> = None;
    card(theme, ui, "PROFILES", |ui| {
        render_auto_save(state, theme, commands, ui);
        ui.separator();
        if state.profiles.is_empty() {
            setting_row(
                theme,
                ui,
                "No saved profiles",
                "Create one from the current setup with New profile, or import one below.",
                |_| {},
            );
        }
        for (idx, profile) in state.profiles.iter().enumerate() {
            if idx > 0 {
                ui.separator();
            }
            let name = profile.name.clone();
            let active = profile.active || state.active_profile.as_deref() == Some(name.as_str());
            let desc = if active { "Active" } else { "" };
            ui.key(("profile", idx), |ui| {
                setting_row(theme, ui, &name, desc, |ui| {
                    if !active && ui.button("Load").small().outline().clicked() {
                        commands.push(UiCommand::LoadProfile { name: name.clone() });
                    }
                    if ui
                        .button("Save")
                        .icon(IconName::Save)
                        .ghost()
                        .small()
                        .tooltip("Overwrite with the current setup")
                        .clicked()
                    {
                        commands.push(UiCommand::SaveProfile { name: name.clone() });
                    }
                    let key = ("profile-export", name.as_str());
                    if ui
                        .button(format!("Export {name}"))
                        .icon(IconName::Upload)
                        .ghost()
                        .small()
                        .icon_only()
                        .disabled(busy)
                        .tooltip("Export to a file")
                        .clicked()
                    {
                        ui.show_file_dialog(
                            key,
                            FileDialog::save_file()
                                .title(format!("Export profile “{name}”"))
                                .file_name(format!("{name}.toml"))
                                .filter("Klang profile", &["toml"]),
                        );
                    }
                    if let Some([path]) = ui.file_dialog_result(key) {
                        export = Some((name.clone(), path.clone()));
                    }
                });
            });
        }
        ui.separator();
        crate::settings_transfer::render_profile_create(state, theme, ui);
        ui.separator();
        crate::settings_transfer::render_profile_import(state, theme, ui);
    });
    if let Some((name, path)) = export {
        state.start_transfer(crate::transfer::TransferCommand::ExportProfile { name, path });
    }
}

/// First row of the Profiles card: `klangd`'s auto-save switch (`config.update`).
fn render_auto_save(
    state: &UiState,
    theme: &Theme,
    commands: &mut Vec<UiCommand>,
    ui: &mut Ui<'_>,
) {
    let settings = state.settings.as_ref();
    let description = match settings {
        Some(s) if s.auto_save => {
            "Changes are saved to the active profile and settings as you make them."
        }
        Some(_) => "Changes stay unsaved until you press Save on a profile.",
        None => "Waiting for klangd to report its settings.",
    };
    setting_row(theme, ui, "Auto-save", description, |ui| {
        let mut on = settings.is_some_and(|s| s.auto_save);
        if ui
            .switch(&mut on, "")
            .aria_label("Auto-save")
            .disabled(settings.is_none() || !state.connected)
            .changed()
        {
            commands.push(UiCommand::SetAutoSave(on));
        }
    });
}

#[expect(
    clippy::too_many_lines,
    reason = "auto-routing rules list plus inline add-rule form"
)]
fn render_rules(
    state: &mut UiState,
    theme: &Theme,
    commands: &mut Vec<UiCommand>,
    ui: &mut Ui<'_>,
) {
    let sinks: Vec<(String, String)> = state
        .virtual_nodes
        .iter()
        .filter(|v| v.kind == VirtualNodeKind::Sink)
        .map(|v| (v.id.clone(), v.label.clone()))
        .collect();
    if !sinks
        .iter()
        .any(|(id, _)| id == &state.settings_rule.target)
    {
        state.settings_rule.target = sinks.first().map_or_else(String::new, |(id, _)| id.clone());
    }

    let mut match_field = state.settings_rule.match_field;
    let mut pattern = state.settings_rule.pattern.clone();
    let mut target = state.settings_rule.target.clone();
    let mut text_focused = false;

    card(theme, ui, "AUTO-ROUTING RULES", |ui| {
        if state.rules.is_empty() {
            setting_row(
                theme,
                ui,
                "No rules",
                "Rules move matching apps to a channel as soon as they start playing.",
                |_| {},
            );
        }
        for (idx, rule) in state.rules.iter().enumerate() {
            if idx > 0 {
                ui.separator();
            }
            let field = match_field_label(rule.match_field);
            let target_label = state.target_label(&rule.target);
            let title = format!("{} → {target_label}", rule.pattern);
            let desc = format!("{field} matches “{}”", rule.pattern);
            ui.key(("rule", idx), |ui| {
                setting_row(theme, ui, &title, &desc, |ui| {
                    if ui
                        .button("Remove rule")
                        .icon(IconName::Trash)
                        .ghost()
                        .small()
                        .icon_only()
                        .tooltip("Remove rule")
                        .clicked()
                    {
                        commands.push(UiCommand::RemoveRule {
                            id: rule.id.clone(),
                        });
                    }
                });
            });
        }

        if !sinks.is_empty() {
            ui.separator();
            ui.column().w_fill().px(16).py(12).gap(8).children(|ui| {
                ui.text("Add rule")
                    .text_size(12)
                    .font_medium()
                    .text_color(theme.foreground);
                ui.row()
                    .w_fill()
                    .gap(8)
                    .items_center()
                    .flex_wrap()
                    .children(|ui| {
                        let field_options = [
                            (RuleMatchField::Binary, "Binary"),
                            (RuleMatchField::AppName, "App name"),
                            (RuleMatchField::MediaRole, "Media role"),
                        ];
                        drop(ui.select(&mut match_field, &field_options).small());

                        let placeholder = match match_field {
                            RuleMatchField::Binary => "Pattern (e.g. *firefox*)",
                            RuleMatchField::AppName => "App name (e.g. Discord)",
                            RuleMatchField::MediaRole => "Role (e.g. Game)",
                        };
                        let input = ui
                            .text_input(&mut pattern)
                            .placeholder(placeholder)
                            .w(190)
                            .small()
                            .response();
                        text_focused = input.focused();

                        let sink_options: Vec<(String, &str)> = sinks
                            .iter()
                            .map(|(id, label)| (id.clone(), label.as_str()))
                            .collect();
                        drop(ui.select(&mut target, &sink_options).small());

                        let trimmed = pattern.trim().to_owned();
                        let duplicate = !trimmed.is_empty()
                            && find_exact_rule(&state.rules, &target, match_field, &trimmed)
                                .is_some();
                        let can_add = !trimmed.is_empty() && !target.is_empty() && !duplicate;
                        let submit = (input.submitted() && can_add)
                            || ui
                                .button("Add rule")
                                .primary()
                                .small()
                                .disabled(!can_add)
                                .clicked();
                        if submit {
                            commands.push(UiCommand::AddRule {
                                match_field,
                                pattern: trimmed,
                                target: target.clone(),
                            });
                            pattern.clear();
                        }
                    });

                if match_field == RuleMatchField::MediaRole {
                    ui.row().w_fill().gap(4).flex_wrap().children(|ui| {
                        for role in COMMON_MEDIA_ROLES {
                            if ui.button(*role).outline().small().clicked() {
                                (*role).clone_into(&mut pattern);
                            }
                        }
                    });
                }
            });
        }
    });

    state.settings_rule.match_field = match_field;
    state.settings_rule.pattern = pattern;
    state.settings_rule.target = target;
    state.settings_rule.text_focused = text_focused;
}

fn render_history(state: &UiState, theme: &Theme, commands: &mut Vec<UiCommand>, ui: &mut Ui<'_>) {
    card(theme, ui, "RECENT HISTORY", |ui| {
        if state.history.is_empty() {
            setting_row(
                theme,
                ui,
                "Nothing to undo yet",
                "Edits from the GUI, CLI, scripts, and agents share one timeline.",
                |_| {},
            );
            return;
        }
        for (idx, entry) in state.history.iter().rev().take(8).enumerate() {
            if idx > 0 {
                ui.separator();
            }
            let desc = format!("rev {} · {:?}", entry.revision.0, entry.source);
            ui.key(("hist", idx), |ui| {
                setting_row(theme, ui, &entry.label, &desc, |ui| {
                    if idx == 0 && ui.button("Undo").small().outline().clicked() {
                        commands.push(UiCommand::Undo);
                    }
                });
            });
        }
    });
}

/// Performance card: live audio latency, DSP CPU, xruns, and per-process RSS.
fn render_performance(state: &UiState, theme: &Theme, ui: &mut Ui<'_>) {
    card(theme, ui, "PERFORMANCE", |ui| match &state.engine.metrics {
        Fetch::Idle | Fetch::Loading => {
            let msg = if state.connected {
                "Reading latency and memory stats..."
            } else {
                "Connect to klangd to see live performance stats."
            };
            setting_row(theme, ui, "Performance", msg, |_| {});
        }
        Fetch::Failed(err) => {
            setting_row(theme, ui, "Performance unavailable", err, |_| {});
        }
        Fetch::Ready(metrics) => {
            let audio = &metrics.audio;
            let xrun_label = if audio.xruns == 1 { "xrun" } else { "xruns" };
            setting_row(
                theme,
                ui,
                "Audio latency",
                &format!(
                    "{} Hz · {} frames · {:.1}% DSP CPU · {} {xrun_label}",
                    audio.sample_rate, audio.quantum, audio.dsp_cpu_percent, audio.xruns
                ),
                |ui| {
                    ui.text(format!("{:.1} ms", audio.latency_ms))
                        .mono()
                        .text_size(12)
                        .font_semibold()
                        .truncate()
                        .tabular_nums(true)
                        .text_color(theme.foreground);
                },
            );
            ui.separator();
            setting_row(
                theme,
                ui,
                "Memory",
                &format!(
                    "{} running Klang {}",
                    metrics.processes.len(),
                    if metrics.processes.len() == 1 {
                        "process"
                    } else {
                        "processes"
                    }
                ),
                |ui| {
                    ui.text(crate::engine::format_bytes(metrics.total_rss_bytes))
                        .mono()
                        .text_size(12)
                        .font_semibold()
                        .truncate()
                        .tabular_nums(true)
                        .text_color(theme.foreground);
                },
            );
            if !metrics.processes.is_empty() {
                ui.separator();
                ui.column().w_fill().px(16).py(12).gap(6).children(|ui| {
                    for proc in &metrics.processes {
                        ui.row().w_fill().gap(12).items_center().children(|ui| {
                            ui.text(&proc.name)
                                .text_size(11)
                                .truncate()
                                .text_color(theme.foreground);
                            ui.text(format!(
                                "{} · PID {}",
                                crate::engine::process_kind_label(proc.kind),
                                proc.pid
                            ))
                            .text_size(11)
                            .truncate()
                            .tabular_nums(true)
                            .text_color(theme.muted_foreground);
                            ui.spacer();
                            ui.text(crate::engine::format_bytes(proc.rss_bytes))
                                .mono()
                                .text_size(11)
                                .truncate()
                                .tabular_nums(true)
                                .text_color(theme.foreground);
                        });
                    }
                });
            }
        }
    });
}

/// Engine card: connection status, build details, restart, and where updates come from.
fn render_engine(
    state: &mut UiState,
    theme: &Theme,
    commands: &mut Vec<UiCommand>,
    ui: &mut Ui<'_>,
) {
    let engine = &state.engine;
    let info = engine.info.ready();
    let restarting = engine.restarting();
    let notice = engine.notice();
    let can_restart = state.connected && engine.can_restart() && !restarting;
    let mut open_releases = false;
    card(theme, ui, "ENGINE", |ui| {
        let status = if restarting {
            "Restarting engine..."
        } else if state.connected {
            "Connected"
        } else {
            "Offline, reconnecting"
        };
        let version = info.map_or(state.daemon_version.as_str(), |i| i.version.as_str());
        setting_row(
            theme,
            ui,
            &format!("klangd {version}"),
            &format!(
                "{status} · {} Hz · {} frames · revision {}",
                state.sample_rate_hz, state.quantum, state.revision.0
            ),
            |_| {},
        );
        if let Some(notice) = notice.as_ref().filter(|_| !restarting) {
            ui.column().w_fill().px(16).pb(12).children(|ui| {
                notice_box(theme, ui, &notice.message());
            });
        }
        ui.separator();
        render_engine_details(engine, info, version, theme, ui);
        ui.separator();
        let restart_hint = if restarting {
            "Restarting engine..."
        } else if let Fetch::Failed(err) = &engine.info {
            err.as_str()
        } else {
            "Audio drops for a moment. Channels, routing, and levels come back as they were."
        };
        setting_row(theme, ui, "Restart engine", restart_hint, |ui| {
            if ui
                .button("Restart engine")
                .icon(IconName::Refresh)
                .small()
                .outline()
                .disabled(!can_restart)
                .clicked()
            {
                commands.push(UiCommand::RestartEngine);
            }
        });
        ui.separator();
        let source = info.map(|i| i.install_source);
        let guidance = source.map_or(
            "Waiting for klangd to report how it was installed.",
            crate::engine::update_guidance,
        );
        setting_row(theme, ui, "Updates", guidance, |ui| {
            if source == Some(InstallSource::Manual)
                && ui
                    .button("Open releases page")
                    .icon(IconName::ExternalLink)
                    .small()
                    .ghost()
                    .clicked()
            {
                open_releases = true;
            }
        });
    });
    if open_releases {
        state.local_requests.push(LocalRequest::OpenReleasesPage);
    }
}

/// Label and value lines for the engine's build details.
fn render_engine_details(
    engine: &crate::engine::EngineState,
    info: Option<&klang_protocol::DaemonInfo>,
    version: &str,
    theme: &Theme,
    ui: &mut Ui<'_>,
) {
    let not_reported = "Not reported";
    let rows = [
        ("Engine version", version.to_owned()),
        ("GUI version", engine.gui_version.clone()),
        (
            "Installed from",
            info.map_or(not_reported, |i| {
                crate::engine::install_source_label(i.install_source)
            })
            .to_owned(),
        ),
        (
            "Supervisor",
            info.map_or(not_reported, |i| {
                crate::engine::supervisor_label(i.supervisor)
            })
            .to_owned(),
        ),
        (
            "Uptime",
            info.map_or_else(
                || not_reported.to_owned(),
                |i| crate::engine::format_uptime(i.uptime_secs),
            ),
        ),
    ];
    ui.column().w_fill().px(16).py(12).children(|ui| {
        ui.description_list().children(|list| {
            for (label, value) in rows {
                list.item(label).children(|item_ui| {
                    item_ui
                        .text(value)
                        .text_size(11)
                        .tabular_nums(true)
                        .text_color(theme.foreground);
                });
            }
        });
    });
}

/// Warning-tinted line with an alert icon, used for the pending-restart notice.
pub(crate) fn notice_box(theme: &Theme, ui: &mut Ui<'_>, text: &str) {
    ui.row()
        .w_fill()
        .gap(6)
        .px(8)
        .py(6)
        .rounded(6)
        .bg(theme.warning.alpha(0.10))
        .children(|ui| {
            ui.icon(IconName::Alert).size(12).text_color(theme.warning);
            ui.text(text).text_size(11).text_color(theme.foreground);
        });
}
