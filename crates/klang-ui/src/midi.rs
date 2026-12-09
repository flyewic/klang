//! MIDI view: a device panel on the left (ALSA ports, live activity monitor, controller presets,
//! and the idle deadband) and a Voicemeeter-style mappings table on the right, where each row
//! binds one MIDI control to a mixer action and can be re-learned in place.

use cpui::accesskit::Role;
use cpui::{Color, Font, FontWeight, IconName, Rect, Sizing, Theme, Ui};
use klang_protocol::{
    AddMidiBindingParams, MidiAction, MidiBinding, MidiButtonMode, MidiInputSummary, MidiMatcher,
    MidiState, MidiTakeover, MidiTaper,
};

use crate::dsp_drawer::effect_title;
use crate::midi_surface::{render_surface_list, render_surface_tab};
use crate::state::{MidiTab, RenameDraft, SurfaceBuilder, UiCommand, UiState};
use crate::widgets::{caption, fit_text, hline, label_button, vline};

/// Width of the device panel.
const PANEL_W: f32 = 300.0;
/// Mappings table column widths (the name column takes the rest).
const COL_ON: f32 = 40.0;
const COL_TRIGGER: f32 = 168.0;
const COL_DEVICE: f32 = 148.0;
const COL_ACTION: f32 = 118.0;
const COL_TARGET: f32 = 150.0;
const COL_DELETE: f32 = 28.0;
/// Gap between table columns.
const COL_GAP: f32 = 10.0;
/// Horizontal padding inside a mapping row.
const ROW_PX: f32 = 12.0;
/// Narrowest the mappings table gets before it scrolls horizontally.
const TABLE_MIN_W: f32 = 900.0;
/// Gain range bounds `klangd` accepts for MIDI gain bindings (`MidiConfig::validate`).
const GAIN_RANGE_MIN_DB: f32 = -120.0;
const GAIN_RANGE_MAX_DB: f32 = 18.0;
/// Largest idle deadband `klangd` accepts, in 7-bit ticks.
const MAX_DEADBAND: u8 = 16;

/// Deferred MIDI view intent, applied after the frame's widgets have been laid out.
#[derive(Debug)]
pub(crate) enum MidiAct {
    Command(UiCommand),
    BeginRename(String),
    UpdateRename { draft: String, focused: bool },
    CommitRename,
    CancelRename,
    SetTab(MidiTab),
    SelectSurface(String),
    SelectControl(Option<String>),
    SetLayer(u8),
    SetWalking(bool),
    SetCreating(bool),
    UpdateBuilder(SurfaceBuilder),
}

/// The kind of [`MidiAction`] a mapping performs, as offered in the action column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActionKind {
    Gain,
    Pan,
    Mute,
    Solo,
    Mono,
    DspBypass,
    LoadProfile,
    Undo,
    Redo,
}

impl ActionKind {
    pub(crate) const ALL: [Self; 9] = [
        Self::Gain,
        Self::Pan,
        Self::Mute,
        Self::Solo,
        Self::Mono,
        Self::DspBypass,
        Self::LoadProfile,
        Self::Undo,
        Self::Redo,
    ];

    pub(crate) const fn of(action: &MidiAction) -> Self {
        match action {
            MidiAction::Gain { .. } => Self::Gain,
            MidiAction::Pan { .. } => Self::Pan,
            MidiAction::Mute { .. } => Self::Mute,
            MidiAction::Solo { .. } => Self::Solo,
            MidiAction::Mono { .. } => Self::Mono,
            MidiAction::DspBypass { .. } => Self::DspBypass,
            MidiAction::LoadProfile { .. } => Self::LoadProfile,
            MidiAction::Undo => Self::Undo,
            MidiAction::Redo => Self::Redo,
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Gain => "Gain",
            Self::Pan => "Pan",
            Self::Mute => "Mute",
            Self::Solo => "Solo",
            Self::Mono => "Mono",
            Self::DspBypass => "FX bypass",
            Self::LoadProfile => "Load profile",
            Self::Undo => "Undo",
            Self::Redo => "Redo",
        }
    }

