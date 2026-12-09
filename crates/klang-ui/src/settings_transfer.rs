//! Settings cards for moving configuration in and out of Klang: new profiles, settings bundles,
//! single profiles, and EasyEffects migration; plus the report dialog every import ends in.

use cpui::{FileDialog, IconName, Theme, Ui};
use klang_protocol::{
    CreateProfileParams, EasyEffectsDirection, EasyEffectsDiscoveryResult,
    MigrateEasyEffectsParams, SettingsImportMode, VirtualNodeKind,
};

use crate::settings::{card, setting_row};
use crate::state::{Fetch, UiState};
use crate::transfer::{
    ChainEdit, DEFAULT_EASYEFFECTS_PROFILE, NewProfileName, ProfileCreateDraft, ProfileImportDraft,
    ReportTone, TransferCommand, TransferOp, count, direction_label, display_path,
    new_profile_name, profile_name_from_path, slug,
};
use crate::widgets::hline;

const SETTINGS_EXPORT: &str = "settings-export";
const SETTINGS_IMPORT: &str = "settings-import";
const REPLACE_CONFIRM: &str = "settings-replace-confirm";
const PROFILE_IMPORT_FILE: &str = "profile-import-file";
const PROFILE_IMPORT_DIALOG: &str = "profile-import";
const PROFILE_CREATE_DIALOG: &str = "profile-create";
const EASYEFFECTS_FOLDER: &str = "easyeffects-folder";
const REPORT_DIALOG: &str = "transfer-report";

/// A row of the Profiles card: name a new profile, copied from the current setup or empty.
pub(crate) fn render_profile_create(state: &mut UiState, theme: &Theme, ui: &mut Ui<'_>) {
    let busy = state.transfer.busy();
    setting_row(
        theme,
        ui,
        "New profile",
        "Save the current setup under a new name, or start from an empty one.",
        |ui| {
            if state.transfer.is_pending(TransferOp::CreateProfile) {
                ui.spinner().size(12);
            }
            if ui
                .button("New profile")
                .icon(IconName::Plus)
                .small()
                .outline()
                .disabled(busy || !state.connected)
                .clicked()
            {
                state.transfer.create_draft = Some(ProfileCreateDraft::default());
            }
        },
    );
    render_profile_create_dialog(state, theme, ui);
}

fn render_profile_create_dialog(state: &mut UiState, theme: &Theme, ui: &mut Ui<'_>) {
    // Borrowed in place: the radio group is told apart by where `copy_current` lives.
    let busy = state.transfer.busy();
    let connected = state.connected;
    let profiles = &state.profiles;
    let Some(draft) = state.transfer.create_draft.as_mut() else {
        return;
    };
    if !draft.opened {
        draft.opened = true;
        ui.open_dialog(PROFILE_CREATE_DIALOG);
    }
    let mut submit = false;
    let mut cancel = false;
    ui.dialog(PROFILE_CREATE_DIALOG)
        .title("New profile")
        .children(|ui| {
            ui.column().w_fill().gap(14).children(|ui| {
                ui.column().w_fill().gap(4).children(|ui| {
                    ui.text("Name").text_size(12).text_color(theme.foreground);
                    let resp = ui
                        .text_input(&mut draft.name)
                        .w_fill()
                        .autofocus()
                        .max_length(64)
                        .placeholder("late-night")
                        .aria_label("Profile name")
                        .response();
                    submit |= resp.submitted();
                    match new_profile_name(&draft.name, profiles) {
                        NewProfileName::Taken(name) => {
                            ui.alert(format!("A profile named “{name}” already exists."))
                                .danger();
                        }
                        NewProfileName::Free(name) if name != draft.name.trim() => {
                            ui.text(format!("Saved as “{name}”"))
                                .text_size(11)
                                .text_color(theme.muted_foreground);
                        }
                        NewProfileName::Free(_) | NewProfileName::Empty => {}
                    }
                });
                ui.column().w_fill().gap(6).children(|ui| {
                    ui.text("Start from")
                        .text_size(12)
                        .text_color(theme.foreground);
                    ui.radio(&mut draft.copy_current, true, "Copy current setup");
                    ui.radio(&mut draft.copy_current, false, "Start empty");
                    let hint = match (draft.copy_current, draft.load) {
                        (true, _) => "Channels, routing, and effects as they are now.",
                        (false, true) => {
                            "No channels or effects. Activating it clears the live setup."
                        }
                        (false, false) => "No channels or effects.",
                    };
                    ui.text(hint)
                        .text_size(11)
                        .text_color(theme.muted_foreground);
                });
                ui.switch(&mut draft.load, "Activate after creating")
                    .aria_label("Activate after creating");
                let ready = connected
                    && !busy
                    && matches!(
                        new_profile_name(&draft.name, profiles),
                        NewProfileName::Free(_)
                    );
                ui.row().w_fill().gap(8).justify_end().children(|ui| {
                    if ui.button("Cancel").ghost().clicked() {
                        cancel = true;
                    }
                    if ui.button("Create").primary().disabled(!ready).clicked() {
                        submit = true;
                    }
                });
            });
        });
    let name = new_profile_name(&draft.name, profiles);
    if submit
        && connected
        && !busy
        && let NewProfileName::Free(name) = name
    {
        let cmd = TransferCommand::CreateProfile(CreateProfileParams {
            name,
            copy_current: draft.copy_current,
            load: draft.load,
        });
        state.transfer.create_draft = None;
        ui.close_dialog(PROFILE_CREATE_DIALOG);
        state.start_transfer(cmd);
    } else if cancel || !ui.is_dialog_open(PROFILE_CREATE_DIALOG) {
        // Cancelled, or closed with Escape or a click outside. (`children` also answers `None`
        // on the frame the dialog opens, before it has faded in.)
        state.transfer.create_draft = None;
        ui.close_dialog(PROFILE_CREATE_DIALOG);
    }
}

