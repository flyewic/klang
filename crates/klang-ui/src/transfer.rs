//! File-based import/export state: settings bundles, profiles, AutoEQ, and EasyEffects migration,
//! plus profile creation, which may reload the live setup just like a profile import.
//!
//! The UI only picks paths and options; `klang-gui` reads and writes the files, calls `klangd`,
//! and hands the answer back as a [`TransferResult`] that becomes a toast or a report dialog.

use std::path::{Path, PathBuf};

use klang_protocol::{
    CreateProfileParams, DspEffectParams, DspSlot, EasyEffectsDirection,
    EasyEffectsDiscoveryResult, ImportEasyEffectsPresetResult, MigrateEasyEffectsParams,
    MigrateEasyEffectsResult, ProfileSummary, SettingsImportMode, SettingsImportResult,
    SkippedEasyEffectsPluginInfo,
};

use crate::state::{Fetch, UiState};

/// Default profile name for an EasyEffects migration (matches `klangd`'s default).
pub const DEFAULT_EASYEFFECTS_PROFILE: &str = "easyeffects";

/// How an imported EasyEffects preset lands on a chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChainEdit {
    /// Append the converted effects after the existing ones.
    Append,
    /// Replace the existing effects.
    Replace,
}

impl ChainEdit {
    /// Value of `replace_chain` in `config.easyeffects.import_preset`.
    pub const fn replaces(self) -> bool {
        matches!(self, Self::Replace)
    }
}

/// A file-backed request that `klang-gui` carries out over `klang-client`.
#[derive(Debug, Clone, PartialEq)]
pub enum TransferCommand {
    /// `config.export`, written to `path`.
    ExportSettings {
        /// Destination `.toml` file.
        path: PathBuf,
    },
    /// `config.import` of the bundle at `path`.
    ImportSettings {
        /// Source `.toml` bundle.
        path: PathBuf,
        /// Merge into or replace existing profiles and presets.
        mode: SettingsImportMode,
    },
    /// `config.export_profile`, written to `path`.
    ExportProfile {
        /// Profile name.
        name: String,
        /// Destination `.toml` file.
        path: PathBuf,
    },
    /// `config.import_profile` of the profile at `path`.
    ImportProfile {
        /// Source `.toml` profile.
        path: PathBuf,
        /// Name to save it under.
        name: String,
        /// Activate it right away.
        load: bool,
    },
    /// `profile.create`: a new profile from the current setup or an empty one.
    CreateProfile(CreateProfileParams),
    /// `dsp.import_autoeq` of the EqualizerAPO / AutoEQ file at `path`.
    ImportAutoEq {
        /// `dsp.*` target.
        target: String,
        /// Source `.txt` file.
        path: PathBuf,
    },
    /// `dsp.export_autoeq`, written to `path`.
    ExportAutoEq {
        /// `dsp.*` target.
        target: String,
        /// Destination `.txt` file.
        path: PathBuf,
    },
    /// `config.easyeffects.import_preset` of the preset at `path`, applied to `target`.
    ImportEasyEffectsPreset {
        /// `dsp.*` target.
        target: String,
        /// Source `.json` preset.
        path: PathBuf,
        /// Append to or replace the target's chain.
        edit: ChainEdit,
    },
    /// `config.easyeffects.discover`.
    DiscoverEasyEffects {
        /// Explicit EasyEffects config folder; `None` scans the default locations.
        path: Option<String>,
    },
    /// `config.easyeffects.migrate`.
    MigrateEasyEffects(MigrateEasyEffectsParams),
}