    /// Which targets this kind can address.
    pub(crate) const fn targets(self) -> TargetSet {
        match self {
            Self::Gain | Self::Mute | Self::DspBypass => TargetSet::ChannelsAndDevices,
            Self::Pan | Self::Solo | Self::Mono => TargetSet::Channels,
            Self::LoadProfile => TargetSet::Profiles,
            Self::Undo | Self::Redo => TargetSet::None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TargetSet {
    Channels,
    ChannelsAndDevices,
    Profiles,
    None,
}

/// The target (virtual ID, device `node.name`, or profile name) an action addresses, if any.
pub(crate) fn action_target(action: &MidiAction) -> Option<&str> {
    match action {
        MidiAction::Gain { target, .. }
        | MidiAction::Pan { target, .. }
        | MidiAction::Mute { target, .. }
        | MidiAction::Solo { target, .. }
        | MidiAction::Mono { target, .. }
        | MidiAction::DspBypass { target, .. } => Some(target),
        MidiAction::LoadProfile { name } => Some(name),
        MidiAction::Undo | MidiAction::Redo => None,
    }
}

pub(crate) fn set_action_target(action: &mut MidiAction, value: String) {
    match action {
        MidiAction::Gain { target, .. }
        | MidiAction::Pan { target, .. }
        | MidiAction::Mute { target, .. }
        | MidiAction::Solo { target, .. }
        | MidiAction::Mono { target, .. }
        | MidiAction::DspBypass { target, .. } => *target = value,
        MidiAction::LoadProfile { name } => *name = value,
        MidiAction::Undo | MidiAction::Redo => {}
    }
}

/// Button behaviour of a discrete action, if it has one.
const fn action_mode(action: &MidiAction) -> Option<MidiButtonMode> {
    match action {
        MidiAction::Mute { mode, .. }
        | MidiAction::Solo { mode, .. }
        | MidiAction::Mono { mode, .. }
        | MidiAction::DspBypass { mode, .. } => Some(*mode),
        MidiAction::Gain { .. }
        | MidiAction::Pan { .. }
        | MidiAction::LoadProfile { .. }
        | MidiAction::Undo
        | MidiAction::Redo => None,
    }
}

/// Selectable targets for `set` as `(id, label)` pairs.
pub(crate) fn target_options(state: &UiState, set: TargetSet) -> Vec<(String, String)> {
    let channels = state
        .virtual_nodes
        .iter()
        .map(|v| (v.id.clone(), v.label.clone()));
    match set {
        TargetSet::Channels => channels.collect(),
        TargetSet::ChannelsAndDevices => channels
            .chain(
                state
                    .hardware_outputs()
                    .into_iter()
                    .chain(state.hardware_inputs())
                    .map(|d| {
                        (
                            d.node.name.clone(),
                            format!("{} · {}", d.short, d.node.label),
                        )
                    }),
            )
            .collect(),
        TargetSet::Profiles => state
            .profiles
            .iter()
            .map(|p| (p.name.clone(), p.name.clone()))
            .collect(),
        TargetSet::None => Vec::new(),
    }
}

/// Display name of a target ID, falling back to the raw ID when it no longer exists.
pub(crate) fn target_label(state: &UiState, target: &str) -> String {
    if let Some(v) = state.virtual_nodes.iter().find(|v| v.id == target) {
        return v.label.clone();
    }
    if let Some(n) = state.nodes.iter().find(|n| n.name == target) {
        return n.label.clone();
    }
    target.to_owned()
}

/// Human description of what a mapping does (`"Mic · Gain"`), used for unnamed rows.
pub(crate) fn describe_action(state: &UiState, action: &MidiAction) -> String {
    let kind = ActionKind::of(action).label();
    match action {
        MidiAction::LoadProfile { name } => format!("Load “{name}”"),
        MidiAction::Undo | MidiAction::Redo => kind.to_owned(),
        MidiAction::Gain { target, .. }
        | MidiAction::Pan { target, .. }
        | MidiAction::Mute { target, .. }
        | MidiAction::Solo { target, .. }
        | MidiAction::Mono { target, .. }
        | MidiAction::DspBypass { target, .. } => {
            format!("{} · {kind}", target_label(state, target))
        }
    }
}

/// `action` converted to `kind`, keeping the target and button mode where they still apply.
/// `None` when `kind` needs a target and nothing exists to point it at (no channels, or no
/// saved profiles), since `klangd` rejects an empty target.
pub(crate) fn convert_action(
    state: &UiState,
    action: &MidiAction,
    kind: ActionKind,
) -> Option<MidiAction> {
    let options = target_options(state, kind.targets());
    let current = action_target(action).map(str::to_owned);
    let target = current
        .filter(|t| options.iter().any(|(id, _)| id == t))
        .or_else(|| options.first().map(|(id, _)| id.clone()));
    let target = match (kind.targets(), target) {
        (TargetSet::None, _) => String::new(),
        (_, Some(target)) => target,
        (_, None) => return None,
    };
    let mode = action_mode(action).unwrap_or_default();
    let takeover = match action {
        MidiAction::Gain { takeover, .. } | MidiAction::Pan { takeover, .. } => *takeover,
        MidiAction::Mute { .. }
        | MidiAction::Solo { .. }
        | MidiAction::Mono { .. }
        | MidiAction::DspBypass { .. }
        | MidiAction::LoadProfile { .. }
        | MidiAction::Undo
        | MidiAction::Redo => MidiTakeover::default(),
    };
    Some(match kind {
        ActionKind::Gain => MidiAction::Gain {
            target,
            min_db: -60.0,
            max_db: 6.0,
            taper: MidiTaper::default(),
            takeover,
        },
        ActionKind::Pan => MidiAction::Pan { target, takeover },
        ActionKind::Mute => MidiAction::Mute { target, mode },
        ActionKind::Solo => MidiAction::Solo { target, mode },
        ActionKind::Mono => MidiAction::Mono { target, mode },
        ActionKind::DspBypass => MidiAction::DspBypass {
            target,
            slot_id: None,
            mode,
        },
        ActionKind::LoadProfile => MidiAction::LoadProfile { name: target },
        ActionKind::Undo => MidiAction::Undo,
        ActionKind::Redo => MidiAction::Redo,
    })
}

/// Default action for a freshly added mapping: the first channel's fader.
fn default_action(state: &UiState) -> MidiAction {
    state
        .virtual_nodes
        .first()
        .map_or(MidiAction::Undo, |v| MidiAction::Gain {
            target: v.id.clone(),
            min_db: -60.0,
            max_db: 6.0,
            taper: MidiTaper::default(),
            takeover: MidiTakeover::default(),
        })
}

/// The lowest Control Change on channel 1 that no mapping uses yet.
fn next_free_cc(midi: &MidiState) -> MidiMatcher {
    let controller = (0..=127_u8)
        .find(|&c| {
            !midi.bindings.iter().any(|b| {
                b.matcher
                    == MidiMatcher::Cc {
                        channel: 0,
                        controller: c,
                    }
            })
        })
        .unwrap_or(0);
    MidiMatcher::Cc {
        channel: 0,
        controller,
    }
}

/// What the active learn session is binding, for the banner.
fn learn_subject(state: &UiState) -> Option<String> {
    let learning = state.midi.learning.as_ref()?;
    if let Some(id) = &learning.binding_id {
        let b = state.midi.bindings.iter().find(|b| b.id == *id);
        return Some(b.map_or_else(
            || id.clone(),
            |b| {
                b.label
                    .clone()
                    .unwrap_or_else(|| describe_action(state, &b.action))
            },
        ));
    }
    Some(
        learning
            .action
            .as_ref()
            .map_or_else(|| "a new mapping".to_owned(), |a| describe_action(state, a)),
    )
}

/// Renders the MIDI view.
pub(crate) fn view_midi(state: &mut UiState, ui: &mut Ui<'_>) {
    let theme = ui.theme();
    let mut acts = Vec::new();

    if !state.editing_text() && ui.key_pressed(cpui::Key::Escape) {
        if state.midi.learning.is_some() {
            acts.push(MidiAct::Command(UiCommand::CancelMidiLearn));
        }
        if state.midi.capture.is_some() {
            acts.push(MidiAct::Command(UiCommand::CancelMidiCapture));
        }
    }

    ui.row().fill().bg(theme.background).children(|ui| {
        if !state.connected || !state.midi.available {
            render_unavailable(state, ui);
            return;
        }
        render_device_panel(state, &theme, &mut acts, ui);
        vline(&theme, ui);
        ui.column().fill().min_w(0).children(|ui| {
            render_tab_bar(state, &theme, &mut acts, ui);
            hline(&theme, ui);
            match state.midi_ui.tab {
                MidiTab::Surface => render_surface_tab(state, &theme, &mut acts, ui),
                MidiTab::Mappings => render_mappings(state, &theme, &mut acts, ui),
            }
        });
    });

    for act in acts {
        match act {
            MidiAct::Command(cmd) => state.push_command(cmd),
            MidiAct::BeginRename(id) => state.begin_midi_rename(&id),
            MidiAct::UpdateRename { draft, focused } => {
                if let Some(r) = &mut state.midi_renaming {
                    r.draft = draft;
                    r.had_focus |= focused;
                }
            }
            MidiAct::CommitRename => state.commit_midi_rename(),
            MidiAct::CancelRename => state.midi_renaming = None,
            MidiAct::SetTab(tab) => state.midi_ui.tab = tab,
            MidiAct::SelectSurface(id) => {
                if state.midi_ui.surface.as_deref() != Some(id.as_str()) {
                    state.midi_ui.control = None;
                }
                state.midi_ui.surface = Some(id);
                state.midi_ui.tab = MidiTab::Surface;
                state.midi_ui.creating = false;
            }
            MidiAct::SelectControl(id) => state.midi_ui.control = id,
            MidiAct::SetLayer(layer) => state.midi_ui.layer = layer,
            MidiAct::SetWalking(on) => state.midi_ui.walking = on,
            MidiAct::SetCreating(on) => {
                state.midi_ui.creating = on;
                if on {
                    state.midi_ui.tab = MidiTab::Surface;
                }
            }
            MidiAct::UpdateBuilder(b) => state.midi_ui.builder = b,
        }
    }
}

fn render_tab_bar(state: &UiState, theme: &Theme, acts: &mut Vec<MidiAct>, ui: &mut Ui<'_>) {
    ui.row()
        .w_fill()
        .h(44)
        .px(16)
        .items_center()
        .gap(10)
        .children(|ui| {
            let mut tab = state.midi_ui.tab;
            if ui
                .segmented(&mut tab)
                .aria_label("MIDI view")
                .small()
                .children(|g| {
                    g.item(MidiTab::Surface, "Controller")
                        .tooltip("Your controller as a drawing: learn and assign by clicking");
                    g.item(MidiTab::Mappings, "All mappings")
                        .tooltip("Every binding in one table");
                })
            {
                acts.push(MidiAct::SetTab(tab));
            }
            ui.spacer();
            if state.midi.layer > 0 {
                ui.text("SHIFT HELD")
                    .mono()
                    .text_size(10)
                    .font_semibold()
                    .text_color(theme.warning);
            }
        });
}

fn render_unavailable(state: &UiState, ui: &mut Ui<'_>) {
    let (title, desc) = if state.connected {
        (
            "MIDI unavailable",
            "Start klang-control to enable ALSA MIDI devices and mappings. If klang-control is \
             already running, check that the snd-seq kernel module is loaded.",
        )
    } else {
        (
            "Not connected",
            "MIDI devices and mappings appear here once klang-gui reaches klangd.",
        )
    };
    ui.column().fill().center().children(|ui| {
        ui.empty(title).icon(IconName::Music).description(desc);
    });
}

// Device panel ---------------------------------------------------------------------------------

pub(crate) fn section_header(
    theme: &Theme,
    ui: &mut Ui<'_>,
    title: &str,
    extra: impl FnOnce(&mut Ui<'_>),
) {
    ui.row()
        .w_fill()
        .h(28)
        .items_center()
        .gap(8)
        .children(|ui| {
            caption(theme, ui, title);
            ui.spacer();
            extra(ui);
        });
}

fn render_device_panel(state: &UiState, theme: &Theme, acts: &mut Vec<MidiAct>, ui: &mut Ui<'_>) {
    ui.column()
        .w(PANEL_W)
        .h_fill()
        .bg(theme.surface)
        .children(|ui| {
            ui.row()
                .w_fill()
                .h(40)
                .px(14)
                .items_center()
                .gap(8)
                .children(|ui| {
                    ui.icon(IconName::Music)
                        .size(14)
                        .text_color(theme.muted_foreground);
                    ui.text("MIDI controllers")
                        .text_size(13)
                        .font_semibold()
                        .text_color(theme.foreground);
                    ui.spacer();
                    let enabled = state.midi.ports.iter().filter(|p| p.enabled).count();
                    ui.text(format!("{enabled}/{} on", state.midi.ports.len()))
                        .mono()
                        .text_size(11)
                        .text_color(theme.muted_foreground);
                });
            hline(theme, ui);
            ui.scroll().w_fill().h_fill().children(|ui| {
                ui.column().w_fill().px(14).py(10).gap(14).children(|ui| {
                    render_ports(state, theme, acts, ui);
                    render_activity(state, theme, acts, ui);
                    render_surface_list(state, theme, acts, ui);
                    render_deadband(state, theme, acts, ui);
                });
            });
        });
}

/// Subtle rounded panel used for every device-panel group.
pub(crate) fn well(theme: &Theme, ui: &mut Ui<'_>, body: impl FnOnce(&mut Ui<'_>)) {
    ui.column()
        .w_fill()
        .bg(theme.background.mix(theme.foreground, 0.03))
        .border(1, theme.border)
        .rounded(8)
        .children(body);
}

fn render_ports(state: &UiState, theme: &Theme, acts: &mut Vec<MidiAct>, ui: &mut Ui<'_>) {
    ui.column().w_fill().children(|ui| {
        section_header(theme, ui, "DEVICES", |_| {});
        well(theme, ui, |ui| {
            if state.midi.ports.is_empty() {
                ui.column()
                    .w_fill()
                    .px(14)
                    .py(16)
                    .gap(6)
                    .items_center()
                    .children(|ui| {
                        ui.icon(IconName::Usb)
                            .size(18)
                            .text_color(theme.muted_foreground);
                        ui.text("No MIDI devices found")
                            .text_size(12)
                            .text_color(theme.foreground);
                        ui.text("Plug one in and it appears here.")
                            .text_size(11)
                            .text_color(theme.muted_foreground);
                    });
                return;
            }
            let live_port = state.midi.last_input.as_ref().map(|i| i.port_id.as_str());
            for (idx, port) in state.midi.ports.iter().enumerate() {
                if idx > 0 {
                    hline(theme, ui);
                }
                ui.key(("midi-port", &port.id), |ui| {
                    ui.row()
                        .w_fill()
                        .px(12)
                        .py(8)
                        .items_center()
                        .gap(10)
                        .children(|ui| {
                            let dot = if !port.enabled {
                                theme.muted_foreground.alpha(0.4)
                            } else if live_port == Some(port.id.as_str()) {
                                theme.success
                            } else {
                                theme.success.alpha(0.55)
                            };
                            ui.text("●").text_size(9).text_color(dot);
                            ui.column().w_fill().min_w(0).gap(1).children(|ui| {
                                let fg = if port.enabled {
                                    theme.foreground
                                } else {
                                    theme.muted_foreground
                                };
                                ui.text(&port.name).text_size(12).truncate().text_color(fg);
                                ui.text(format!("ALSA {}", port.id))
                                    .mono()
                                    .text_size(10)
                                    .text_color(theme.muted_foreground);
                            });
                            let mut on = port.enabled;
                            if ui
                                .switch(&mut on, "")
                                .aria_label(format!("Listen to {}", port.name))
                                .tooltip(if port.enabled {
                                    "Stop listening"
                                } else {
                                    "Listen to this device"
                                })
                                .changed()
                            {
                                acts.push(MidiAct::Command(UiCommand::SetMidiPortEnabled {
                                    port_id: port.id.clone(),
                                    enabled: on,
                                }));
                            }
                        });
                });
            }
        });
    });
}

/// Normalised `0..=1` position of a raw MIDI value for the activity meter.
fn activity_level(input: &MidiInputSummary) -> f32 {
    let v = f32::from(input.value);
    match input.matcher {
        MidiMatcher::PitchBend { .. } => ((v + 8192.0) / 16383.0).clamp(0.0, 1.0),
        MidiMatcher::Cc { .. } | MidiMatcher::Note { .. } | MidiMatcher::ProgramChange { .. } => {
            (v / 127.0).clamp(0.0, 1.0)
        }
    }
}

fn render_activity(state: &UiState, theme: &Theme, acts: &mut Vec<MidiAct>, ui: &mut Ui<'_>) {
    ui.column().w_fill().children(|ui| {
        section_header(theme, ui, "LIVE INPUT", |_| {});
        well(theme, ui, |ui| {
            let Some(input) = &state.midi.last_input else {
                ui.row()
                    .w_fill()
                    .px(12)
                    .py(12)
                    .items_center()
                    .gap(8)
                    .children(|ui| {
                        ui.icon(IconName::Zap)
                            .size(13)
                            .text_color(theme.muted_foreground);
                        ui.text("Move a control on an enabled device")
                            .text_size(11)
                            .text_color(theme.muted_foreground);
                    });
                return;
            };
            ui.column().w_fill().px(12).py(10).gap(8).children(|ui| {
                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    ui.text(input.matcher.display_label())
                        .mono()
                        .text_size(13)
                        .font_semibold()
                        .text_color(theme.foreground);
                    ui.spacer();
                    ui.text(input.value.to_string())
                        .mono()
                        .text_size(13)
                        .font_semibold()
                        .text_color(theme.accent)
                        .tooltip(&input.summary);
                });
                activity_meter(ui, activity_level(input));
                ui.text(&input.port_name)
                    .text_size(10)
                    .truncate()
                    .text_color(theme.muted_foreground);
                let matched = input
                    .matched_binding_id
                    .as_deref()
                    .and_then(|id| state.midi.bindings.iter().find(|b| b.id == id));
                ui.row().w_fill().items_center().gap(6).children(|ui| {
                    if let Some(b) = matched {
                        ui.icon(IconName::ArrowRight)
                            .size(12)
                            .text_color(theme.accent);
                        let name = b
                            .label
                            .clone()
                            .unwrap_or_else(|| describe_action(state, &b.action));
                        ui.text(&name)
                            .text_size(11)
                            .truncate()
                            .text_color(theme.accent);
                    } else {
                        ui.text("Not mapped")
                            .text_size(11)
                            .text_color(theme.muted_foreground);
                        ui.spacer();
                        if ui
                            .button("Map this control")
                            .icon(IconName::Plus)
                            .small()
                            .outline()
                            .clicked()
                        {
                            acts.push(MidiAct::Command(UiCommand::AddMidiBinding(
                                AddMidiBindingParams {
                                    label: None,
                                    enabled: true,
                                    device: Some(input.port_name.clone()),
                                    matcher: input.matcher,
                                    action: default_action(state),
                                },
                            )));
                        }
                    }
                });
            });
        });
    });
}

/// A thin horizontal bar showing the last value received.
fn activity_meter(ui: &mut Ui<'_>, level: f32) {
    let theme = ui.theme();
    ui.canvas(Sizing::FILL, 6)
        .aria_role(Role::Meter)
        .aria_label("Last MIDI value")
        .aria_value(format!("{:.0} %", level * 100.0))
        .paint(|p| {
            let (w, h) = p.size();
            p.rounded(Rect::new(0.0, 0.0, w, h), h / 2.0, theme.muted);
            if level > 0.0 {
                p.rounded(
                    Rect::new(0.0, 0.0, (w * level).max(h), h),
                    h / 2.0,
                    theme.accent,
                );
            }
        });
}

fn render_deadband(state: &UiState, theme: &Theme, acts: &mut Vec<MidiAct>, ui: &mut Ui<'_>) {
    ui.column().w_fill().children(|ui| {
        section_header(theme, ui, "INPUT FILTER", |_| {});
        well(theme, ui, |ui| {
            ui.row()
                .w_fill()
                .px(12)
                .py(10)
                .items_center()
                .gap(10)
                .children(|ui| {
                    ui.column().w_fill().min_w(0).gap(1).children(|ui| {
                        ui.text("Idle deadband")
                            .text_size(12)
                            .text_color(theme.foreground);
                        ui.text("Ignores idle jitter")
                            .text_size(10)
                            .text_color(theme.muted_foreground);
                    });
                    let mut ticks = state.midi.idle_deadband;
                    if ui
                        .number_input(&mut ticks, 0..=MAX_DEADBAND)
                        .small()
                        .w(92)
                        .aria_label("Idle deadband in ticks")
                        .changed()
                    {
                        acts.push(MidiAct::Command(UiCommand::SetMidiDeadband(ticks)));
                    }
                });
        });
    });
}

// Mappings table -------------------------------------------------------------------------------

fn render_mappings(state: &UiState, theme: &Theme, acts: &mut Vec<MidiAct>, ui: &mut Ui<'_>) {
    ui.column().fill().min_w(0).children(|ui| {
        render_mappings_toolbar(state, theme, acts, ui);
        hline(theme, ui);
        if let Some(subject) = learn_subject(state) {
            render_learn_banner(theme, &subject, acts, ui);
        }
        if state.midi.bindings.is_empty() {
            render_no_mappings(state, acts, ui);
            return;
        }
        // Narrow windows scroll the table sideways instead of squeezing its columns.
        ui.scroll().both_axes().w_fill().h_fill().children(|ui| {
            ui.column().w_fill().min_w(TABLE_MIN_W).children(|ui| {
                render_column_headers(theme, ui);
                ui.column().w_fill().px(10).pb(10).gap(4).children(|ui| {
                    for binding in &state.midi.bindings {
                        ui.key(("midi-binding", &binding.id), |ui| {
                            render_binding_row(state, theme, binding, acts, ui);
                        });
                    }
                });
            });
        });
    });
}

fn render_mappings_toolbar(
    state: &UiState,
    theme: &Theme,
    acts: &mut Vec<MidiAct>,
    ui: &mut Ui<'_>,
) {
    ui.row()
        .w_fill()
        .h(40)
        .px(16)
        .items_center()
        .gap(8)
        .children(|ui| {
            ui.text("Mappings")
                .text_size(13)
                .font_semibold()
                .text_color(theme.foreground);
            let total = state.midi.bindings.len();
            if total > 0 {
                let active = state.midi.bindings.iter().filter(|b| b.enabled).count();
                ui.text(format!("{active} of {total} active"))
                    .text_size(11)
                    .text_color(theme.muted_foreground);
            }
            ui.spacer();
            add_mapping_button(state, acts, ui);
            learn_new_button(state, acts, ui);
        });
}

fn add_mapping_button(state: &UiState, acts: &mut Vec<MidiAct>, ui: &mut Ui<'_>) {
    if ui
        .button("Add mapping")
        .icon(IconName::Plus)
        .small()
        .outline()
        .tooltip("Add a row, then pick its trigger with Learn")
        .clicked()
    {
        acts.push(MidiAct::Command(UiCommand::AddMidiBinding(
            AddMidiBindingParams {
                label: None,
                enabled: true,
                device: None,
                matcher: next_free_cc(&state.midi),
                action: default_action(state),
            },
        )));
    }
}

/// "Learn new" split into a menu of everything a control can drive: pick one, then move a
/// fader, knob, or button to create the mapping.
fn learn_new_button(state: &UiState, acts: &mut Vec<MidiAct>, ui: &mut Ui<'_>) {
    let learning = state.midi.learning.is_some();
    let trigger = ui
        .button("Learn new")
        .icon(IconName::Locate)
        .icon_end(IconName::ChevronDown)
        .small()
        .primary()
        .disabled(learning)
        .tooltip("Pick what to control, then move a control on your device")
        .response();
    let mut chosen: Option<MidiAction> = None;
    ui.dropdown_menu(&trigger).children(|ui| {
        ui.menu_label("Channels");
        for v in &state.virtual_nodes {
            ui.submenu(&v.label).children(|ui| {
                for kind in [
                    ActionKind::Gain,
                    ActionKind::Pan,
                    ActionKind::Mute,
                    ActionKind::Solo,
                    ActionKind::Mono,
                    ActionKind::DspBypass,
                ] {
                    if ui.menu_item(kind.label()).clicked()
                        && let Some(mut a) = convert_action(state, &MidiAction::Undo, kind)
                    {
                        set_action_target(&mut a, v.id.clone());
                        chosen = Some(a);
                    }
                }
            });
        }
        let devices: Vec<_> = state
            .hardware_outputs()
            .into_iter()
            .chain(state.hardware_inputs())
            .collect();
        if !devices.is_empty() {
            ui.menu_label("Devices");
            for d in devices {
                ui.submenu(format!("{} · {}", d.short, d.node.label))
                    .children(|ui| {
                        for kind in [ActionKind::Gain, ActionKind::Mute, ActionKind::DspBypass] {
                            if ui.menu_item(kind.label()).clicked()
                                && let Some(mut a) = convert_action(state, &MidiAction::Undo, kind)
                            {
                                set_action_target(&mut a, d.node.name.clone());
                                chosen = Some(a);
                            }
                        }
                    });
            }
        }
        ui.menu_separator();
        if !state.profiles.is_empty() {
            ui.submenu("Load profile").children(|ui| {
                for p in &state.profiles {
                    if ui.menu_item(&p.name).clicked() {
                        chosen = Some(MidiAction::LoadProfile {
                            name: p.name.clone(),
                        });
                    }
                }
            });
        }
        if ui.menu_item("Undo").icon(IconName::Undo).clicked() {
            chosen = Some(MidiAction::Undo);
        }
        if ui.menu_item("Redo").icon(IconName::Redo).clicked() {
            chosen = Some(MidiAction::Redo);
        }
    });
    if let Some(action) = chosen {
        acts.push(MidiAct::Command(UiCommand::StartMidiLearn {
            binding_id: None,
            action: Some(action),
        }));
    }
}

fn render_learn_banner(theme: &Theme, subject: &str, acts: &mut Vec<MidiAct>, ui: &mut Ui<'_>) {
    ui.row()
        .w_fill()
        .px(16)
        .py(8)
        .bg(theme.accent.alpha(0.12))
        .items_center()
        .gap(10)
        .children(|ui| {
            ui.spinner().size(14);
            ui.text("MIDI Learn")
                .text_size(12)
                .font_semibold()
                .text_color(theme.accent);
            ui.text(format!("Move a fader, knob, or button to bind {subject}."))
                .text_size(12)
                .truncate()
                .text_color(theme.foreground);
            ui.spacer();
            ui.text("Esc")
                .mono()
                .text_size(10)
                .text_color(theme.muted_foreground);
            if ui
                .button("Cancel")
                .icon(IconName::Close)
                .small()
                .outline()
                .clicked()
            {
                acts.push(MidiAct::Command(UiCommand::CancelMidiLearn));
            }
        });
    hline(theme, ui);
}

fn render_no_mappings(state: &UiState, acts: &mut Vec<MidiAct>, ui: &mut Ui<'_>) {
    ui.column().fill().center().children(|ui| {
        ui.empty("No mappings yet")
            .icon(IconName::Music)
            .description(
                "Choose Learn new, pick what to control, then move a fader, knob, or button. \
                 Or start from a controller preset.",
            )
            .children(|ui| {
                ui.row().gap(8).items_center().children(|ui| {
                    learn_new_button(state, acts, ui);
                    add_mapping_button(state, acts, ui);
                    if let Some(preset) = state.midi.presets.first()
                        && ui
                            .button(format!("Load {}", preset.name))
                            .small()
                            .ghost()
                            .clicked()
                    {
                        acts.push(MidiAct::Command(UiCommand::LoadMidiPreset {
                            preset: preset.id.clone(),
                        }));
                    }
                });
            });
    });
}

fn render_column_headers(theme: &Theme, ui: &mut Ui<'_>) {
    ui.row()
        .w_fill()
        .h(30)
        .px(10.0 + ROW_PX)
        .items_center()
        .gap(COL_GAP)
        .children(|ui| {
            let head = |row: &mut Ui<'_>, w: Sizing, text: &str| {
                row.row()
                    .w(w)
                    .min_w(0)
                    .children(|cell| caption(theme, cell, text));
            };
            head(ui, COL_ON.into(), "ON");
            head(ui, Sizing::FILL, "NAME");
            head(ui, COL_TRIGGER.into(), "MIDI TRIGGER");
            head(ui, COL_DEVICE.into(), "DEVICE");
            head(ui, COL_ACTION.into(), "ACTION");
            head(ui, COL_TARGET.into(), "TARGET");
            ui.row().w(COL_DELETE).children(|_| {});
        });
}