/// The last row of the Profiles card: import a profile file under a name of your choice.
pub(crate) fn render_profile_import(state: &mut UiState, theme: &Theme, ui: &mut Ui<'_>) {
    let busy = state.transfer.busy();
    setting_row(
        theme,
        ui,
        "Import a profile",
        "Add a Klang profile file, such as one exported on another machine.",
        |ui| {
            if state.transfer.is_pending(TransferOp::ImportProfile) {
                ui.spinner().size(12);
            }
            if ui
                .button("Import…")
                .icon(IconName::Download)
                .small()
                .outline()
                .disabled(busy || !state.connected)
                .clicked()
            {
                ui.show_file_dialog(
                    PROFILE_IMPORT_FILE,
                    FileDialog::open_file()
                        .title("Import profile")
                        .filter("Klang profile", &["toml"]),
                );
            }
        },
    );
    if let Some([path]) = ui.file_dialog_result(PROFILE_IMPORT_FILE) {
        state.transfer.profile_draft = Some(ProfileImportDraft {
            name: profile_name_from_path(path),
            path: path.clone(),
            load: false,
        });
        ui.open_dialog(PROFILE_IMPORT_DIALOG);
    }
    render_profile_import_dialog(state, theme, ui);
}

fn render_profile_import_dialog(state: &mut UiState, theme: &Theme, ui: &mut Ui<'_>) {
    let Some(mut draft) = state.transfer.profile_draft.clone() else {
        return;
    };
    let mut submit = false;
    let mut cancel = false;
    ui.dialog(PROFILE_IMPORT_DIALOG)
        .title("Import profile")
        .children(|ui| {
            ui.column().w(380).gap(12).children(|ui| {
                ui.text(format!("From {}", display_path(&draft.path)))
                    .text_size(11)
                    .text_color(theme.muted_foreground);
                ui.column().w_fill().gap(4).children(|ui| {
                    ui.text("Profile name")
                        .text_size(12)
                        .text_color(theme.foreground);
                    let resp = ui
                        .text_input(&mut draft.name)
                        .w_fill()
                        .autofocus()
                        .max_length(64)
                        .placeholder("studio")
                        .aria_label("Profile name")
                        .response();
                    submit |= resp.submitted();
                });
                let name = slug(&draft.name);
                let clash = state.profiles.iter().any(|p| p.name == name);
                if clash {
                    ui.alert(format!("Replaces the saved profile “{name}”."))
                        .warning();
                } else if !name.is_empty() && name != draft.name.trim() {
                    ui.text(format!("Saved as “{name}”"))
                        .text_size(11)
                        .text_color(theme.muted_foreground);
                }
                ui.switch(&mut draft.load, "Activate after import")
                    .aria_label("Activate after import");
                ui.row().w_fill().gap(8).justify_end().children(|ui| {
                    if ui.button("Cancel").ghost().clicked() {
                        cancel = true;
                    }
                    let label = if clash { "Replace" } else { "Import" };
                    let ready = state.connected && !state.transfer.busy() && !name.is_empty();
                    if ui.button(label).primary().disabled(!ready).clicked() {
                        submit = true;
                    }
                });
            });
        });
    let name = slug(&draft.name);
    if submit && state.connected && !state.transfer.busy() && !name.is_empty() {
        state.transfer.profile_draft = None;
        ui.close_dialog(PROFILE_IMPORT_DIALOG);
        state.start_transfer(TransferCommand::ImportProfile {
            path: draft.path,
            name,
            load: draft.load,
        });
    } else if cancel || !ui.is_dialog_open(PROFILE_IMPORT_DIALOG) {
        // Cancelled, or closed with Escape or a click outside. (`children` also answers `None`
        // on the frame the dialog opens, before it has faded in.)
        state.transfer.profile_draft = None;
        ui.close_dialog(PROFILE_IMPORT_DIALOG);
    } else {
        state.transfer.profile_draft = Some(draft);
    }
}