impl TransferCommand {
    /// Which operation this is.
    pub const fn op(&self) -> TransferOp {
        match self {
            Self::ExportSettings { .. } => TransferOp::ExportSettings,
            Self::ImportSettings { .. } => TransferOp::ImportSettings,
            Self::ExportProfile { .. } => TransferOp::ExportProfile,
            Self::ImportProfile { .. } => TransferOp::ImportProfile,
            Self::CreateProfile(_) => TransferOp::CreateProfile,
            Self::ImportAutoEq { .. } => TransferOp::ImportAutoEq,
            Self::ExportAutoEq { .. } => TransferOp::ExportAutoEq,
            Self::ImportEasyEffectsPreset { .. } => TransferOp::ImportEasyEffectsPreset,
            Self::DiscoverEasyEffects { .. } => TransferOp::DiscoverEasyEffects,
            Self::MigrateEasyEffects(_) => TransferOp::MigrateEasyEffects,
        }
    }
}

/// The kind of a [`TransferCommand`], used for progress and failure reporting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransferOp {
    /// Settings bundle export.
    ExportSettings,
    /// Settings bundle import.
    ImportSettings,
    /// Single profile export.
    ExportProfile,
    /// Single profile import.
    ImportProfile,
    /// New profile.
    CreateProfile,
    /// AutoEQ import.
    ImportAutoEq,
    /// AutoEQ export.
    ExportAutoEq,
    /// EasyEffects preset import.
    ImportEasyEffectsPreset,
    /// EasyEffects discovery scan.
    DiscoverEasyEffects,
    /// Full EasyEffects migration.
    MigrateEasyEffects,
}

impl TransferOp {
    /// Progress label, shown while the operation runs.
    pub const fn progress(self) -> &'static str {
        match self {
            Self::ExportSettings => "Exporting settings…",
            Self::ImportSettings => "Importing settings…",
            Self::ExportProfile => "Exporting profile…",
            Self::ImportProfile => "Importing profile…",
            Self::CreateProfile => "Creating profile…",
            Self::ImportAutoEq => "Importing AutoEQ…",
            Self::ExportAutoEq => "Exporting AutoEQ…",
            Self::ImportEasyEffectsPreset => "Importing EasyEffects preset…",
            Self::DiscoverEasyEffects => "Scanning for EasyEffects…",
            Self::MigrateEasyEffects => "Migrating from EasyEffects…",
        }
    }

    /// Title of the failure report.
    pub const fn failure_title(self) -> &'static str {
        match self {
            Self::ExportSettings => "Could not export settings",
            Self::ImportSettings => "Could not import settings",
            Self::ExportProfile => "Could not export profile",
            Self::ImportProfile => "Could not import profile",
            Self::CreateProfile => "Could not create profile",
            Self::ImportAutoEq => "Could not import AutoEQ",
            Self::ExportAutoEq => "Could not export AutoEQ",
            Self::ImportEasyEffectsPreset => "Could not import EasyEffects preset",
            Self::DiscoverEasyEffects => "Could not scan for EasyEffects",
            Self::MigrateEasyEffects => "Could not migrate from EasyEffects",
        }
    }
}

/// The answer to a [`TransferCommand`].
#[derive(Debug, Clone, PartialEq)]
pub enum TransferResult {
    /// Settings bundle written.
    SettingsExported {
        /// Destination file.
        path: PathBuf,
    },
    /// Settings bundle imported.
    SettingsImported(SettingsImportResult),
    /// Profile written.
    ProfileExported {
        /// Profile name.
        name: String,
        /// Destination file.
        path: PathBuf,
    },
    /// Profile imported.
    ProfileImported {
        /// The saved profile.
        profile: ProfileSummary,
        /// Whether it was activated.
        loaded: bool,
    },
    /// Profile created.
    ProfileCreated {
        /// The new profile.
        profile: ProfileSummary,
        /// Whether it was activated.
        loaded: bool,
    },
    /// AutoEQ applied as `target`'s parametric EQ.
    AutoEqImported {
        /// `dsp.*` target.
        target: String,
        /// The created or replaced EQ slot.
        slot: DspSlot,
    },
    /// AutoEQ file written.
    AutoEqExported {
        /// `dsp.*` target.
        target: String,
        /// Destination file.
        path: PathBuf,
    },
    /// EasyEffects preset converted onto `target`.
    EasyEffectsPresetImported {
        /// `dsp.*` target.
        target: String,
        /// Preset file name, for the report.
        file: String,
        /// Whether the chain was appended to or replaced.
        edit: ChainEdit,
        /// Conversion result.
        result: ImportEasyEffectsPresetResult,
    },
    /// EasyEffects discovery answered.
    EasyEffectsDiscovered(EasyEffectsDiscoveryResult),
    /// EasyEffects migration finished.
    EasyEffectsMigrated(MigrateEasyEffectsResult),
    /// The file could not be read or written, or `klangd` refused.
    Failed {
        /// Which operation failed.
        op: TransferOp,
        /// Human-readable reason.
        error: String,
    },
}