/// How a mapping's trigger chip is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChipTone {
    Idle,
    Disabled,
    /// The last MIDI input fired this mapping.
    Active,
    /// MIDI Learn is listening for this mapping's new trigger.
    Listening,
}

pub(crate) fn trigger_chip(ui: &mut Ui<'_>, text: &str, tone: ChipTone) {
    let theme = ui.theme();
    let (bg, border, fg) = match tone {
        ChipTone::Idle => (theme.muted, theme.border_strong, theme.foreground),
        ChipTone::Disabled => (theme.muted.alpha(0.5), theme.border, theme.muted_foreground),
        ChipTone::Active => (theme.accent.alpha(0.18), theme.accent, theme.accent),
        ChipTone::Listening => (theme.warning.alpha(0.14), theme.warning, theme.warning),
    };
    ui.canvas(Sizing::FILL, 24)
        .aria_role(Role::Label)
        .aria_label("MIDI trigger")
        .aria_value(text)
        .paint(|p| {
            let (w, h) = p.size();
            p.rounded(Rect::new(0.0, 0.0, w, h), 5.0, border);
            p.rounded(
                Rect::new(1.0, 1.0, w - 2.0, h - 2.0),
                4.0,
                blend(theme.background, bg),
            );
            let font = Font::mono(11.0).weight(FontWeight::MEDIUM);
            let shown = fit_text(text, w - 12.0, |t| p.measure(font, t));
            p.text(font, (7.0, (h - 14.0) / 2.0), shown, fg);
        });
}