/// Backup & restore: the whole configuration as one TOML bundle.
pub(crate) fn render_backup(state: &mut UiState, theme: &Theme, ui: &mut Ui<'_>) {
    let busy = state.transfer.busy();
    let mut import_path = None;
    card(theme, ui, "BACKUP & RESTORE", |ui| {
        setting_row(
            theme,
            ui,
            "Export settings",
            "Global settings, every profile, effect presets, and MIDI mappings in one file.",
            |ui| {
                if state.transfer.is_pending(TransferOp::ExportSettings) {
                    ui.spinner().size(12);
                }
                if ui
                    .button("Export…")
                    .icon(IconName::Upload)
                    .small()
                    .outline()
                    .disabled(busy)
                    .clicked()
                {
                    ui.show_file_dialog(
                        SETTINGS_EXPORT,
                        FileDialog::save_file()
                            .title("Export Klang settings")
                            .file_name("klang-settings.toml")
                            .filter("Klang settings", &["toml"]),
                    );
                }
            },
        );
        hline(theme, ui);
        let mode = state.transfer.import_mode;
        let desc = match mode {
            SettingsImportMode::Merge => {
                "Adds profiles and presets from a bundle; ones with the same name are overwritten."
            }
            SettingsImportMode::Replace => {
                "Removes your profiles and presets, then restores the bundle's."
            }
        };
        setting_row(theme, ui, "Import settings", desc, |ui| {
            let mut next = mode;
            if ui
                .segmented(&mut next)
                .aria_label("Import mode")
                .small()
                .children(|g| {
                    g.item(SettingsImportMode::Merge, "Merge");
                    g.item(SettingsImportMode::Replace, "Replace");
                })
            {
                state.transfer.import_mode = next;
            }
            if state.transfer.is_pending(TransferOp::ImportSettings) {
                ui.spinner().size(12);
            }
            if ui
                .button("Import…")
                .icon(IconName::Download)
                .small()
                .outline()
                .disabled(busy || !state.connected)
                .clicked()
            {
                ui.show_file_dialog(
                    SETTINGS_IMPORT,
                    FileDialog::open_file()
                        .title("Import Klang settings")
                        .filter("Klang settings", &["toml"]),
                );
            }
        });
    });

    if let Some([path]) = ui.file_dialog_result(SETTINGS_EXPORT) {
        state.start_transfer(TransferCommand::ExportSettings { path: path.clone() });
    }
    if let Some([path]) = ui.file_dialog_result(SETTINGS_IMPORT) {
        import_path = Some(path.clone());
    }
    if let Some(path) = import_path {
        match state.transfer.import_mode {
            SettingsImportMode::Merge => state.start_transfer(TransferCommand::ImportSettings {
                path,
                mode: SettingsImportMode::Merge,
            }),
            SettingsImportMode::Replace => {
                state.transfer.replace_pending = Some(path);
                ui.open_dialog(REPLACE_CONFIRM);
            }
        }
    }
    render_replace_confirm(state, ui);
}

fn render_replace_confirm(state: &mut UiState, ui: &mut Ui<'_>) {
    let profiles = state.profiles.len();
    let confirmed = ui
        .alert_dialog(REPLACE_CONFIRM, "Replace all profiles and presets?")
        .description(format!(
            "Your {} and saved effect presets are removed and replaced by the bundle's. \
             Export your settings first to keep a copy.",
            count(profiles, "profile")
        ))
        .confirm("Replace")
        .danger()
        .confirmed();
    if confirmed && let Some(path) = state.transfer.replace_pending.take() {
        state.start_transfer(TransferCommand::ImportSettings {
            path,
            mode: SettingsImportMode::Replace,
        });
    }
}

