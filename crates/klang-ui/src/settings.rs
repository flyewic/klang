//! Settings view: appearance, profiles, backup and EasyEffects migration, auto-routing rules,
//! undo history, and daemon info, as a centred column of quiet setting cards.

use cpui::{FileDialog, IconName, Theme, Ui};
use klang_protocol::RuleMatchField;

use crate::state::{LocalRequest, StripDensity, UiCommand, UiState};
use crate::theme::ThemeSource;
use crate::widgets::{caption, hline};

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
                    render_about(state, &theme, ui);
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
        hline(theme, ui);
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
        hline(theme, ui);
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
                hline(theme, ui);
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
        hline(theme, ui);
        crate::settings_transfer::render_profile_create(state, theme, ui);
        hline(theme, ui);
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

fn render_rules(state: &UiState, theme: &Theme, commands: &mut Vec<UiCommand>, ui: &mut Ui<'_>) {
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
                hline(theme, ui);
            }
            let field = match rule.match_field {
                RuleMatchField::AppName => "App name",
                RuleMatchField::Binary => "Binary",
                RuleMatchField::MediaRole => "Media role",
            };
            let target = state
                .virtual_nodes
                .iter()
                .find(|v| v.id == rule.target)
                .map_or(rule.target.as_str(), |v| v.label.as_str());
            let title = format!("{} → {target}", rule.pattern);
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
    });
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
                hline(theme, ui);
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

fn render_about(state: &UiState, theme: &Theme, ui: &mut Ui<'_>) {
    card(theme, ui, "DAEMON", |ui| {
        let status = if state.connected {
            "Connected"
        } else {
            "Offline, reconnecting"
        };
        setting_row(
            theme,
            ui,
            &format!("klangd {}", state.daemon_version),
            &format!(
                "{status} · {} Hz · {} frames · revision {}",
                state.sample_rate_hz, state.quantum, state.revision.0
            ),
            |_| {},
        );
    });
}