/// `over` composited onto an opaque `base` (keeps chip borders crisp on translucent fills).
fn blend(base: Color, over: Color) -> Color {
    base.mix(over.alpha(1.0), over.a)
}

#[expect(clippy::too_many_lines, reason = "one table row of related cells")]
fn render_binding_row(
    state: &UiState,
    theme: &Theme,
    binding: &MidiBinding,
    acts: &mut Vec<MidiAct>,
    ui: &mut Ui<'_>,
) {
    let matched = state
        .midi
        .last_input
        .as_ref()
        .and_then(|i| i.matched_binding_id.as_deref())
        == Some(binding.id.as_str());
    let listening = state
        .midi
        .learning
        .as_ref()
        .and_then(|l| l.binding_id.as_deref())
        == Some(binding.id.as_str());
    let kind = ActionKind::of(&binding.action);
    let update = |out: &mut Vec<MidiAct>, next: MidiBinding| {
        out.push(MidiAct::Command(UiCommand::UpdateMidiBinding(next)));
    };

    let bg = if listening {
        theme.warning.alpha(0.07)
    } else if matched {
        theme.accent.alpha(0.09)
    } else {
        theme.background.mix(theme.foreground, 0.03)
    };
    let edge = if listening {
        theme.warning.alpha(0.6)
    } else if matched {
        theme.accent.alpha(0.6)
    } else {
        theme.border
    };

    ui.column()
        .w_fill()
        .px(ROW_PX)
        .py(7)
        .gap(6)
        .bg(bg)
        .border(1, edge)
        .rounded(7)
        .children(|ui| {
            ui.row()
                .w_fill()
                .items_center()
                .gap(COL_GAP)
                .children(|ui| {
                    ui.row().w(COL_ON).items_center().children(|ui| {
                        let mut on = binding.enabled;
                        if ui
                            .switch(&mut on, "")
                            .aria_label("Mapping enabled")
                            .changed()
                        {
                            let mut next = binding.clone();
                            next.enabled = on;
                            update(acts, next);
                        }
                    });

                    ui.row().w_fill().min_w(80).items_center().children(|ui| {
                        render_name_cell(state, theme, binding, acts, ui);
                    });

                    ui.row()
                        .w(COL_TRIGGER)
                        .items_center()
                        .gap(4)
                        .children(|ui| {
                            let tone = if listening {
                                ChipTone::Listening
                            } else if !binding.enabled {
                                ChipTone::Disabled
                            } else if matched {
                                ChipTone::Active
                            } else {
                                ChipTone::Idle
                            };
                            let text = if listening {
                                "Listening…".to_owned()
                            } else {
                                binding.matcher.display_label()
                            };
                            trigger_chip(ui, &text, tone);
                            if listening {
                                if ui
                                    .button("Cancel learn")
                                    .icon(IconName::Close)
                                    .ghost()
                                    .small()
                                    .icon_only()
                                    .tooltip("Cancel MIDI Learn (Esc)")
                                    .clicked()
                                {
                                    acts.push(MidiAct::Command(UiCommand::CancelMidiLearn));
                                }
                            } else if ui
                                .button("Learn trigger")
                                .icon(IconName::Locate)
                                .ghost()
                                .small()
                                .icon_only()
                                .tooltip("Learn: move a control to re-bind")
                                .clicked()
                            {
                                acts.push(MidiAct::Command(UiCommand::StartMidiLearn {
                                    binding_id: Some(binding.id.clone()),
                                    action: None,
                                }));
                            }
                        });

                    ui.row().w(COL_DEVICE).children(|ui| {
                        let mut options: Vec<(Option<String>, String)> =
                            vec![(None, "Any device".to_owned())];
                        options.extend(
                            state
                                .midi
                                .ports
                                .iter()
                                .map(|p| (Some(p.name.clone()), p.name.clone())),
                        );
                        if let Some(dev) = &binding.device
                            && !options.iter().any(|(v, _)| v.as_ref() == Some(dev))
                        {
                            options.push((Some(dev.clone()), format!("{dev} (offline)")));
                        }
                        let mut device = binding.device.clone();
                        if ui
                            .select(&mut device, &options)
                            .small()
                            .w(COL_DEVICE)
                            .aria_label("Device filter")
                            .changed()
                        {
                            let mut next = binding.clone();
                            next.device = device;
                            update(acts, next);
                        }
                    });

                    ui.row().w(COL_ACTION).children(|ui| {
                        // Only kinds that have something to target (plus the current one).
                        let options: Vec<(ActionKind, &str)> = ActionKind::ALL
                            .iter()
                            .filter(|k| {
                                **k == kind
                                    || k.targets() == TargetSet::None
                                    || !target_options(state, k.targets()).is_empty()
                            })
                            .map(|k| (*k, k.label()))
                            .collect();
                        let mut next_kind = kind;
                        if ui
                            .select(&mut next_kind, &options)
                            .small()
                            .w(COL_ACTION)
                            .aria_label("Action")
                            .changed()
                            && next_kind != kind
                            && let Some(action) = convert_action(state, &binding.action, next_kind)
                        {
                            let mut next = binding.clone();
                            next.action = action;
                            update(acts, next);
                        }
                    });

                    ui.row().w(COL_TARGET).items_center().children(|ui| {
                        match action_target(&binding.action) {
                            Some(current) => {
                                let mut options = target_options(state, kind.targets());
                                if !options.iter().any(|(id, _)| id == current) {
                                    options
                                        .push((current.to_owned(), format!("{current} (missing)")));
                                }
                                let mut target = current.to_owned();
                                if ui
                                    .select(&mut target, &options)
                                    .small()
                                    .w(COL_TARGET)
                                    .aria_label("Target")
                                    .changed()
                                {
                                    let mut next = binding.clone();
                                    set_action_target(&mut next.action, target);
                                    if let MidiAction::DspBypass { slot_id, .. } = &mut next.action
                                    {
                                        *slot_id = None;
                                    }
                                    update(acts, next);
                                }
                            }
                            None => {
                                ui.text("Global")
                                    .text_size(11)
                                    .text_color(theme.muted_foreground)
                                    .tooltip("Applies to the whole session");
                            }
                        }
                    });

                    ui.row().w(COL_DELETE).children(|ui| {
                        if ui
                            .button("Delete mapping")
                            .icon(IconName::Trash)
                            .ghost()
                            .small()
                            .icon_only()
                            .tooltip("Delete mapping")
                            .clicked()
                        {
                            acts.push(MidiAct::Command(UiCommand::RemoveMidiBinding {
                                id: binding.id.clone(),
                            }));
                        }
                    });
                });

            render_params(state, theme, binding, ParamsLayout::Table, acts, ui);
        });
}