/// EasyEffects migration: scan, review what was found, then convert it into a profile.
pub(crate) fn render_easyeffects(state: &mut UiState, theme: &Theme, ui: &mut Ui<'_>) {
    let mut scan: Option<ScanRequest> = None;
    card(theme, ui, "MIGRATE FROM EASYEFFECTS", |ui| {
        match state.transfer.easyeffects.clone() {
            Fetch::Idle => {
                setting_row(
                    theme,
                    ui,
                    "Bring over EasyEffects",
                    "Converts your EasyEffects presets and per-device autoload rules into a Klang profile. Nothing changes until you migrate.",
                    |ui| scan_buttons(state, &mut scan, "Scan", ui),
                );
            }
            Fetch::Loading => {
                setting_row(theme, ui, "Scanning for EasyEffects…", "", |ui| {
                    ui.spinner().size(14);
                });
            }
            Fetch::Failed(err) => {
                setting_row(theme, ui, "Could not scan for EasyEffects", &err, |ui| {
                    scan_buttons(state, &mut scan, "Retry", ui);
                });
            }
            Fetch::Ready(found) if found.presets.is_empty() && found.autoloads.is_empty() => {
                let where_ = state.transfer.easyeffects_path.as_deref().map_or_else(
                    || "Looked in ~/.config/easyeffects and the Flatpak folder. Choose its folder if it lives elsewhere.".to_owned(),
                    |p| format!("Nothing found in {p}."),
                );
                setting_row(theme, ui, "No EasyEffects presets found", &where_, |ui| {
                    scan_buttons(state, &mut scan, "Scan again", ui);
                });
                render_warnings(&found, ui);
            }
            Fetch::Ready(found) => render_discovery(state, &found, theme, &mut scan, ui),
        }
    });
    if let Some([path]) = ui.file_dialog_result(EASYEFFECTS_FOLDER) {
        let path = path.display().to_string();
        state.transfer.easyeffects_path = Some(path.clone());
        scan = Some(ScanRequest { path: Some(path) });
    }
    if let Some(ScanRequest { path }) = scan {
        state.start_transfer(TransferCommand::DiscoverEasyEffects { path });
    }
}

/// A requested EasyEffects scan; `path` `None` scans the default locations.
struct ScanRequest {
    path: Option<String>,
}

fn scan_buttons(state: &UiState, scan: &mut Option<ScanRequest>, label: &str, ui: &mut Ui<'_>) {
    let busy = state.transfer.busy();
    if ui
        .button("Choose folder…")
        .icon(IconName::FolderOpen)
        .small()
        .ghost()
        .disabled(busy)
        .tooltip("Scan a specific EasyEffects config folder")
        .clicked()
    {
        ui.show_file_dialog(
            EASYEFFECTS_FOLDER,
            FileDialog::open_folder().title("Choose the EasyEffects config folder"),
        );
    }
    if ui
        .button(label)
        .icon(IconName::Search)
        .small()
        .outline()
        .disabled(busy)
        .clicked()
    {
        *scan = Some(ScanRequest {
            path: state.transfer.easyeffects_path.clone(),
        });
    }
}

fn render_warnings(found: &EasyEffectsDiscoveryResult, ui: &mut Ui<'_>) {
    if found.warnings.is_empty() {
        return;
    }
    ui.column().w_fill().px(16).pb(12).children(|ui| {
        ui.alert(found.warnings.join("\n"))
            .title("Some files could not be read")
            .warning();
    });
}