/// Tone of a [`TransferReport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportTone {
    /// Done without caveats.
    Success,
    /// Done, but something was skipped or needs attention.
    Warning,
    /// Not done.
    Danger,
}

/// A finished import shown in a dialog: what changed, then anything skipped or worth checking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferReport {
    /// Dialog title.
    pub title: String,
    /// Overall outcome.
    pub tone: ReportTone,
    /// One-line outcome.
    pub summary: String,
    /// Titled lists (imported items, skipped plugins, warnings); empty lists are left out.
    pub sections: Vec<ReportSection>,
}

/// One titled list in a [`TransferReport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportSection {
    /// Heading.
    pub title: String,
    /// Whether the items are problems (skipped, warnings) rather than results.
    pub caution: bool,
    /// Items, one per line.
    pub items: Vec<String>,
}

/// A profile file picked for import, waiting for a name in the import dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileImportDraft {
    /// Source file.
    pub path: PathBuf,
    /// Name to save it under (prefilled from the file name).
    pub name: String,
    /// Activate after import.
    pub load: bool,
}

/// A profile being named in the new-profile dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileCreateDraft {
    /// Name as typed; saved as its [`slug`].
    pub name: String,
    /// Copy the current setup into the new profile; `false` starts empty.
    pub copy_current: bool,
    /// Activate after creating.
    pub load: bool,
    /// Whether the dialog has been opened for this draft.
    pub opened: bool,
}

impl Default for ProfileCreateDraft {
    fn default() -> Self {
        Self {
            name: String::new(),
            copy_current: true,
            load: true,
            opened: false,
        }
    }
}

/// What the new-profile dialog would save a typed name as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NewProfileName {
    /// Nothing usable typed yet.
    Empty,
    /// A saved profile already has this slug; `profile.create` would refuse it.
    Taken(String),
    /// A free slug.
    Free(String),
}

/// Checks a typed profile name against the saved profiles.
pub(crate) fn new_profile_name(text: &str, profiles: &[ProfileSummary]) -> NewProfileName {
    let name = slug(text);
    if name.is_empty() {
        NewProfileName::Empty
    } else if profiles.iter().any(|p| p.name == name) {
        NewProfileName::Taken(name)
    } else {
        NewProfileName::Free(name)
    }
}

/// Options chosen for an EasyEffects migration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrateOptions {
    /// Profile name the device rules are saved into.
    pub profile: String,
    /// Save converted effects as reusable presets.
    pub save_presets: bool,
    /// Load the migrated profile once saved.
    pub load_profile: bool,
}

impl Default for MigrateOptions {
    fn default() -> Self {
        Self {
            profile: DEFAULT_EASYEFFECTS_PROFILE.to_owned(),
            save_presets: true,
            load_profile: false,
        }
    }
}

/// Import/export UI state.
#[derive(Debug, Clone)]
pub struct TransferState {
    /// Merge or replace for the next settings import.
    pub import_mode: SettingsImportMode,
    /// Bundle picked for a replacing import, waiting for confirmation.
    pub replace_pending: Option<PathBuf>,
    /// Profile file picked for import, waiting for a name.
    pub profile_draft: Option<ProfileImportDraft>,
    /// New profile being named, while its dialog is open.
    pub create_draft: Option<ProfileCreateDraft>,
    /// Operation in flight, if any.
    pub pending: Option<TransferOp>,
    /// Last EasyEffects discovery.
    pub easyeffects: Fetch<EasyEffectsDiscoveryResult>,
    /// EasyEffects config folder chosen by the user; `None` scans the default locations.
    pub easyeffects_path: Option<String>,
    /// Options for the next EasyEffects migration.
    pub migrate: MigrateOptions,
    /// Whether the migration profile-name field has the keyboard.
    pub name_focused: bool,
    /// Last finished import, shown in the report dialog.
    pub report: Option<TransferReport>,
    /// Whether the report dialog still has to be opened for `report`.
    pub report_unseen: bool,
}