fn render_name_cell(
    state: &UiState,
    theme: &Theme,
    binding: &MidiBinding,
    acts: &mut Vec<MidiAct>,
    ui: &mut Ui<'_>,
) {
    if let Some(r) = state.midi_renaming.as_ref().filter(|r| r.id == binding.id) {
        name_editor(r, acts, ui);
        return;
    }
    let (text, color) = match &binding.label {
        Some(label) if binding.enabled => (label.clone(), theme.foreground),
        Some(label) => (label.clone(), theme.muted_foreground),
        None => (
            describe_action(state, &binding.action),
            theme.muted_foreground,
        ),
    };
    let click = label_button(ui, &text, color);
    if click.double_clicked {
        acts.push(MidiAct::BeginRename(binding.id.clone()));
    }
}

/// Inline label field: Enter or clicking away saves, Esc cancels.
fn name_editor(r: &RenameDraft, acts: &mut Vec<MidiAct>, ui: &mut Ui<'_>) {
    let mut draft = r.draft.clone();
    let resp = ui
        .text_input(&mut draft)
        .small()
        .w_fill()
        .autofocus()
        .max_length(48)
        .placeholder("Mapping name")
        .aria_label("Mapping name")
        .response();
    let focused = resp.focused();
    if focused && ui.key_pressed(cpui::Key::Escape) {
        acts.push(MidiAct::CancelRename);
        return;
    }
    let done = resp.submitted() || (r.had_focus && !focused);
    acts.push(MidiAct::UpdateRename { draft, focused });
    if done {
        acts.push(MidiAct::CommitRename);
    }
}