fn render_discovery(
    state: &mut UiState,
    found: &EasyEffectsDiscoveryResult,
    theme: &Theme,
    scan: &mut Option<ScanRequest>,
    ui: &mut Ui<'_>,
) {
    let outputs = found
        .presets
        .iter()
        .filter(|p| p.direction == EasyEffectsDirection::Output)
        .count();
    let inputs = found.presets.len() - outputs;
    let found_in = if found.config_dirs.is_empty() {
        "EasyEffects".to_owned()
    } else {
        found
            .config_dirs
            .iter()
            .map(|d| display_path(std::path::Path::new(d)))
            .collect::<Vec<_>>()
            .join(", ")
    };
    setting_row(
        theme,
        ui,
        &format!("Found {found_in}"),
        &format!(
            "{} · {} · {}",
            count(outputs, "output preset"),
            count(inputs, "input preset"),
            count(found.autoloads.len(), "device rule")
        ),
        |ui| scan_buttons(state, scan, "Rescan", ui),
    );
    render_warnings(found, ui);

    if !found.autoloads.is_empty() {
        hline(theme, ui);
        sub_heading(
            theme,
            ui,
            "DEVICE RULES",
            "Become device effects in the migrated profile.",
        );
        for (idx, rule) in found.autoloads.iter().enumerate() {
            let device = rule.device_description.as_deref().unwrap_or(&rule.device);
            let present = state.nodes.iter().any(|n| n.name == rule.device);
            let desc = format!(
                "{} · {}{}",
                direction_label(rule.direction),
                rule.device,
                if present { "" } else { " · not connected" }
            );
            ui.key(("ee-rule", idx), |ui| {
                setting_row(
                    theme,
                    ui,
                    &format!("{device} → {}", rule.preset_name),
                    &desc,
                    |_| {},
                );
            });
        }
    }

    render_presets(state, found, theme, ui);
    hline(theme, ui);
    render_migrate_options(state, theme, ui);
}

fn render_presets(
    state: &mut UiState,
    found: &EasyEffectsDiscoveryResult,
    theme: &Theme,
    ui: &mut Ui<'_>,
) {
    if !found.presets.is_empty() {
        hline(theme, ui);
        sub_heading(
            theme,
            ui,
            "PRESETS",
            "Apply one to a channel or device now, or migrate them all below.",
        );
        let mut apply: Option<(String, std::path::PathBuf)> = None;
        for (idx, preset) in found.presets.iter().enumerate() {
            ui.key(("ee-preset", idx), |ui| {
                setting_row(
                    theme,
                    ui,
                    &preset.name,
                    &format!("{} preset", direction_label(preset.direction)),
                    |ui| {
                        let trigger = ui
                            .button("Apply to")
                            .icon_end(IconName::ChevronDown)
                            .small()
                            .ghost()
                            .disabled(state.transfer.busy())
                            .tooltip("Replace a chain with this preset (undoable)")
                            .aria_label(format!("Apply {} to", preset.name))
                            .response();
                        ui.dropdown_menu(&trigger).children(|ui| {
                            if let Some(target) = target_menu(state, preset.direction, ui) {
                                apply = Some((target, preset.path.clone().into()));
                            }
                        });
                    },
                );
            });
        }
        if let Some((target, path)) = apply {
            state.start_transfer(TransferCommand::ImportEasyEffectsPreset {
                target,
                path,
                edit: ChainEdit::Replace,
            });
        }
    }
}

fn sub_heading(theme: &Theme, ui: &mut Ui<'_>, title: &str, hint: &str) {
    ui.row()
        .w_fill()
        .px(16)
        .pt(12)
        .pb(2)
        .gap(8)
        .items_center()
        .children(|ui| {
            ui.text(title)
                .text_size(10)
                .font_semibold()
                .text_color(theme.muted_foreground);
            ui.text(hint)
                .text_size(11)
                .text_color(theme.muted_foreground.alpha(0.8));
        });
}

/// Menu of chains a preset of `direction` can go on: virtual channels, then hardware devices.
/// Returns the picked `dsp.*` target.
fn target_menu(
    state: &UiState,
    direction: EasyEffectsDirection,
    ui: &mut Ui<'_>,
) -> Option<String> {
    let (kind, devices) = match direction {
        EasyEffectsDirection::Output => (VirtualNodeKind::Sink, state.hardware_outputs()),
        EasyEffectsDirection::Input => (VirtualNodeKind::Source, state.hardware_inputs()),
    };
    let mut picked = None;
    let channels: Vec<_> = state
        .virtual_nodes
        .iter()
        .filter(|v| v.kind == kind)
        .collect();
    ui.menu_label("Channels");
    if channels.is_empty() {
        ui.menu_item("No channels").disabled(true);
    }
    for v in channels {
        if ui.menu_item(&v.label).clicked() {
            picked = Some(v.id.clone());
        }
    }
    ui.menu_separator();
    ui.menu_label("Devices");
    if devices.is_empty() {
        ui.menu_item("No devices").disabled(true);
    }
    for d in devices {
        if ui
            .menu_item(format!("{}  ·  {}", d.node.label, d.short))
            .clicked()
        {
            picked = Some(d.node.name.clone());
        }
    }
    picked
}