impl Default for TransferState {
    fn default() -> Self {
        Self {
            import_mode: SettingsImportMode::Merge,
            replace_pending: None,
            profile_draft: None,
            create_draft: None,
            pending: None,
            easyeffects: Fetch::Idle,
            easyeffects_path: None,
            migrate: MigrateOptions::default(),
            name_focused: false,
            report: None,
            report_unseen: false,
        }
    }
}

impl TransferState {
    /// Whether `op` is in flight.
    pub fn is_pending(&self, op: TransferOp) -> bool {
        self.pending == Some(op)
    }

    /// Whether any operation is in flight.
    pub const fn busy(&self) -> bool {
        self.pending.is_some()
    }

    fn show_report(&mut self, report: TransferReport) {
        self.report = Some(report);
        self.report_unseen = true;
    }
}

impl UiState {
    /// Queues a file transfer.
    pub fn start_transfer(&mut self, cmd: TransferCommand) {
        self.push_command(crate::state::UiCommand::Transfer(cmd));
    }

    /// Applies the answer to a [`TransferCommand`]: a toast for quick ones, a report dialog for
    /// imports that may have skipped something.
    pub fn apply_transfer(&mut self, result: TransferResult) {
        self.transfer.pending = None;
        match result {
            TransferResult::SettingsExported { path } => {
                self.toast = Some(format!("Exported settings to {}", display_path(&path)));
            }
            TransferResult::SettingsImported(r) => {
                let report = settings_report(&r, self.transfer.import_mode);
                self.transfer.show_report(report);
            }
            TransferResult::ProfileExported { name, path } => {
                self.toast = Some(format!("Exported “{name}” to {}", display_path(&path)));
            }
            TransferResult::ProfileImported { profile, loaded } => {
                self.toast = Some(if loaded {
                    format!("Imported and activated profile “{}”", profile.name)
                } else {
                    format!("Imported profile “{}”", profile.name)
                });
            }
            TransferResult::ProfileCreated { profile, loaded } => {
                self.toast = Some(if loaded {
                    format!("Created and activated profile “{}”", profile.name)
                } else {
                    format!("Created profile “{}”", profile.name)
                });
            }
            TransferResult::AutoEqImported { target, slot } => {
                let bands = if let DspEffectParams::ParametricEq { bands, .. } = &slot.effect {
                    bands.len()
                } else {
                    0
                };
                let label = self.target_label(&target);
                self.toast = Some(format!(
                    "Applied AutoEQ to {label}: {bands} band{}",
                    plural(bands)
                ));
                self.select_slot_by_id(&target, &slot.slot_id);
            }
            TransferResult::AutoEqExported { target, path } => {
                let label = self.target_label(&target);
                self.toast = Some(format!("Exported {label}'s EQ to {}", display_path(&path)));
            }
            TransferResult::EasyEffectsPresetImported {
                target,
                file,
                edit,
                result,
            } => {
                let label = self.target_label(&target);
                let report = preset_report(&label, &file, edit, &result);
                if report.tone == ReportTone::Success {
                    self.toast = Some(report.summary);
                } else {
                    self.transfer.show_report(report);
                }
            }
            TransferResult::EasyEffectsDiscovered(found) => {
                self.transfer.easyeffects = Fetch::Ready(found);
            }
            TransferResult::EasyEffectsMigrated(r) => {
                self.transfer.show_report(migrate_report(&r));
            }
            TransferResult::Failed { op, error } => {
                if op == TransferOp::DiscoverEasyEffects {
                    self.transfer.easyeffects = Fetch::Failed(error);
                } else {
                    self.transfer.show_report(TransferReport {
                        title: op.failure_title().to_owned(),
                        tone: ReportTone::Danger,
                        summary: error,
                        sections: Vec::new(),
                    });
                }
            }
        }
    }