fn param_label(theme: &Theme, ui: &mut Ui<'_>, text: &str) {
    ui.text(text)
        .text_size(11)
        .text_color(theme.muted_foreground);
}

/// How [`render_params`] lays its controls out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ParamsLayout {
    /// Indented under a mappings-table row.
    Table,
    /// No indent and narrower inputs, for the surface inspector.
    Compact,
}

/// Second row of a mapping: range, taper, takeover, button mode, or effect slot.
#[expect(clippy::too_many_lines, reason = "one arm per action kind")]
pub(crate) fn render_params(
    state: &UiState,
    theme: &Theme,
    binding: &MidiBinding,
    layout: ParamsLayout,
    acts: &mut Vec<MidiAct>,
    ui: &mut Ui<'_>,
) {
    let compact = layout == ParamsLayout::Compact;
    let input_w = if compact { 64.0 } else { 92.0 };
    let has_params = !matches!(
        binding.action,
        MidiAction::LoadProfile { .. } | MidiAction::Undo | MidiAction::Redo
    );
    if !has_params {
        return;
    }
    let mut next = binding.clone();
    let mut changed = false;
    ui.flow()
        .w_fill()
        .pl(if compact { 0.0 } else { COL_ON + COL_GAP })
        .items_center()
        .gap(if compact { 10.0 } else { 16.0 })
        .children(|ui| match &mut next.action {
            MidiAction::Gain {
                min_db,
                max_db,
                taper,
                takeover,
                ..
            } => {
                ui.flow().items_center().gap(6).children(|ui| {
                    ui.row().items_center().gap(6).children(|ui| {
                        param_label(theme, ui, "Range");
                        let mut lo = *min_db;
                        if ui
                            .number_input(&mut lo, GAIN_RANGE_MIN_DB..=(*max_db - 1.0))
                            .decimals(1)
                            .small()
                            .w(input_w)
                            .aria_label("Minimum gain in dB")
                            .changed()
                        {
                            *min_db = lo;
                            changed = true;
                        }
                    });
                    ui.row().items_center().gap(6).children(|ui| {
                        param_label(theme, ui, "to");
                        let mut hi = *max_db;
                        if ui
                            .number_input(&mut hi, (*min_db + 1.0)..=GAIN_RANGE_MAX_DB)
                            .decimals(1)
                            .small()
                            .w(input_w)
                            .aria_label("Maximum gain in dB")
                            .changed()
                        {
                            *max_db = hi;
                            changed = true;
                        }
                        param_label(theme, ui, "dB");
                    });
                });
                ui.row().items_center().gap(6).children(|ui| {
                    param_label(theme, ui, "Taper");
                    changed |= ui
                        .segmented(taper)
                        .aria_label("Gain taper")
                        .small()
                        .children(|g| {
                            g.item(MidiTaper::AudioDb, "Audio");
                            g.item(MidiTaper::Linear, "Linear");
                        });
                });
                takeover_control(theme, takeover, &mut changed, ui);
            }
            MidiAction::Pan { takeover, .. } => {
                takeover_control(theme, takeover, &mut changed, ui);
            }
            MidiAction::Mute { mode, .. }
            | MidiAction::Solo { mode, .. }
            | MidiAction::Mono { mode, .. } => {
                mode_control(theme, mode, &mut changed, ui);
            }
            MidiAction::DspBypass {
                target,
                slot_id,
                mode,
            } => {
                mode_control(theme, mode, &mut changed, ui);
                let chain = state
                    .virtual_nodes
                    .iter()
                    .find(|v| v.id == *target)
                    .map(|v| v.dsp_chain.as_slice())
                    .or_else(|| {
                        state
                            .nodes
                            .iter()
                            .find(|n| n.name == *target)
                            .map(|n| n.dsp_chain.as_slice())
                    })
                    .unwrap_or_default();
                let mut options: Vec<(Option<String>, String)> =
                    vec![(None, "Whole chain".to_owned())];
                options.extend(chain.iter().enumerate().map(|(i, s)| {
                    (
                        Some(s.slot_id.clone()),
                        format!("{}. {}", i + 1, effect_title(&s.effect)),
                    )
                }));
                if let Some(id) = slot_id.as_ref()
                    && !options.iter().any(|(v, _)| v.as_ref() == Some(id))
                {
                    options.push((Some(id.clone()), format!("{id} (missing)")));
                }
                ui.row().items_center().gap(6).children(|ui| {
                    param_label(theme, ui, "Effect");
                    let mut slot = slot_id.clone();
                    if ui
                        .select(&mut slot, &options)
                        .small()
                        .w(170)
                        .aria_label("Effect slot")
                        .changed()
                    {
                        *slot_id = slot;
                        changed = true;
                    }
                });
            }
            MidiAction::LoadProfile { .. } | MidiAction::Undo | MidiAction::Redo => {}
        });
    if changed && next != *binding {
        acts.push(MidiAct::Command(UiCommand::UpdateMidiBinding(next)));
    }
}