fn render_migrate_options(state: &mut UiState, theme: &Theme, ui: &mut Ui<'_>) {
    let busy = state.transfer.busy();
    setting_row(
        theme,
        ui,
        "Profile name",
        "Device rules are saved into this profile.",
        |ui| {
            let mut name = state.transfer.migrate.profile.clone();
            let resp = ui
                .text_input(&mut name)
                .small()
                .w(180)
                .max_length(64)
                .placeholder(DEFAULT_EASYEFFECTS_PROFILE)
                .aria_label("Migration profile name")
                .response();
            state.transfer.name_focused = resp.focused();
            state.transfer.migrate.profile = name;
        },
    );
    hline(theme, ui);
    setting_row(
        theme,
        ui,
        "Save effect presets",
        "Also keep each converted effect as a reusable preset.",
        |ui| {
            let mut on = state.transfer.migrate.save_presets;
            if ui
                .switch(&mut on, "")
                .aria_label("Save effect presets")
                .changed()
            {
                state.transfer.migrate.save_presets = on;
            }
        },
    );
    hline(theme, ui);
    setting_row(
        theme,
        ui,
        "Activate now",
        "Load the migrated profile as soon as it is saved.",
        |ui| {
            let mut on = state.transfer.migrate.load_profile;
            if ui
                .switch(&mut on, "")
                .aria_label("Activate migrated profile")
                .changed()
            {
                state.transfer.migrate.load_profile = on;
            }
        },
    );
    hline(theme, ui);
    let name = slug(&state.transfer.migrate.profile);
    let clash = !name.is_empty() && state.profiles.iter().any(|p| p.name == name);
    let desc = if clash {
        format!("Overwrites the saved profile “{name}”.")
    } else {
        "Skipped plugins and anything else worth checking are listed afterwards.".to_owned()
    };
    let mut migrate = false;
    setting_row(theme, ui, "Migrate", &desc, |ui| {
        let pending = state.transfer.is_pending(TransferOp::MigrateEasyEffects);
        if pending {
            ui.spinner().size(12);
        }
        if ui
            .button(if pending { "Migrating…" } else { "Migrate" })
            .icon(IconName::Download)
            .small()
            .primary()
            .disabled(busy)
            .clicked()
        {
            migrate = true;
        }
    });
    if migrate {
        let profile_name = (!name.is_empty()).then_some(name);
        state.start_transfer(TransferCommand::MigrateEasyEffects(
            MigrateEasyEffectsParams {
                path: state.transfer.easyeffects_path.clone(),
                profile_name,
                save_presets: state.transfer.migrate.save_presets,
                load_profile: state.transfer.migrate.load_profile,
            },
        ));
    }
}

/// The dialog every import ends in when there is more to say than a toast holds.
pub(crate) fn render_transfer_report(state: &mut UiState, theme: &Theme, ui: &mut Ui<'_>) {
    if state.transfer.report_unseen {
        state.transfer.report_unseen = false;
        ui.open_dialog(REPORT_DIALOG);
    }
    let Some(report) = state.transfer.report.as_ref() else {
        return;
    };
    let closed = ui
        .dialog(REPORT_DIALOG)
        .title(&report.title)
        .children(|ui| {
            let mut close = false;
            ui.column().w(440).gap(12).children(|ui| {
                let alert = ui.alert(&report.summary);
                match report.tone {
                    ReportTone::Success => alert.success(),
                    ReportTone::Warning => alert.warning(),
                    ReportTone::Danger => alert.danger(),
                };
                if !report.sections.is_empty() {
                    ui.scroll().w_fill().max_h(300).children(|ui| {
                        ui.column().w_fill().gap(12).children(|ui| {
                            for (idx, section) in report.sections.iter().enumerate() {
                                ui.key(("report-section", idx), |ui| {
                                    ui.column().w_fill().gap(4).children(|ui| {
                                        let color = if section.caution {
                                            theme.warning
                                        } else {
                                            theme.muted_foreground
                                        };
                                        ui.text(format!(
                                            "{} · {}",
                                            section.title.to_uppercase(),
                                            section.items.len()
                                        ))
                                        .text_size(10)
                                        .font_semibold()
                                        .text_color(color);
                                        for item in &section.items {
                                            ui.text(item)
                                                .text_size(12)
                                                .text_color(theme.foreground)
                                                .selectable();
                                        }
                                    });
                                });
                            }
                        });
                    });
                }
                ui.row().w_fill().justify_end().children(|ui| {
                    close = ui.button("Done").primary().clicked();
                });
            });
            close
        });
    if closed == Some(true) {
        ui.close_dialog(REPORT_DIALOG);
    }
}