    /// Display label of a `dsp.*` target (virtual ID or device `node.name`).
    pub(crate) fn target_label(&self, target: &str) -> String {
        self.virtual_nodes
            .iter()
            .find(|v| v.id == target)
            .map(|v| v.label.clone())
            .or_else(|| {
                self.nodes
                    .iter()
                    .find(|n| n.name == target)
                    .map(|n| n.label.clone())
            })
            .unwrap_or_else(|| target.to_owned())
    }

    fn select_slot_by_id(&mut self, target: &str, slot_id: &str) {
        let Some(fx) = self.fx_target() else {
            return;
        };
        if fx.id != target {
            return;
        }
        if let Some(idx) = fx.dsp_chain.iter().position(|s| s.slot_id == slot_id) {
            self.selected_dsp_slot = idx;
        }
    }
}

impl UiState {
    /// Demo EasyEffects discovery for headless scenes and tests.
    pub(crate) fn demo_easyeffects(&mut self) {
        use klang_protocol::{EasyEffectsAutoloadInfo, EasyEffectsPresetInfo};
        let preset = |name: &str, direction| EasyEffectsPresetInfo {
            name: name.to_owned(),
            direction,
            path: format!("/home/demo/.config/easyeffects/output/{name}.json"),
        };
        let speakers = self.hardware_outputs().first().map_or_else(
            || "alsa_output.speakers".to_owned(),
            |d| d.node.name.clone(),
        );
        self.transfer.easyeffects = Fetch::Ready(EasyEffectsDiscoveryResult {
            config_dirs: vec!["/home/demo/.config/easyeffects".to_owned()],
            presets: vec![
                preset("HD650 AutoEQ", EasyEffectsDirection::Output),
                preset("Bass Boost", EasyEffectsDirection::Output),
                preset("Broadcast Voice", EasyEffectsDirection::Input),
            ],
            autoloads: vec![
                EasyEffectsAutoloadInfo {
                    device: speakers,
                    device_description: Some("Studio Monitors".to_owned()),
                    device_profile: None,
                    preset_name: "Bass Boost".to_owned(),
                    direction: EasyEffectsDirection::Output,
                },
                EasyEffectsAutoloadInfo {
                    device: "alsa_output.usb-Sennheiser_HD650".to_owned(),
                    device_description: Some("USB DAC".to_owned()),
                    device_profile: None,
                    preset_name: "HD650 AutoEQ".to_owned(),
                    direction: EasyEffectsDirection::Output,
                },
            ],
            warnings: Vec::new(),
        });
    }

    /// Demo migration report for headless scenes.
    pub(crate) fn demo_transfer_report(&mut self) {
        self.apply_transfer(TransferResult::EasyEffectsMigrated(
            MigrateEasyEffectsResult {
                profile_name: DEFAULT_EASYEFFECTS_PROFILE.to_owned(),
                profile_saved: true,
                profile_loaded: false,
                migrated_presets: vec![
                    "output/HD650 AutoEQ".to_owned(),
                    "output/Bass Boost".to_owned(),
                    "input/Broadcast Voice".to_owned(),
                ],
                mapped_devices: vec!["alsa_output.usb-Sennheiser_HD650".to_owned()],
                saved_presets: Vec::new(),
                skipped_plugins: vec![SkippedEasyEffectsPluginInfo {
                    plugin_key: "convolver#0".to_owned(),
                    plugin_type: "convolver".to_owned(),
                    reason: "convolution has no Klang equivalent yet".to_owned(),
                }],
                warnings: vec![
                    "Studio Monitors: preset “Bass Boost” uses an unsupported crossfeed stage"
                        .to_owned(),
                ],
            },
        ));
    }
}