fn takeover_control(
    theme: &Theme,
    takeover: &mut MidiTakeover,
    changed: &mut bool,
    ui: &mut Ui<'_>,
) {
    ui.row().items_center().gap(6).children(|ui| {
        param_label(theme, ui, "Takeover");
        *changed |= ui
            .segmented(takeover)
            .aria_label("Soft takeover")
            .small()
            .children(|g| {
                g.item(MidiTakeover::Pickup, "Pickup")
                    .tooltip("Wait until the fader crosses the current value");
                g.item(MidiTakeover::Immediate, "Immediate")
                    .tooltip("Jump to the fader position on every move");
            });
    });
}

fn mode_control(theme: &Theme, mode: &mut MidiButtonMode, changed: &mut bool, ui: &mut Ui<'_>) {
    ui.row().items_center().gap(6).children(|ui| {
        param_label(theme, ui, "Button");
        *changed |= ui
            .segmented(mode)
            .aria_label("Button mode")
            .small()
            .children(|g| {
                g.item(MidiButtonMode::Toggle, "Toggle")
                    .tooltip("Each press flips the state");
                g.item(MidiButtonMode::Momentary, "Momentary")
                    .tooltip("Active only while held");
                g.item(MidiButtonMode::Trigger, "Trigger")
                    .tooltip("Fires once per press");
            });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converting_actions_keeps_valid_targets_and_modes() {
        let state = UiState::demo_console();
        let mute = MidiAction::Mute {
            target: "mic".to_owned(),
            mode: MidiButtonMode::Momentary,
        };
        assert_eq!(
            convert_action(&state, &mute, ActionKind::Solo),
            Some(MidiAction::Solo {
                target: "mic".to_owned(),
                mode: MidiButtonMode::Momentary,
            })
        );
        // Devices cannot be soloed: the target falls back to the first channel.
        let device_mute = MidiAction::Mute {
            target: "alsa_output.usb-sennheiser".to_owned(),
            mode: MidiButtonMode::Toggle,
        };
        let solo = convert_action(&state, &device_mute, ActionKind::Solo);
        assert_eq!(solo.as_ref().and_then(action_target), Some("desktop"));
        assert_eq!(
            convert_action(&state, &mute, ActionKind::LoadProfile),
            Some(MidiAction::LoadProfile {
                name: "default".to_owned(),
            })
        );
        assert_eq!(
            convert_action(&state, &mute, ActionKind::Undo),
            Some(MidiAction::Undo)
        );
    }

    #[test]
    fn converting_to_a_kind_without_targets_is_refused() {
        let mut state = UiState::demo_console();
        let mute = MidiAction::Mute {
            target: "mic".to_owned(),
            mode: MidiButtonMode::Toggle,
        };
        state.profiles.clear();
        assert_eq!(convert_action(&state, &mute, ActionKind::LoadProfile), None);
        state.virtual_nodes.clear();
        assert_eq!(convert_action(&state, &mute, ActionKind::Solo), None);
        // Devices remain valid gain targets without any channels.
        assert!(convert_action(&state, &mute, ActionKind::Gain).is_some());
        assert_eq!(
            convert_action(&state, &mute, ActionKind::Redo),
            Some(MidiAction::Redo)
        );
    }

    #[test]
    fn next_free_cc_skips_mapped_controllers() {
        let state = UiState::demo_console();
        assert_eq!(
            next_free_cc(&state.midi),
            MidiMatcher::Cc {
                channel: 0,
                controller: 0,
            }
        );
        let mut midi = state.midi;
        for b in &mut midi.bindings {
            b.matcher = MidiMatcher::Cc {
                channel: 0,
                controller: 0,
            };
        }
        assert_eq!(
            next_free_cc(&midi),
            MidiMatcher::Cc {
                channel: 0,
                controller: 1,
            }
        );
    }

    #[test]
    fn learn_subject_names_the_binding_or_new_action() {
        let mut state = UiState::demo_console();
        assert_eq!(learn_subject(&state), None);
        state.push_command(UiCommand::StartMidiLearn {
            binding_id: Some("midi-5".to_owned()),
            action: None,
        });
        assert_eq!(
            learn_subject(&state).as_deref(),
            Some("Headphones · FX bypass")
        );
        state.push_command(UiCommand::StartMidiLearn {
            binding_id: None,
            action: Some(MidiAction::Pan {
                target: "music".to_owned(),
                takeover: MidiTakeover::Pickup,
            }),
        });
        assert_eq!(learn_subject(&state).as_deref(), Some("Music · Pan"));
        state.push_command(UiCommand::CancelMidiLearn);
        assert_eq!(learn_subject(&state), None);
    }

    #[test]
    fn activity_level_normalises_cc_and_pitch_bend() {
        let mut input = UiState::demo_console().midi.last_input.unwrap();
        input.value = 127;
        assert!((activity_level(&input) - 1.0).abs() < 1e-6);
        input.matcher = MidiMatcher::PitchBend { channel: 0 };
        input.value = 0;
        assert!((activity_level(&input) - 0.5).abs() < 0.01);
    }
}