/// `~`-abbreviated path for messages.
pub(crate) fn display_path(path: &Path) -> String {
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
        && let Ok(rest) = path.strip_prefix(&home)
    {
        return format!("~/{}", rest.display());
    }
    path.display().to_string()
}

/// Profile name suggested for an imported file: its stem as a lowercase slug.
pub(crate) fn profile_name_from_path(path: &Path) -> String {
    path.file_stem()
        .map_or_else(String::new, |stem| slug(&stem.to_string_lossy()))
}

/// Lowercase `[a-z0-9-_]` slug; other runs become one `-`.
pub(crate) fn slug(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.trim().chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// File name suggested when exporting `label`'s EQ.
pub(crate) fn autoeq_file_name(label: &str) -> String {
    let base = slug(label);
    if base.is_empty() {
        "autoeq.txt".to_owned()
    } else {
        format!("{base}-autoeq.txt")
    }
}

const fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// `n thing(s)`.
pub(crate) fn count(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", plural(n))
}

/// Human direction label.
pub(crate) const fn direction_label(direction: EasyEffectsDirection) -> &'static str {
    match direction {
        EasyEffectsDirection::Output => "Output",
        EasyEffectsDirection::Input => "Input",
    }
}

/// A list of results; `None` when empty.
fn results(title: &str, items: Vec<String>) -> Option<ReportSection> {
    (!items.is_empty()).then(|| ReportSection {
        title: title.to_owned(),
        caution: false,
        items,
    })
}

/// A list of problems (skipped, warnings); `None` when empty.
fn cautions(title: &str, items: Vec<String>) -> Option<ReportSection> {
    results(title, items).map(|s| ReportSection { caution: true, ..s })
}

fn skipped_items(skipped: &[SkippedEasyEffectsPluginInfo]) -> Vec<String> {
    skipped
        .iter()
        .map(|s| format!("{}: {}", s.plugin_key, s.reason))
        .collect()
}

fn settings_report(r: &SettingsImportResult, mode: SettingsImportMode) -> TransferReport {
    let mut parts = Vec::new();
    if !r.profiles_imported.is_empty() {
        parts.push(count(r.profiles_imported.len(), "profile"));
    }
    if !r.presets_imported.is_empty() {
        parts.push(count(r.presets_imported.len(), "preset"));
    }
    if r.global_updated {
        parts.push("global settings".to_owned());
    }
    if r.midi_updated {
        parts.push("MIDI mappings".to_owned());
    }
    let verb = match mode {
        SettingsImportMode::Merge => "Merged",
        SettingsImportMode::Replace => "Replaced with",
    };
    let summary = if parts.is_empty() {
        "The bundle held nothing to import.".to_owned()
    } else {
        format!("{verb} {}.", join_and(&parts))
    };
    let tone = if r.warnings.is_empty() {
        ReportTone::Success
    } else {
        ReportTone::Warning
    };
    TransferReport {
        title: "Settings imported".to_owned(),
        tone,
        summary,
        sections: [
            results("Profiles", r.profiles_imported.clone()),
            results("Presets", r.presets_imported.clone()),
            cautions("Warnings", r.warnings.clone()),
        ]
        .into_iter()
        .flatten()
        .collect(),
    }
}

fn preset_report(
    label: &str,
    file: &str,
    edit: ChainEdit,
    r: &ImportEasyEffectsPresetResult,
) -> TransferReport {
    let effects = count(r.slots.len(), "effect");
    let summary = if edit.replaces() {
        format!("Replaced {label}'s chain with {effects} from {file}")
    } else {
        format!("Added {effects} from {file} to {label}")
    };
    let tone = if r.skipped_plugins.is_empty() && r.warnings.is_empty() {
        ReportTone::Success
    } else {
        ReportTone::Warning
    };
    TransferReport {
        title: "EasyEffects preset imported".to_owned(),
        tone,
        summary,
        sections: [
            cautions("Skipped plugins", skipped_items(&r.skipped_plugins)),
            results("Saved presets", r.saved_presets.clone()),
            cautions("Notes", r.warnings.clone()),
        ]
        .into_iter()
        .flatten()
        .collect(),
    }
}

fn migrate_report(r: &MigrateEasyEffectsResult) -> TransferReport {
    let mut summary = format!(
        "Converted {} into profile “{}”",
        count(r.migrated_presets.len(), "preset"),
        r.profile_name
    );
    summary.push_str(if r.profile_loaded {
        " and activated it."
    } else if r.profile_saved {
        "."
    } else {
        ", but the profile was not saved."
    });
    let tone = if !r.profile_saved {
        ReportTone::Danger
    } else if r.skipped_plugins.is_empty() && r.warnings.is_empty() {
        ReportTone::Success
    } else {
        ReportTone::Warning
    };
    TransferReport {
        title: "EasyEffects migrated".to_owned(),
        tone,
        summary,
        sections: [
            results("Device effects", r.mapped_devices.clone()),
            results("Presets converted", r.migrated_presets.clone()),
            results("Saved as Klang presets", r.saved_presets.clone()),
            cautions("Skipped plugins", skipped_items(&r.skipped_plugins)),
            cautions("Warnings", r.warnings.clone()),
        ]
        .into_iter()
        .flatten()
        .collect(),
    }
}

fn join_and(parts: &[String]) -> String {
    match parts {
        [] => String::new(),
        [one] => one.clone(),
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use klang_protocol::{Decibels, EqBand, EqFilterKind};

    use super::*;

    #[test]
    fn slugs_file_stems_for_profile_names() {
        assert_eq!(
            profile_name_from_path(Path::new("/tmp/My Studio (v2).toml")),
            "my-studio-v2"
        );
        assert_eq!(slug("  --Game_Night--  "), "game_night");
        assert_eq!(
            autoeq_file_name("Headphones · A1"),
            "headphones-a1-autoeq.txt"
        );
        assert_eq!(autoeq_file_name("···"), "autoeq.txt");
    }

    #[test]
    fn new_profile_names_are_slugged_and_checked_for_duplicates() {
        let profiles = UiState::demo_console().profiles;
        assert_eq!(new_profile_name("  ", &profiles), NewProfileName::Empty);
        assert_eq!(new_profile_name("···", &profiles), NewProfileName::Empty);
        assert_eq!(
            new_profile_name("Late Night", &profiles),
            NewProfileName::Free("late-night".to_owned())
        );
        assert_eq!(
            new_profile_name("Gaming!", &profiles),
            NewProfileName::Taken("gaming".to_owned())
        );
    }

    #[test]
    fn profile_create_tracks_progress_and_toasts() {
        let mut state = UiState::demo_console();
        let params = CreateProfileParams {
            name: "late-night".to_owned(),
            copy_current: false,
            load: true,
        };
        state.start_transfer(TransferCommand::CreateProfile(params.clone()));
        assert!(state.transfer.is_pending(TransferOp::CreateProfile));
        assert_eq!(
            state.pending_commands.last(),
            Some(&crate::state::UiCommand::Transfer(
                TransferCommand::CreateProfile(params)
            ))
        );
        state.apply_transfer(TransferResult::ProfileCreated {
            profile: ProfileSummary {
                name: "late-night".to_owned(),
                active: true,
            },
            loaded: true,
        });
        assert!(!state.transfer.busy());
        assert_eq!(
            state.toast.as_deref(),
            Some("Created and activated profile “late-night”")
        );

        state.apply_transfer(TransferResult::Failed {
            op: TransferOp::CreateProfile,
            error: "profile \"late-night\" already exists".to_owned(),
        });
        let report = state.transfer.report.as_ref().unwrap();
        assert_eq!(report.title, "Could not create profile");
        assert_eq!(report.tone, ReportTone::Danger);
    }

    #[test]
    fn create_dialog_owns_the_keyboard() {
        let mut state = UiState::demo_console();
        assert!(!state.editing_text());
        state.transfer.create_draft = Some(ProfileCreateDraft::default());
        assert!(state.editing_text());
    }

    #[test]
    fn settings_import_reports_counts_and_warnings() {
        let mut state = UiState::demo_console();
        state.start_transfer(TransferCommand::ImportSettings {
            path: PathBuf::from("/tmp/bundle.toml"),
            mode: SettingsImportMode::Merge,
        });
        assert_eq!(state.transfer.pending, Some(TransferOp::ImportSettings));
        state.apply_transfer(TransferResult::SettingsImported(SettingsImportResult {
            global_updated: true,
            midi_updated: false,
            devices_updated: false,
            profiles_imported: vec!["studio".to_owned(), "gaming".to_owned()],
            presets_imported: vec!["parametric_eq/hd650".to_owned()],
            warnings: vec!["unknown key `foo`".to_owned()],
        }));
        assert!(state.transfer.pending.is_none());
        let report = state.transfer.report.as_ref().unwrap();
        assert!(state.transfer.report_unseen);
        assert_eq!(report.tone, ReportTone::Warning);
        assert_eq!(
            report.summary,
            "Merged 2 profiles, 1 preset and global settings."
        );
        assert_eq!(report.sections.len(), 3);
        assert!(report.sections[2].caution);
    }

    #[test]
    fn clean_preset_import_is_a_toast_and_skips_are_a_report() {
        let mut state = UiState::demo_console();
        let clean = ImportEasyEffectsPresetResult {
            direction: EasyEffectsDirection::Output,
            slots: Vec::new(),
            saved_presets: Vec::new(),
            skipped_plugins: Vec::new(),
            warnings: Vec::new(),
        };
        state.apply_transfer(TransferResult::EasyEffectsPresetImported {
            target: "music".to_owned(),
            file: "Bass.json".to_owned(),
            edit: ChainEdit::Append,
            result: clean.clone(),
        });
        assert!(state.transfer.report.is_none());
        assert!(state.toast.as_deref().unwrap().contains("Bass.json"));

        let mut skipped = clean;
        skipped.skipped_plugins.push(SkippedEasyEffectsPluginInfo {
            plugin_key: "convolver#0".to_owned(),
            plugin_type: "convolver".to_owned(),
            reason: "no Klang equivalent".to_owned(),
        });
        state.apply_transfer(TransferResult::EasyEffectsPresetImported {
            target: "music".to_owned(),
            file: "Bass.json".to_owned(),
            edit: ChainEdit::Replace,
            result: skipped,
        });
        let report = state.transfer.report.as_ref().unwrap();
        assert_eq!(report.tone, ReportTone::Warning);
        assert_eq!(
            report.sections[0].items,
            ["convolver#0: no Klang equivalent"]
        );
    }

    #[test]
    fn discovery_failure_lands_in_the_fetch_not_a_dialog() {
        let mut state = UiState::demo_console();
        state.start_transfer(TransferCommand::DiscoverEasyEffects { path: None });
        state.apply_transfer(TransferResult::Failed {
            op: TransferOp::DiscoverEasyEffects,
            error: "permission denied".to_owned(),
        });
        assert_eq!(
            state.transfer.easyeffects,
            Fetch::Failed("permission denied".to_owned())
        );
        assert!(state.transfer.report.is_none());
    }

    #[test]
    fn autoeq_import_toasts_band_count() {
        let mut state = UiState::demo_console();
        let band = EqBand {
            enabled: true,
            kind: EqFilterKind::Peaking,
            freq_hz: 1000.0,
            gain_db: Decibels::new(-2.0).unwrap(),
            q: 1.0,
        };
        state.apply_transfer(TransferResult::AutoEqImported {
            target: "music".to_owned(),
            slot: DspSlot {
                slot_id: "eq".to_owned(),
                bypassed: false,
                effect: DspEffectParams::ParametricEq {
                    preamp_db: Decibels::new(-3.0).unwrap(),
                    bands: vec![band; 3],
                },
            },
        });
        assert!(state.toast.as_deref().unwrap().ends_with("3 bands"));
    }
}
