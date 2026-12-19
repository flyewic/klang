//! Controller surface pane of the MIDI view: the controller drawn as named controls.
//!
//! - **Set up**: pick a template, build a generic strip layout, or "wiggle everything" and let
//!   `klang-control` lay the controls out as they are discovered.
//! - **Walk the board**: the next unlearned control pulses; moving it on the hardware learns it
//!   and the walk moves on.
//! - **Assign**: click a control (or move it: touch-to-find) and the inspector drawer slides out
//!   from the right to pick what it does, per shift layer.
//! - **Monitor**: the drawing mirrors live state: fader caps, knob arcs, lit buttons, meters.

use std::time::Duration;

use cpui::accesskit::Role;
use cpui::{
    ButtonVariant, Color, FileDialog, Font, FontWeight, IconName, Path, Rect, StrokeStyle, Theme,
    Ui,
};
use klang_protocol::{
    MidiAction, MidiBinding, MidiControl, MidiControlAssignment, MidiControlKind, MidiFeedback,
    MidiInputMode, MidiMatcher, MidiRelativeEncoding, MidiSurface, MidiTaper,
};

use crate::midi::{
    ActionKind, MidiAct, ParamsLayout, TargetSet, action_target, convert_action, describe_action,
    render_params, section_header, set_action_target, target_options,
};
use crate::midi_layout::{
    FormFactorPreset, MAX_EDITOR_COL, MAX_EDITOR_ROW, add_control_at, append_strip,
    build_preset_surface, cell_occupied, delete_control, duplicate_control, move_control_to,
    rect_free,
};
use crate::state::{SurfaceBuilder, UiCommand, UiState, walk_order};
use crate::widgets::{caption, fit_text, meter_pos, well};

/// Width of one drawing column (channel strip).
const CELL_W: f32 = 50.0;
/// Compact width for button-only columns (e.g. transport or S/M/R button columns).
const COMPACT_CELL_W: f32 = 40.0;
/// Height of the target label under each control.
const LABEL_H: f32 = 16.0;
/// Inspector drawer width.
const INSPECTOR_W: f32 = 300.0;
/// Pulse animation frame interval while a control is being captured.
const PULSE_FRAME: Duration = Duration::from_millis(33);

// Surface list (device panel) ------------------------------------------------------------------

/// The "SURFACES" group of the device panel: configured controllers, new, and import.
pub(crate) fn render_surface_list(
    state: &UiState,
    theme: &Theme,
    acts: &mut Vec<MidiAct>,
    ui: &mut Ui<'_>,
) {
    if let Some([path]) = ui.file_dialog_result("midi-surface-import") {
        acts.push(MidiAct::Command(UiCommand::ImportMidiSurface {
            path: path.clone(),
        }));
    }
    ui.column().w_fill().children(|ui| {
        section_header(theme, ui, "CONTROLLERS", |ui| {
            if ui
                .button("Import surface")
                .icon(IconName::Upload)
                .ghost()
                .small()
                .icon_only()
                .tooltip("Import a shared surface file")
                .clicked()
            {
                ui.show_file_dialog(
                    "midi-surface-import",
                    FileDialog::open_file().filter("Klang surface", &["toml"]),
                );
            }
            if ui
                .button("New surface")
                .icon(IconName::Plus)
                .ghost()
                .small()
                .icon_only()
                .tooltip("Set up a controller")
                .clicked()
            {
                acts.push(MidiAct::SetCreating(true));
            }
        });
        well(theme, ui, |ui| {
            if state.midi.surfaces.is_empty() {
                ui.column().w_fill().px(12).py(12).gap(8).children(|ui| {
                    ui.text("No controller set up yet")
                        .text_size(12)
                        .text_color(theme.foreground);
                    if ui
                        .button("Set up a controller")
                        .icon(IconName::Plus)
                        .small()
                        .primary()
                        .clicked()
                    {
                        acts.push(MidiAct::SetCreating(true));
                    }
                });
                return;
            }
            for (idx, surface) in state.midi.surfaces.iter().enumerate() {
                if idx > 0 {
                    ui.separator();
                }
                let selected = state.midi_ui.surface.as_deref() == Some(surface.id.as_str())
                    && !state.midi_ui.creating;
                let learned = surface.controls.iter().filter(|c| c.confirmed).count();
                ui.key(("midi-surface", &surface.id), |ui| {
                    let ((), resp) = ui
                        .row()
                        .w_fill()
                        .px(12)
                        .py(8)
                        .gap(10)
                        .items_center()
                        .when(selected, |r| r.bg(theme.accent.alpha(0.10)))
                        .children_with_response(|ui| {
                            ui.icon(IconName::Keyboard)
                                .size(14)
                                .text_color(if selected {
                                    theme.accent
                                } else {
                                    theme.muted_foreground
                                });
                            ui.column().w_fill().min_w(0).gap(1).children(|ui| {
                                ui.text(&surface.name)
                                    .text_size(12)
                                    .truncate()
                                    .text_color(theme.foreground);
                                ui.text(format!(
                                    "{learned}/{} controls learned",
                                    surface.controls.len()
                                ))
                                .text_size(10)
                                .text_color(theme.muted_foreground);
                            });
                        });
                    if resp.clicked() {
                        acts.push(MidiAct::SelectSurface(surface.id.clone()));
                    }
                });
            }
        });
    });
}

// Surface tab ----------------------------------------------------------------------------------

/// The controller pane: setup page, or the selected surface's drawing and inspector.
pub(crate) fn render_surface_tab(
    state: &UiState,
    theme: &Theme,
    acts: &mut Vec<MidiAct>,
    ui: &mut Ui<'_>,
) {
    let surface = state.selected_surface();
    match surface {
        Some(surface) if !state.midi_ui.creating => {
            render_surface(state, theme, surface, acts, ui);
        }
        _ => render_setup(state, theme, acts, ui),
    }
}

fn render_surface(
    state: &UiState,
    theme: &Theme,
    surface: &MidiSurface,
    acts: &mut Vec<MidiAct>,
    ui: &mut Ui<'_>,
) {
    let capturing = state
        .midi
        .capture
        .as_ref()
        .filter(|c| c.surface_id == surface.id);
    if capturing.is_some() {
        ui.request_repaint_after(PULSE_FRAME);
    }
    render_surface_toolbar(state, theme, surface, acts, ui);
    ui.separator();
    if let Some(capture) = capturing {
        render_capture_banner(
            state,
            theme,
            surface,
            capture.control_id.as_deref(),
            acts,
            ui,
        );
    } else if state.midi_ui.editing_layout {
        render_layout_editor_bar(theme, surface, acts, ui);
    }
    let selected_control = state
        .midi_ui
        .control
        .as_deref()
        .and_then(|id| surface.control(id));
    ui.row().fill().min_h(0).children(|ui| {
        ui.scroll().both_axes().w_fill().h_fill().children(|ui| {
            ui.column()
                .w_fill()
                .h_fill()
                .items_center()
                .justify_center()
                .gap(14)
                .p(24)
                .children(|ui| {
                    render_drawing(state, theme, surface, acts, ui);
                    if state.midi_ui.editing_layout && capturing.is_none() {
                        ui.text(if selected_control.is_some() {
                            "Click any + cell to move the selected control there, or edit its \
                             label, position, and span in the inspector."
                        } else {
                            "Click a control to edit it, click any + cell to add one, or use the \
                             buttons above."
                        })
                        .text_size(11)
                        .text_color(theme.muted_foreground);
                    } else if selected_control.is_none() && capturing.is_none() {
                        ui.text(
                            "Click any control on the board, or move it on your controller, to \
                             inspect and assign it.",
                        )
                        .text_size(11)
                        .text_color(theme.muted_foreground);
                    }
                });
        });
        if let Some(control) = selected_control {
            ui.vertical_separator();
            render_inspector_drawer(state, theme, surface, control, acts, ui);
        }
    });
}

#[expect(clippy::too_many_lines, reason = "one toolbar row of actions")]
fn render_surface_toolbar(
    state: &UiState,
    theme: &Theme,
    surface: &MidiSurface,
    acts: &mut Vec<MidiAct>,
    ui: &mut Ui<'_>,
) {
    let export_key = ("midi-surface-export", surface.id.as_str());
    if let Some([path]) = ui.file_dialog_result(export_key) {
        acts.push(MidiAct::Command(UiCommand::ExportMidiSurface {
            id: surface.id.clone(),
            path: path.clone(),
        }));
    }
    let unconfirmed = surface.controls.iter().filter(|c| !c.confirmed).count();
    let capturing = state.midi.capture.is_some();
    ui.row()
        .w_fill()
        .h(48)
        .px(16)
        .items_center()
        .gap(10)
        .children(|ui| {
            ui.column().min_w(0).gap(1).children(|ui| {
                ui.text(&surface.name)
                    .text_size(14)
                    .font_semibold()
                    .truncate()
                    .text_color(theme.foreground);
                let device = surface
                    .device
                    .clone()
                    .unwrap_or_else(|| "Any enabled device".to_owned());
                ui.text(device)
                    .text_size(10)
                    .truncate()
                    .text_color(theme.muted_foreground);
            });
            ui.spacer();
            if surface.shift.is_some() {
                ui.icon(IconName::Layers)
                    .size(13)
                    .text_color(theme.muted_foreground);
                let mut layer = state.midi_ui.layer;
                if ui
                    .segmented(&mut layer)
                    .aria_label("Shift layer")
                    .small()
                    .children(|g| {
                        g.item(0, "Base").tooltip("What controls do normally");
                        g.item(1, "Shift")
                            .tooltip("What controls do while Shift is held");
                    })
                {
                    acts.push(MidiAct::SetLayer(layer));
                }
            }
            if !capturing {
                let walk = ui
                    .button(if unconfirmed > 0 {
                        "Walk the board"
                    } else {
                        "Re-walk"
                    })
                    .icon(IconName::Play)
                    .small()
                    .variant(if unconfirmed > 0 {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Outline
                    })
                    .tooltip(
                        "Each control lights up in turn: move it on your controller to learn it",
                    )
                    .clicked();
                if walk && let Some(first) = walk_start(surface) {
                    start_walk(surface, &first, unconfirmed == 0, acts);
                }
                if ui
                    .button("Discover")
                    .icon(IconName::Shuffle)
                    .small()
                    .outline()
                    .tooltip("Move every control once, in any order: Klang adds and lays them out")
                    .clicked()
                {
                    acts.push(MidiAct::SetEditingLayout(false));
                    acts.push(MidiAct::Command(UiCommand::StartMidiCapture {
                        surface_id: surface.id.clone(),
                        control_id: None,
                    }));
                }
                let editing = state.midi_ui.editing_layout;
                if ui
                    .button(if editing {
                        "Done editing"
                    } else {
                        "Edit layout"
                    })
                    .icon(if editing {
                        IconName::Check
                    } else {
                        IconName::Edit
                    })
                    .small()
                    .variant(if editing {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Outline
                    })
                    .tooltip("Add, remove, rename, move, or duplicate controls on the board")
                    .clicked()
                {
                    acts.push(MidiAct::SetEditingLayout(!editing));
                }
            }
            if ui
                .button("Export surface")
                .icon(IconName::Download)
                .ghost()
                .small()
                .icon_only()
                .tooltip("Export as a shareable file")
                .clicked()
            {
                ui.show_file_dialog(
                    export_key,
                    FileDialog::save_file()
                        .file_name(format!("{}.toml", surface.id))
                        .filter("Klang surface", &["toml"]),
                );
            }
            let dialog = ("midi-surface-delete", surface.id.as_str());
            if ui
                .button("Delete surface")
                .icon(IconName::Trash)
                .ghost()
                .small()
                .icon_only()
                .tooltip("Delete this surface")
                .clicked()
            {
                ui.open_dialog(dialog);
            }
            if ui
                .alert_dialog(dialog, format!("Delete {}?", surface.name))
                .description(
                    "The drawing and learned controls are removed. Its mappings stay in All \
                     mappings and keep working.",
                )
                .confirm("Delete surface")
                .danger()
                .confirmed()
            {
                acts.push(MidiAct::Command(UiCommand::RemoveMidiSurface {
                    id: surface.id.clone(),
                }));
            }
        });
}

/// Toolbar strip for adding controls and strips while in interactive layout editing mode.
fn render_layout_editor_bar(
    theme: &Theme,
    surface: &MidiSurface,
    acts: &mut Vec<MidiAct>,
    ui: &mut Ui<'_>,
) {
    ui.row()
        .w_fill()
        .px(16)
        .py(8)
        .gap(8)
        .items_center()
        .bg(theme.accent.alpha(0.08))
        .children(|ui| {
            ui.text("Layout editor")
                .text_size(11)
                .font_semibold()
                .text_color(theme.foreground);
            for kind in [
                MidiControlKind::Fader,
                MidiControlKind::Knob,
                MidiControlKind::Encoder,
                MidiControlKind::Button,
                MidiControlKind::Pad,
            ] {
                let label = format!("+ {}", kind.label());
                if ui
                    .button(&label)
                    .small()
                    .outline()
                    .aria_label(format!("Add {}", kind.label()))
                    .clicked()
                    && let Some((next, id)) = add_control_at(surface, kind, None)
                {
                    acts.push(MidiAct::Command(UiCommand::SaveMidiSurface(next)));
                    acts.push(MidiAct::SelectControl(Some(id)));
                }
            }
            if ui
                .button("+ Strip")
                .small()
                .outline()
                .tooltip("Duplicate the rightmost strip into a new column")
                .clicked()
                && let Some((next, id)) = append_strip(surface)
            {
                acts.push(MidiAct::Command(UiCommand::SaveMidiSurface(next)));
                acts.push(MidiAct::SelectControl(Some(id)));
            }
        });
    ui.separator();
}

/// First control a walk starts on: the first unconfirmed one, else the first of all.
fn walk_start(surface: &MidiSurface) -> Option<String> {
    let order = walk_order(surface);
    order
        .iter()
        .find(|c| !c.confirmed)
        .or_else(|| order.first())
        .map(|c| c.id.clone())
}

#[expect(
    clippy::fn_params_excessive_bools,
    reason = "shared helper for initial walk and re-walk transitions"
)]
fn start_walk(surface: &MidiSurface, first: &str, rewalking: bool, acts: &mut Vec<MidiAct>) {
    acts.push(MidiAct::SetEditingLayout(false));
    acts.push(MidiAct::SetWalking(true));
    acts.push(MidiAct::SetRewalking(rewalking));
    acts.push(MidiAct::Command(UiCommand::StartMidiCapture {
        surface_id: surface.id.clone(),
        control_id: Some(first.to_owned()),
    }));
}

fn control_name(c: &MidiControl) -> String {
    c.label.clone().unwrap_or_else(|| {
        let n = c.id.rsplit('-').next().unwrap_or_default();
        if n.chars().all(|ch| ch.is_ascii_digit()) && !n.is_empty() {
            format!("{} {n}", c.kind.label())
        } else {
            c.id.clone()
        }
    })
}

fn render_capture_banner(
    state: &UiState,
    theme: &Theme,
    surface: &MidiSurface,
    control_id: Option<&str>,
    acts: &mut Vec<MidiAct>,
    ui: &mut Ui<'_>,
) {
    let learned = surface.controls.iter().filter(|c| c.confirmed).count();
    let total = surface.controls.len();
    ui.row()
        .w_fill()
        .px(16)
        .py(10)
        .bg(theme.warning.alpha(0.12))
        .items_center()
        .gap(12)
        .children(|ui| {
            ui.spinner().size(14);
            if let Some(c) = control_id.and_then(|id| surface.control(id)) {
                ui.column().min_w(0).gap(1).children(|ui| {
                    ui.text(format!("Move {} on your controller", control_name(c)))
                        .text_size(13)
                        .font_semibold()
                        .text_color(theme.foreground);
                    let hint = match c.kind {
                        MidiControlKind::Button | MidiControlKind::Pad => {
                            "Press and release it once."
                        }
                        MidiControlKind::Encoder => "Turn it a few clicks.",
                        MidiControlKind::Fader | MidiControlKind::Knob => {
                            "Sweep it through part of its range."
                        }
                    };
                    ui.text(format!("{hint} {learned} of {total} learned."))
                        .text_size(11)
                        .text_color(theme.muted_foreground);
                });
                ui.spacer();
                if state.midi_ui.walking
                    && ui
                        .button("Skip")
                        .icon(IconName::SkipForward)
                        .small()
                        .outline()
                        .tooltip(if state.midi_ui.rewalking {
                            "Move to the next control"
                        } else {
                            "Leave this one for later"
                        })
                        .clicked()
                {
                    let next = if state.midi_ui.rewalking {
                        crate::state::next_in_walk_order(surface, &c.id)
                    } else {
                        crate::state::next_unconfirmed(surface, &c.id)
                    };
                    if let Some(next) = next {
                        acts.push(MidiAct::Command(UiCommand::StartMidiCapture {
                            surface_id: surface.id.clone(),
                            control_id: Some(next),
                        }));
                    } else {
                        acts.push(MidiAct::Command(UiCommand::CancelMidiCapture));
                    }
                }
            } else {
                ui.column().min_w(0).gap(1).children(|ui| {
                    ui.text("Move every control once, in any order")
                        .text_size(13)
                        .font_semibold()
                        .text_color(theme.foreground);
                    ui.text(format!(
                        "Klang adds each one and arranges them into strips. {total} found so \
                             far. Drag them around afterwards to match your controller."
                    ))
                    .text_size(11)
                    .text_color(theme.muted_foreground);
                });
                ui.spacer();
            }
            ui.text("Esc")
                .mono()
                .text_size(10)
                .text_color(theme.muted_foreground);
            if ui
                .button(if control_id.is_some() { "Stop" } else { "Done" })
                .icon(IconName::Check)
                .small()
                .primary()
                .clicked()
            {
                acts.push(MidiAct::Command(UiCommand::CancelMidiCapture));
            }
        });
    ui.separator();
}

// Drawing --------------------------------------------------------------------------------------

/// Height of a control of `kind` on the drawing (without its label).
const fn kind_height(kind: MidiControlKind) -> f32 {
    match kind {
        MidiControlKind::Fader => 132.0,
        MidiControlKind::Knob | MidiControlKind::Encoder => 54.0,
        MidiControlKind::Button => 36.0,
        MidiControlKind::Pad => 52.0,
    }
}

/// Live values the drawing mirrors for one control.
#[derive(Debug, Clone, Copy, Default)]
struct LiveValue {
    /// Normalised position (`0..=1`) of a continuous action.
    position: Option<f32>,
    /// Whether a toggle action is on.
    lit: Option<bool>,
    /// Meter level (`0..=1`) of the target channel.
    meter: Option<f32>,
    /// Accent of the target channel.
    accent: Option<Color>,
}

fn binding_for<'a>(
    state: &'a UiState,
    surface: &MidiSurface,
    control: &MidiControl,
    layer: u8,
) -> Option<&'a MidiBinding> {
    state.midi.bindings.iter().find(|b| {
        b.layer == layer
            && b.control
                .as_ref()
                .is_some_and(|r| r.surface == surface.id && r.control == control.id)
    })
}

fn live_value(state: &UiState, binding: Option<&MidiBinding>) -> LiveValue {
    let Some(binding) = binding else {
        return LiveValue::default();
    };
    let target = action_target(&binding.action);
    let virt = target.and_then(|t| state.virtual_nodes.iter().find(|v| v.id == t));
    let node = target.and_then(|t| state.nodes.iter().find(|n| n.name == t));
    let accent = virt.map(|v| state.theme.signal.strip_accent(v.color.as_deref()));
    let node_id = virt.and_then(|v| v.node_id).or_else(|| node.map(|n| n.id));
    let meter = node_id
        .and_then(|id| state.meters.get(&id))
        .map(|m| meter_pos(m.peak_l_db.max(m.peak_r_db)));
    let mut out = LiveValue {
        meter,
        accent,
        ..LiveValue::default()
    };
    match &binding.action {
        MidiAction::Gain {
            min_db,
            max_db,
            taper,
            ..
        } => {
            let db = virt
                .map(|v| v.gain_db.get())
                .or_else(|| node.map(|n| n.gain_db.get()));
            out.position = db.map(|db| gain_norm(*taper, *min_db, *max_db, db));
        }
        MidiAction::Pan { .. } => out.position = virt.map(|v| f32::midpoint(v.pan.get(), 1.0)),
        MidiAction::Mute { .. } => out.lit = virt.map(|v| v.muted).or(node.map(|n| n.muted)),
        MidiAction::Solo { .. } => out.lit = virt.map(|v| v.solo),
        MidiAction::Mono { .. } => out.lit = virt.map(|v| v.mono),
        MidiAction::DspBypass { .. }
        | MidiAction::DspParam { .. }
        | MidiAction::LoadProfile { .. }
        | MidiAction::Undo
        | MidiAction::Redo => {}
    }
    out
}

/// Whether `port_name` belongs to `surface` (`device == None` matches any enabled port).
fn input_matches_surface(surface: &MidiSurface, port_name: &str) -> bool {
    surface
        .device
        .as_deref()
        .is_none_or(|d| d.eq_ignore_ascii_case(port_name))
}

/// Follows raw hardware input whenever a control is unassigned or its binding does not expose
/// a continuous/lit value, so live movement always animates on the visual board.
fn raw_input_value(
    state: &UiState,
    surface: &MidiSurface,
    control: &MidiControl,
    live: &mut LiveValue,
) {
    let Some(input) = state.midi.last_input.as_ref().filter(|i| {
        control.matcher == Some(i.matcher) && input_matches_surface(surface, &i.port_name)
    }) else {
        return;
    };
    let norm = match input.matcher {
        MidiMatcher::PitchBend { .. } => {
            ((f32::from(input.value) + 8192.0) / 16383.0).clamp(0.0, 1.0)
        }
        MidiMatcher::Cc { .. } | MidiMatcher::Note { .. } | MidiMatcher::ProgramChange { .. } => {
            (f32::from(input.value) / 127.0).clamp(0.0, 1.0)
        }
    };
    if control.kind.is_continuous() {
        if live.position.is_none() && !matches!(control.input, MidiInputMode::Relative { .. }) {
            live.position = Some(norm);
        }
    } else if live.lit.is_none() {
        live.lit = Some(norm >= 0.5);
    }
}

/// Normalised fader position of `db` on a binding's range (inverse of its taper).
fn gain_norm(taper: MidiTaper, min_db: f32, max_db: f32, db: f32) -> f32 {
    let (lo, hi) = (min_db.min(max_db), min_db.max(max_db));
    if hi - lo <= 1e-4 {
        return 0.0;
    }
    let frac = ((db - lo) / (hi - lo)).clamp(0.0, 1.0);
    match taper {
        MidiTaper::AudioDb => 1.0 - (1.0 - frac).sqrt(),
        MidiTaper::Linear => frac,
    }
}

/// How a control is drawn this frame.
#[derive(Debug, Clone, Copy)]
struct CellLook {
    selected: bool,
    /// `Some(phase)` while this control is being captured (`0..=1` pulse).
    capturing: Option<f32>,
    /// The last MIDI input came from this control.
    touched: bool,
}

#[expect(clippy::too_many_lines, reason = "column-major grid with row spans")]
fn render_drawing(
    state: &UiState,
    theme: &Theme,
    surface: &MidiSurface,
    acts: &mut Vec<MidiAct>,
    ui: &mut Ui<'_>,
) {
    let editing = state.midi_ui.editing_layout && state.midi.capture.is_none();
    if surface.controls.is_empty() && !editing {
        ui.column().w(420).gap(10).children(|ui| {
            ui.text("No controls yet")
                .text_size(14)
                .font_semibold()
                .text_color(theme.foreground);
            ui.text(
                "Choose Discover and move every fader, knob, and button once, or click Edit \
                 layout to place controls on the board.",
            )
            .text_size(12)
            .text_color(theme.muted_foreground);
        });
        return;
    }
    let base_cols = surface
        .controls
        .iter()
        .map(|c| c.col.saturating_add(c.col_span.max(1)))
        .max()
        .unwrap_or(0);
    let base_rows = surface
        .controls
        .iter()
        .map(|c| c.row.saturating_add(c.row_span.max(1)))
        .max()
        .unwrap_or(0);
    let cols = if editing {
        base_cols.saturating_add(1).clamp(1, MAX_EDITOR_COL + 1)
    } else {
        base_cols
    };
    let rows = if editing {
        base_rows.saturating_add(1).clamp(1, MAX_EDITOR_ROW + 1)
    } else {
        base_rows
    };
    let row_heights: Vec<f32> = (0..rows)
        .map(|r| {
            surface
                .controls
                .iter()
                .filter(|c| c.row == r && c.row_span <= 1)
                .map(|c| kind_height(c.kind))
                .fold(30.0, f32::max)
                + LABEL_H
        })
        .collect();
    let col_widths: Vec<f32> = (0..cols)
        .map(|col| {
            let col_ctls: Vec<&MidiControl> = surface
                .controls
                .iter()
                .filter(|c| c.col == col && c.col_span <= 1)
                .collect();
            let compact = !col_ctls.is_empty()
                && col_ctls.iter().all(|c| {
                    c.kind == MidiControlKind::Button
                        && c.label.as_deref().is_none_or(|l| l.chars().count() <= 5)
                });
            if compact { COMPACT_CELL_W } else { CELL_W }
        })
        .collect();
    let capture = state
        .midi
        .capture
        .as_ref()
        .filter(|c| c.surface_id == surface.id);
    let capture_target = capture.and_then(|c| c.control_id.as_deref());
    let phase = {
        let t = state
            .anim_time
            .unwrap_or_else(|| ui.elapsed())
            .as_secs_f32();
        f32::midpoint((t * 6.0).sin(), 1.0)
    };
    let touched = state
        .midi
        .last_input
        .as_ref()
        .filter(|i| capture.is_none() && input_matches_surface(surface, &i.port_name))
        .map(|i| i.matcher);
    let layer = state.midi_ui.layer;
    let has_col_span = surface.controls.iter().any(|c| c.col_span > 1);

    if has_col_span {
        ui.column()
            .p(14)
            .bg(theme.surface)
            .border(1, theme.border)
            .rounded(12)
            .children(|ui| {
                for (row_idx, &h) in row_heights.iter().enumerate() {
                    let row = u8::try_from(row_idx).unwrap_or(u8::MAX);
                    ui.key(("midi-row", row), |ui| {
                        ui.row().gap(4).children(|ui| {
                            let mut skip_until: u8 = 0;
                            for (col_idx, &cw) in col_widths.iter().enumerate() {
                                let col = u8::try_from(col_idx).unwrap_or(u8::MAX);
                                if col < skip_until {
                                    continue;
                                }
                                let Some(control) = surface
                                    .controls
                                    .iter()
                                    .find(|c| c.row == row && c.col == col)
                                else {
                                    if editing && !cell_occupied(surface, col, row, None) {
                                        empty_edit_cell(
                                            state, theme, surface, col, row, cw, h, acts, ui,
                                        );
                                    } else {
                                        ui.row().w(cw).h(h).children(|_| {});
                                    }
                                    continue;
                                };
                                let span = control.col_span.max(1);
                                let cell_w: f32 = if span > 1 {
                                    skip_until = col.saturating_add(span);
                                    let sum: f32 = col_widths
                                        .get(col_idx..col_idx + usize::from(span))
                                        .map_or(cw, |s| s.iter().sum());
                                    sum + 4.0 * f32::from(span - 1)
                                } else {
                                    cw
                                };
                                let binding = binding_for(state, surface, control, layer);
                                let look = CellLook {
                                    selected: state.midi_ui.control.as_deref()
                                        == Some(control.id.as_str()),
                                    capturing: (capture_target == Some(control.id.as_str()))
                                        .then_some(phase),
                                    touched: control.matcher.is_some()
                                        && touched == control.matcher,
                                };
                                let label = cell_label(state, surface, control, binding);
                                let mut live = live_value(state, binding);
                                raw_input_value(state, surface, control, &mut live);
                                let clicked = ui.key(("midi-cell", &control.id), |ui| {
                                    control_cell(theme, control, &label, live, look, cell_w, h, ui)
                                });
                                if clicked {
                                    acts.push(MidiAct::SelectControl(Some(control.id.clone())));
                                    if state.midi_ui.walking && capture.is_some() {
                                        acts.push(MidiAct::Command(UiCommand::StartMidiCapture {
                                            surface_id: surface.id.clone(),
                                            control_id: Some(control.id.clone()),
                                        }));
                                    }
                                }
                            }
                        });
                    });
                }
            });
        return;
    }

    // Detect the first column that begins the channel-strip section (after any left-side
    // transport cluster) so we can draw a clean hairline separator between sections.
    let first_strip_col = (0..cols).find(|&col| {
        let col_ctls: Vec<&MidiControl> =
            surface.controls.iter().filter(|c| c.col == col).collect();
        let next_has_fader = surface
            .controls
            .iter()
            .any(|c| c.col == col.saturating_add(1) && c.kind == MidiControlKind::Fader);
        col_ctls.iter().any(|c| c.kind.is_continuous())
            || (next_has_fader
                && col_ctls
                    .iter()
                    .all(|c| matches!(c.label.as_deref(), Some("S" | "M" | "R"))))
    });

    ui.row()
        .gap(4)
        .p(14)
        .bg(theme.surface)
        .border(1, theme.border)
        .rounded(12)
        .children(|ui| {
            for (col_idx, &col_w) in col_widths.iter().enumerate() {
                let col = u8::try_from(col_idx).unwrap_or(u8::MAX);
                if col > 0 && first_strip_col == Some(col) {
                    ui.row().px(6).h_fill().children(|ui| {
                        ui.vertical_separator();
                    });
                }
                let column: Vec<&MidiControl> =
                    surface.controls.iter().filter(|c| c.col == col).collect();
                ui.key(("midi-col", col), |ui| {
                    ui.column().w(col_w).children(|ui| {
                        let mut skip_until: u8 = 0;
                        for (row_idx, &h) in row_heights.iter().enumerate() {
                            let row = u8::try_from(row_idx).unwrap_or(u8::MAX);
                            if row < skip_until {
                                continue;
                            }
                            let Some(control) = column.iter().find(|c| c.row == row) else {
                                if editing && !cell_occupied(surface, col, row, None) {
                                    empty_edit_cell(
                                        state, theme, surface, col, row, col_w, h, acts, ui,
                                    );
                                } else {
                                    ui.row().w(col_w).h(h).children(|_| {});
                                }
                                continue;
                            };
                            let span = control.row_span.max(1);
                            let cell_h: f32 = if span > 1 {
                                skip_until = row.saturating_add(span);
                                row_heights
                                    .get(row_idx..row_idx + usize::from(span))
                                    .map_or(h, |slice| slice.iter().sum())
                            } else {
                                h
                            };
                            let binding = binding_for(state, surface, control, layer);
                            let look = CellLook {
                                selected: state.midi_ui.control.as_deref()
                                    == Some(control.id.as_str()),
                                capturing: (capture_target == Some(control.id.as_str()))
                                    .then_some(phase),
                                touched: control.matcher.is_some() && touched == control.matcher,
                            };
                            let label = cell_label(state, surface, control, binding);
                            let mut live = live_value(state, binding);
                            raw_input_value(state, surface, control, &mut live);
                            let clicked = ui.key(("midi-cell", &control.id), |ui| {
                                control_cell(theme, control, &label, live, look, col_w, cell_h, ui)
                            });
                            if clicked {
                                acts.push(MidiAct::SelectControl(Some(control.id.clone())));
                                if state.midi_ui.walking && capture.is_some() {
                                    acts.push(MidiAct::Command(UiCommand::StartMidiCapture {
                                        surface_id: surface.id.clone(),
                                        control_id: Some(control.id.clone()),
                                    }));
                                }
                            }
                        }
                    });
                });
            }
        });
}

/// Clickable `+` grid slot shown in Edit layout mode to move the selected control or add one.
#[expect(
    clippy::too_many_arguments,
    reason = "grid slot renderer receives cell coordinates, dimensions, and action sink"
)]
fn empty_edit_cell(
    state: &UiState,
    theme: &Theme,
    surface: &MidiSurface,
    col: u8,
    row: u8,
    w: f32,
    h: f32,
    acts: &mut Vec<MidiAct>,
    ui: &mut Ui<'_>,
) {
    let selected_id = state.midi_ui.control.as_deref();
    let aria = if selected_id.is_some() {
        format!(
            "Move selected control to column {} row {}",
            col + 1,
            row + 1
        )
    } else {
        format!("Add control at column {} row {}", col + 1, row + 1)
    };
    let clicked = ui.key(("midi-empty-cell", col, row), |ui| {
        ui.canvas(w, h)
            .track_pointer()
            .aria_role(Role::Button)
            .aria_label(aria)
            .paint(|p| {
                let (cw, ch) = p.size();
                let inset = 4.0;
                let rect = Rect::new(
                    inset,
                    inset,
                    (cw - inset * 2.0).max(8.0),
                    (ch - LABEL_H - inset).max(8.0),
                );
                p.stroke_path(
                    &rounded_path(rect, 6.0),
                    StrokeStyle::new(1.0),
                    theme.border.alpha(0.65),
                );
                let cx = rect.x + rect.w / 2.0;
                let cy = rect.y + rect.h / 2.0;
                let arm = 4.0;
                let plus = theme.muted_foreground.alpha(0.6);
                p.line((cx - arm, cy), (cx + arm, cy), 1.2, plus);
                p.line((cx, cy - arm), (cx, cy + arm), 1.2, plus);
            })
            .clicked()
    });
    if clicked {
        if let Some(id) = selected_id {
            if let Some(next) = move_control_to(surface, id, col, row) {
                acts.push(MidiAct::Command(UiCommand::SaveMidiSurface(next)));
            }
        } else if let Some((next, id)) =
            add_control_at(surface, MidiControlKind::Button, Some((col, row)))
        {
            acts.push(MidiAct::Command(UiCommand::SaveMidiSurface(next)));
            acts.push(MidiAct::SelectControl(Some(id)));
        }
    }
}

/// Text under a control: its target, or its name when unassigned.
fn cell_label(
    state: &UiState,
    surface: &MidiSurface,
    control: &MidiControl,
    binding: Option<&MidiBinding>,
) -> String {
    if surface.shift.as_deref() == Some(control.id.as_str()) {
        return "Shift".to_owned();
    }
    match binding {
        Some(b) => match &b.action {
            MidiAction::Gain { target, .. } | MidiAction::Pan { target, .. } => {
                state.target_label(target).to_owned()
            }
            MidiAction::DspParam { target, param, .. } => {
                format!("{} {param}", state.target_label(target))
            }
            MidiAction::Mute { target, .. } => format!("M {}", state.target_label(target)),
            MidiAction::Solo { target, .. } => format!("S {}", state.target_label(target)),
            MidiAction::Mono { target, .. } => format!("Mono {}", state.target_label(target)),
            MidiAction::DspBypass { target, .. } => {
                format!("FX {}", state.target_label(target))
            }
            MidiAction::LoadProfile { name } => name.clone(),
            MidiAction::Undo => "Undo".to_owned(),
            MidiAction::Redo => "Redo".to_owned(),
        },
        None => control.label.clone().unwrap_or_default(),
    }
}

/// Paints one control; returns whether it was clicked.
#[expect(clippy::too_many_lines, reason = "one painter per control kind")]
#[expect(
    clippy::too_many_arguments,
    reason = "cell painter receives layout dimensions alongside theme and state"
)]
fn control_cell(
    theme: &Theme,
    control: &MidiControl,
    label: &str,
    live: LiveValue,
    look: CellLook,
    cell_w: f32,
    height: f32,
    ui: &mut Ui<'_>,
) -> bool {
    let learned = control.matcher.is_some();
    let guess = learned && !control.confirmed;
    let accent = live.accent.unwrap_or(theme.accent);
    let body = if learned {
        theme.background.mix(theme.foreground, 0.10)
    } else {
        theme.background.mix(theme.foreground, 0.04)
    };
    let edge = if learned && !guess {
        theme.border_strong
    } else {
        theme.border
    };
    let name = match control.matcher {
        Some(m) if guess => format!(
            "{} · guessed {} (not confirmed)",
            control_name(control),
            m.display_label()
        ),
        Some(m) => format!("{} · {}", control_name(control), m.display_label()),
        None => format!("{} · not learned yet", control_name(control)),
    };
    let resp = ui
        .canvas(cell_w, height)
        .track_pointer()
        .aria_role(Role::Button)
        .aria_label(name)
        .aria_value(label)
        .paint(|p| {
            let (w, h) = p.size();
            let ctl_h = h - LABEL_H;
            let cx = w / 2.0;
            // Selection / capture / touch halo behind the control.
            let halo = |hp: &mut cpui::Painter<'_>, rect: Rect, radius: f32| {
                let ring = |rp: &mut cpui::Painter<'_>, grow: f32, width: f32, color: Color| {
                    let r = Rect::new(
                        rect.x - grow,
                        rect.y - grow,
                        rect.w + grow * 2.0,
                        rect.h + grow * 2.0,
                    );
                    rp.stroke_path(
                        &rounded_path(r, radius + grow),
                        StrokeStyle::new(width),
                        color,
                    );
                };
                if let Some(phase) = look.capturing {
                    let grow = 1.5 + 2.5 * phase;
                    ring(hp, grow, 1.8, theme.warning.alpha(0.5 + 0.5 * phase));
                    ring(
                        hp,
                        grow + 2.0,
                        1.0,
                        theme.warning.alpha(0.35 * (1.0 - phase)),
                    );
                } else {
                    if look.selected {
                        ring(hp, 2.5, 1.8, theme.accent);
                    }
                    if look.touched {
                        let grow = if look.selected { 5.0 } else { 2.0 };
                        ring(hp, grow, 2.0, theme.success.alpha(0.9));
                        ring(hp, grow + 2.5, 1.2, theme.success.alpha(0.35));
                    }
                }
            };
            match control.kind {
                MidiControlKind::Fader if control.col_span > 1 => {
                    let cy = ctl_h * 0.56;
                    let pad = 16.0;
                    let tw = (w - pad * 2.0).max(24.0);
                    let track = Rect::new(pad, cy - 3.0, tw, 6.0);
                    halo(p, Rect::new(pad - 4.0, cy - 13.0, tw + 8.0, 26.0), 6.0);
                    for i in 0..=8_u8 {
                        let tx = pad + tw * (f32::from(i) / 8.0);
                        let th = if i == 4 { 10.0 } else { 6.0 };
                        p.line(
                            (tx, cy - 8.0 - th),
                            (tx, cy - 8.0),
                            1.0,
                            theme.muted_foreground.alpha(0.45),
                        );
                    }
                    p.rounded(track, 3.0, theme.muted);
                    if learned {
                        let pos = live.position.unwrap_or(0.5);
                        let cap_x = track.x + track.w * pos - 6.0;
                        let cap = Rect::new(cap_x, cy - 11.0, 12.0, 22.0);
                        p.rounded(cap, 3.0, edge);
                        p.rounded(
                            Rect::new(cap.x + 1.0, cap.y + 1.0, cap.w - 2.0, cap.h - 2.0),
                            2.5,
                            if live.position.is_some() {
                                accent
                            } else {
                                body
                            },
                        );
                        p.line(
                            (cap_x + 6.0, cap.y + 4.0),
                            (cap_x + 6.0, cap.y + cap.h - 4.0),
                            1.0,
                            theme.background.alpha(0.6),
                        );
                    }
                }
                MidiControlKind::Fader => {
                    let track = Rect::new(cx - 3.0, 10.0, 6.0, ctl_h - 20.0);
                    halo(p, Rect::new(cx - 12.0, 7.0, 24.0, ctl_h - 14.0), 6.0);
                    p.rounded(track, 3.0, theme.muted);
                    if let Some(level) = live.meter {
                        let mh = track.h * level.clamp(0.0, 1.0);
                        p.rounded(
                            Rect::new(cx + 8.0, track.y + track.h - mh, 3.0, mh),
                            1.5,
                            theme.success.alpha(0.8),
                        );
                    }
                    // Nothing to move until it is learned: just the slot and the hint.
                    if learned {
                        let pos = live.position.unwrap_or(0.75);
                        let cap_y = track.y + track.h * (1.0 - pos) - 7.0;
                        let cap = Rect::new(cx - 10.0, cap_y, 20.0, 14.0);
                        p.rounded(cap, 3.0, edge);
                        p.rounded(
                            Rect::new(cap.x + 1.0, cap.y + 1.0, cap.w - 2.0, cap.h - 2.0),
                            2.5,
                            if live.position.is_some() {
                                accent
                            } else {
                                body
                            },
                        );
                        p.line(
                            (cap.x + 4.0, cap_y + 7.0),
                            (cap.x + cap.w - 4.0, cap_y + 7.0),
                            1.0,
                            theme.background.alpha(0.6),
                        );
                    }
                }
                MidiControlKind::Knob | MidiControlKind::Encoder => {
                    let r = (ctl_h / 2.0 - 9.0).min(w / 2.0 - 9.0).min(16.0);
                    let cy = ctl_h / 2.0;
                    halo(
                        p,
                        Rect::new(cx - r - 1.0, cy - r - 1.0, r * 2.0 + 2.0, r * 2.0 + 2.0),
                        r + 1.0,
                    );
                    p.rounded(Rect::new(cx - r, cy - r, r * 2.0, r * 2.0), r, edge);
                    p.rounded(
                        Rect::new(cx - r + 1.5, cy - r + 1.5, r * 2.0 - 3.0, r * 2.0 - 3.0),
                        r - 1.5,
                        body,
                    );
                    let start = std::f32::consts::PI * 0.75;
                    let sweep = std::f32::consts::PI * 1.5;
                    if control.kind == MidiControlKind::Encoder {
                        // Endless: a dotted ring.
                        let dashes = [2.0, 3.0];
                        let mut ring = Path::new();
                        arc(&mut ring, cx, cy, r + 3.0, 0.0, std::f32::consts::TAU);
                        p.stroke_path(
                            &ring,
                            StrokeStyle::new(1.2).dash(&dashes, 0.0),
                            theme.muted_foreground,
                        );
                    }
                    let pos = live.position.unwrap_or(0.5);
                    if live.position.is_some() {
                        let mut path = Path::new();
                        arc(&mut path, cx, cy, r - 4.0, start, sweep * pos);
                        p.stroke_path(&path, StrokeStyle::new(2.5), accent);
                    }
                    let a = start + sweep * pos;
                    p.line(
                        (cx + (r - 8.0) * a.cos(), cy + (r - 8.0) * a.sin()),
                        (cx + (r - 3.0) * a.cos(), cy + (r - 3.0) * a.sin()),
                        2.0,
                        theme.foreground,
                    );
                }
                MidiControlKind::Button | MidiControlKind::Pad => {
                    let (bw, bh) = if control.kind == MidiControlKind::Pad {
                        let s = (ctl_h - 14.0).min(w - 16.0).min(38.0);
                        (s, s)
                    } else {
                        ((w - 16.0).min(34.0), (ctl_h - 14.0).min(20.0))
                    };
                    let rect = Rect::new(cx - bw / 2.0, (ctl_h - bh) / 2.0, bw, bh);
                    halo(p, rect, 5.0);
                    p.rounded(rect, 5.0, edge);
                    let fill = if live.lit == Some(true) {
                        theme.danger.mix(accent, 0.25)
                    } else {
                        body
                    };
                    p.rounded(
                        Rect::new(rect.x + 1.0, rect.y + 1.0, rect.w - 2.0, rect.h - 2.0),
                        4.0,
                        fill,
                    );
                    if control.input == MidiInputMode::Latching {
                        p.rounded(
                            Rect::new(rect.x + rect.w - 7.0, rect.y + 3.0, 4.0, 4.0),
                            2.0,
                            theme.muted_foreground,
                        );
                    }
                }
            }
            if !learned {
                let font = Font::ui(10.0).weight(FontWeight::MEDIUM);
                let t = "learn";
                let tw = p.measure(font, t);
                p.text(
                    font,
                    (cx - tw / 2.0, ctl_h / 2.0 - 7.0),
                    t,
                    theme.muted_foreground,
                );
            } else if guess {
                let font = Font::ui(11.0).weight(FontWeight::BOLD);
                p.text(font, (w - 14.0, 2.0), "?", theme.warning);
            }
            let font = Font::ui(10.0);
            let shown = fit_text(label, w - 4.0, |t| p.measure(font, t));
            let tw = p.measure(font, &shown);
            let color = if live.accent.is_some() {
                accent
            } else {
                theme.muted_foreground
            };
            p.text(font, (cx - tw / 2.0, ctl_h + 1.0), shown, color);
        });
    resp.clicked()
}

/// Closed rounded-rectangle outline.
fn rounded_path(r: Rect, radius: f32) -> Path {
    use std::f32::consts::{FRAC_PI_2, PI};
    let radius = radius.min(r.w / 2.0).min(r.h / 2.0);
    let (l, t, rt, b) = (
        r.x + radius,
        r.y + radius,
        r.x + r.w - radius,
        r.y + r.h - radius,
    );
    let mut path = Path::new();
    path.move_to(l, r.y);
    arc_to(&mut path, rt, t, radius, -FRAC_PI_2, FRAC_PI_2);
    arc_to(&mut path, rt, b, radius, 0.0, FRAC_PI_2);
    arc_to(&mut path, l, b, radius, FRAC_PI_2, FRAC_PI_2);
    arc_to(&mut path, l, t, radius, PI, FRAC_PI_2);
    path.line_to(l, r.y);
    path
}

const ARC_STEPS: u8 = 24;

/// Points along an arc of `sweep` radians from angle `start`.
fn arc_points(
    cx: f32,
    cy: f32,
    r: f32,
    start: f32,
    sweep: f32,
) -> impl Iterator<Item = (f32, f32)> {
    (0..=ARC_STEPS).map(move |i| {
        let a = start + sweep * f32::from(i) / f32::from(ARC_STEPS);
        (cx + r * a.cos(), cy + r * a.sin())
    })
}

/// Appends a polyline arc as a new subpath of `path`.
fn arc(path: &mut Path, cx: f32, cy: f32, r: f32, start: f32, sweep: f32) {
    for (i, (x, y)) in arc_points(cx, cy, r, start, sweep).enumerate() {
        if i == 0 {
            path.move_to(x, y);
        } else {
            path.line_to(x, y);
        }
    }
}

/// Continues the current subpath of `path` along an arc.
fn arc_to(path: &mut Path, cx: f32, cy: f32, r: f32, start: f32, sweep: f32) {
    for (x, y) in arc_points(cx, cy, r, start, sweep) {
        path.line_to(x, y);
    }
}

// Inspector drawer -----------------------------------------------------------------------------

fn render_inspector_drawer(
    state: &UiState,
    theme: &Theme,
    surface: &MidiSurface,
    control: &MidiControl,
    acts: &mut Vec<MidiAct>,
    ui: &mut Ui<'_>,
) {
    ui.column()
        .w(INSPECTOR_W)
        .h_fill()
        .bg(theme.surface)
        .children(|ui| {
            ui.scroll().w_fill().h_fill().children(|ui| {
                ui.column().w_fill().p(14).gap(14).children(|ui| {
                    render_control_inspector(state, theme, surface, control, acts, ui);
                });
            });
        });
}

fn inspector_row(theme: &Theme, ui: &mut Ui<'_>, label: &str, body: impl FnOnce(&mut Ui<'_>)) {
    ui.row().w_fill().items_center().gap(8).children(|ui| {
        ui.text(label)
            .text_size(11)
            .w(70)
            .text_color(theme.muted_foreground);
        body(ui);
    });
}

fn builder_field(theme: &Theme, ui: &mut Ui<'_>, label: &str, body: impl FnOnce(&mut Ui<'_>)) {
    ui.row().w_fill().items_center().gap(8).children(|ui| {
        ui.text(label).text_size(11).text_color(theme.foreground);
        ui.spacer();
        body(ui);
    });
}

/// Options for an input-mode select given a control kind.
fn input_options(kind: MidiControlKind) -> Vec<(MidiInputMode, &'static str)> {
    if kind.is_continuous() {
        vec![
            (MidiInputMode::Absolute, "Absolute"),
            (
                MidiInputMode::Relative {
                    encoding: MidiRelativeEncoding::TwosComplement,
                },
                "Relative (2's complement)",
            ),
            (
                MidiInputMode::Relative {
                    encoding: MidiRelativeEncoding::BinaryOffset,
                },
                "Relative (offset 64)",
            ),
            (
                MidiInputMode::Relative {
                    encoding: MidiRelativeEncoding::SignedBit,
                },
                "Relative (sign bit)",
            ),
        ]
    } else {
        vec![
            (MidiInputMode::Absolute, "Momentary"),
            (MidiInputMode::Latching, "Latching (toggles on device)"),
        ]
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "hardware and action sections of one control"
)]
fn render_control_inspector(
    state: &UiState,
    theme: &Theme,
    surface: &MidiSurface,
    control: &MidiControl,
    acts: &mut Vec<MidiAct>,
    ui: &mut Ui<'_>,
) {
    let save = |out: &mut Vec<MidiAct>, next: MidiControl| {
        let mut s = surface.clone();
        if let Some(slot) = s.controls.iter_mut().find(|c| c.id == next.id) {
            *slot = next;
        }
        out.push(MidiAct::Command(UiCommand::SaveMidiSurface(s)));
    };
    let is_shift = surface.shift.as_deref() == Some(control.id.as_str());

    ui.row().w_fill().items_center().gap(8).children(|ui| {
        ui.column().w_fill().min_w(0).gap(1).children(|ui| {
            ui.text(control_name(control))
                .text_size(14)
                .font_semibold()
                .text_color(theme.foreground);
            ui.text(&control.id)
                .mono()
                .text_size(10)
                .text_color(theme.muted_foreground);
        });
        if ui
            .button("Close")
            .icon(IconName::Close)
            .ghost()
            .small()
            .icon_only()
            .tooltip("Deselect control")
            .clicked()
        {
            acts.push(MidiAct::SelectControl(None));
        }
    });

    // Hardware -------------------------------------------------------------
    ui.column().w_fill().gap(8).children(|ui| {
        caption(theme, ui, "HARDWARE");
        ui.row().w_fill().items_center().gap(6).children(|ui| {
            let (text, tone) = match control.matcher {
                Some(m) if control.confirmed => (m.display_label(), crate::midi::ChipTone::Idle),
                Some(m) => (
                    format!("{}?", m.display_label()),
                    crate::midi::ChipTone::Listening,
                ),
                None => ("Not learned".to_owned(), crate::midi::ChipTone::Disabled),
            };
            crate::midi::trigger_chip(ui, &text, tone);
            if ui
                .button("Learn")
                .icon(IconName::Locate)
                .small()
                .outline()
                .tooltip("Move this control on your controller to learn it")
                .clicked()
            {
                acts.push(MidiAct::SetWalking(false));
                acts.push(MidiAct::Command(UiCommand::StartMidiCapture {
                    surface_id: surface.id.clone(),
                    control_id: Some(control.id.clone()),
                }));
            }
        });
        inspector_row(theme, ui, "Shape", |ui| {
            let mut kind = control.kind;
            let options = [
                MidiControlKind::Fader,
                MidiControlKind::Knob,
                MidiControlKind::Encoder,
                MidiControlKind::Button,
                MidiControlKind::Pad,
            ]
            .map(|k| (k, k.label()));
            if ui
                .select(&mut kind, &options)
                .small()
                .w_fill()
                .aria_label("Control shape")
                .changed()
            {
                let mut next = control.clone();
                next.kind = kind;
                if kind.is_continuous() != control.kind.is_continuous() {
                    next.input = MidiInputMode::Absolute;
                }
                if kind == MidiControlKind::Encoder
                    && !matches!(next.input, MidiInputMode::Relative { .. })
                {
                    next.input = MidiInputMode::Relative {
                        encoding: MidiRelativeEncoding::default(),
                    };
                }
                save(acts, next);
            }
        });
        inspector_row(theme, ui, "Sends", |ui| {
            let mut input = control.input;
            let options = input_options(control.kind);
            if ui
                .select(&mut input, &options)
                .small()
                .w_fill()
                .aria_label("Input mode")
                .changed()
            {
                let mut next = control.clone();
                next.input = input;
                save(acts, next);
            }
        });
        inspector_row(theme, ui, "Light", |ui| {
            let mut on = control.feedback.is_some();
            if ui
                .switch(&mut on, "")
                .aria_label("Send state back to the controller")
                .tooltip("Send Klang's state back so the LED, ring, or motor follows it")
                .changed()
            {
                let mut next = control.clone();
                next.feedback = on.then(MidiFeedback::default);
                save(acts, next);
            }
            ui.text("Follows Klang")
                .text_size(11)
                .text_color(theme.muted_foreground);
        });
        if matches!(control.kind, MidiControlKind::Button | MidiControlKind::Pad) {
            inspector_row(theme, ui, "Shift", |ui| {
                let mut on = is_shift;
                if ui
                    .switch(&mut on, "")
                    .aria_label("Use as shift button")
                    .tooltip("While held, every control does its Shift-layer job")
                    .changed()
                {
                    let mut s = surface.clone();
                    s.shift = on.then(|| control.id.clone());
                    acts.push(MidiAct::Command(UiCommand::SaveMidiSurface(s)));
                }
                ui.text("Hold for layer 2")
                    .text_size(11)
                    .text_color(theme.muted_foreground);
            });
        }
    });

    if state.midi_ui.editing_layout && state.midi.capture.is_none() {
        render_control_layout_section(theme, surface, control, acts, ui);
    }

    // Action ---------------------------------------------------------------
    if is_shift {
        well(theme, ui, |ui| {
            ui.column().w_fill().px(12).py(10).children(|ui| {
                ui.text(
                    "This button switches layers. Hold it on your controller and the drawing \
                     flips to the Shift layer.",
                )
                .text_size(11)
                .text_color(theme.muted_foreground);
            });
        });
        return;
    }
    let layer = state.midi_ui.layer;
    let binding = binding_for(state, surface, control, layer);
    ui.column().w_fill().gap(8).children(|ui| {
        caption(
            theme,
            ui,
            if layer == 0 {
                "DOES"
            } else {
                "DOES WHILE SHIFT IS HELD"
            },
        );
        if control.matcher.is_none() {
            ui.text("Learn this control first, then pick what it does.")
                .text_size(11)
                .text_color(theme.muted_foreground);
            return;
        }
        let assign = |out: &mut Vec<MidiAct>, action: Option<MidiAction>| {
            out.push(MidiAct::Command(UiCommand::AssignMidiControls(vec![
                MidiControlAssignment {
                    surface_id: surface.id.clone(),
                    control_id: control.id.clone(),
                    layer,
                    action,
                },
            ])));
        };
        let kinds: Vec<ActionKind> = if control.kind.is_continuous() {
            vec![ActionKind::Gain, ActionKind::Pan]
        } else {
            vec![
                ActionKind::Mute,
                ActionKind::Solo,
                ActionKind::Mono,
                ActionKind::DspBypass,
                ActionKind::LoadProfile,
                ActionKind::Undo,
                ActionKind::Redo,
            ]
        };
        let current = binding.map(|b| ActionKind::of(&b.action));
        let mut options: Vec<(Option<ActionKind>, &str)> = vec![(None, "Nothing")];
        options.extend(
            kinds
                .iter()
                .filter(|k| {
                    Some(**k) == current
                        || k.targets() == TargetSet::None
                        || !target_options(state, k.targets()).is_empty()
                })
                .map(|k| (Some(*k), k.label())),
        );
        if let Some(k) = current
            && !options.iter().any(|(o, _)| *o == Some(k))
        {
            options.push((Some(k), k.label()));
        }
        let mut kind = current;
        if ui
            .select(&mut kind, &options)
            .small()
            .w_fill()
            .aria_label("Action")
            .changed()
            && kind != current
        {
            match kind {
                None => assign(acts, None),
                Some(k) => {
                    let base = binding.map_or(MidiAction::Undo, |b| b.action.clone());
                    if let Some(action) = convert_action(state, &base, k) {
                        assign(acts, Some(action));
                    }
                }
            }
        }
        let Some(binding) = binding else {
            return;
        };
        if let Some(current_target) = action_target(&binding.action) {
            let target_kind = ActionKind::of(&binding.action);
            let mut targets = target_options(state, target_kind.targets());
            if !targets.iter().any(|(id, _)| id == current_target) {
                targets.push((
                    current_target.to_owned(),
                    format!("{current_target} (missing)"),
                ));
            }
            let mut target = current_target.to_owned();
            if ui
                .select(&mut target, &targets)
                .small()
                .w_fill()
                .aria_label("Target")
                .changed()
            {
                let mut action = binding.action.clone();
                set_action_target(&mut action, target);
                if let MidiAction::DspBypass { slot_id, .. } = &mut action {
                    *slot_id = None;
                }
                assign(acts, Some(action));
            }
        }
        ui.text(describe_action(state, &binding.action))
            .text_size(10)
            .text_color(theme.muted_foreground);
        render_params(state, theme, binding, ParamsLayout::Compact, acts, ui);
    });
}

/// Inspector section for renaming, repositioning, resizing, duplicating, and deleting one control.
#[expect(
    clippy::too_many_lines,
    reason = "label, grid position, span, and actions"
)]
fn render_control_layout_section(
    theme: &Theme,
    surface: &MidiSurface,
    control: &MidiControl,
    acts: &mut Vec<MidiAct>,
    ui: &mut Ui<'_>,
) {
    let save = |out: &mut Vec<MidiAct>, next: MidiControl| {
        let mut s = surface.clone();
        if let Some(slot) = s.controls.iter_mut().find(|c| c.id == next.id) {
            *slot = next;
        }
        out.push(MidiAct::Command(UiCommand::SaveMidiSurface(s)));
    };
    let board_has_row_span = surface.controls.iter().any(|c| c.row_span > 1);
    let board_has_col_span = surface.controls.iter().any(|c| c.col_span > 1);
    ui.column().w_fill().gap(8).children(|ui| {
        caption(theme, ui, "LAYOUT");
        inspector_row(theme, ui, "Label", |ui| {
            let mut label = control.label.clone().unwrap_or_default();
            let resp = ui
                .text_input(&mut label)
                .small()
                .w_fill()
                .placeholder(&control.id)
                .aria_label("Control label")
                .response();
            if resp.focused() {
                acts.push(MidiAct::SetLabelFocused(true));
            }
            if resp.changed() {
                let mut next = control.clone();
                next.label = (!label.trim().is_empty()).then_some(label);
                save(acts, next);
            }
        });
        inspector_row(theme, ui, "Column", |ui| {
            let mut col = control.col;
            if ui
                .number_input(&mut col, 0..=MAX_EDITOR_COL)
                .small()
                .w(76)
                .aria_label("Control column")
                .changed()
                && let Some(next) = move_control_to(surface, &control.id, col, control.row)
            {
                acts.push(MidiAct::Command(UiCommand::SaveMidiSurface(next)));
            }
        });
        inspector_row(theme, ui, "Row", |ui| {
            let mut row = control.row;
            if ui
                .number_input(&mut row, 0..=MAX_EDITOR_ROW)
                .small()
                .w(76)
                .aria_label("Control row")
                .changed()
                && let Some(next) = move_control_to(surface, &control.id, control.col, row)
            {
                acts.push(MidiAct::Command(UiCommand::SaveMidiSurface(next)));
            }
        });
        inspector_row(theme, ui, "Col span", |ui| {
            let mut col_span = control.col_span.max(1);
            let max_col_span = if board_has_row_span { 1 } else { 4 };
            if ui
                .number_input(&mut col_span, 1..=max_col_span)
                .small()
                .w(76)
                .aria_label("Column span")
                .tooltip("Columns spanned (e.g. 3 for a horizontal crossfader)")
                .changed()
                && rect_free(
                    surface,
                    control.col,
                    control.row,
                    col_span,
                    control.row_span,
                    Some(&control.id),
                )
            {
                let mut next = control.clone();
                next.col_span = col_span;
                save(acts, next);
            }
        });
        inspector_row(theme, ui, "Row span", |ui| {
            let mut row_span = control.row_span.max(1);
            let max_row_span = if board_has_col_span { 1 } else { 4 };
            if ui
                .number_input(&mut row_span, 1..=max_row_span)
                .small()
                .w(76)
                .aria_label("Row span")
                .tooltip("Rows spanned (e.g. 3 for a tall fader beside stacked buttons)")
                .changed()
                && rect_free(
                    surface,
                    control.col,
                    control.row,
                    control.col_span,
                    row_span,
                    Some(&control.id),
                )
            {
                let mut next = control.clone();
                next.row_span = row_span;
                save(acts, next);
            }
        });
        ui.row().w_fill().gap(6).children(|ui| {
            if ui
                .button("Duplicate")
                .icon(IconName::Copy)
                .small()
                .outline()
                .aria_label("Duplicate control")
                .clicked()
                && let Some((next, dup_id)) = duplicate_control(surface, &control.id)
            {
                acts.push(MidiAct::Command(UiCommand::SaveMidiSurface(next)));
                acts.push(MidiAct::SelectControl(Some(dup_id)));
            }
            if ui
                .button("Delete")
                .icon(IconName::Trash)
                .small()
                .danger()
                .aria_label("Delete control")
                .clicked()
            {
                let next = delete_control(surface, &control.id);
                acts.push(MidiAct::Command(UiCommand::SaveMidiSurface(next)));
                acts.push(MidiAct::SelectControl(None));
            }
        });
    });
}

// Setup page -----------------------------------------------------------------------------------

/// A lowercase slug from `name`, unique among existing surfaces.
fn unique_surface_id(state: &UiState, name: &str) -> String {
    let mut base: String = name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    while base.contains("--") {
        base = base.replace("--", "-");
    }
    let base = base.trim_matches('-').to_owned();
    let base = if base.is_empty() {
        "controller".to_owned()
    } else {
        base
    };
    let mut id = base.clone();
    let mut n = 2;
    while state.midi.surfaces.iter().any(|s| s.id == id) {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

/// A generic strip layout from the builder form.
pub(crate) fn build_surface(id: String, name: String, b: &SurfaceBuilder) -> MidiSurface {
    let mut controls = Vec::new();
    for i in 0..b.strips {
        let n = i + 1;
        let mut row = 0;
        let mut push = |control_id: String, control_kind: MidiControlKind, at_row: u8| {
            controls.push(MidiControl {
                id: control_id,
                label: None,
                kind: control_kind,
                col: i,
                row: at_row,
                row_span: 1,
                col_span: 1,
                matcher: None,
                confirmed: false,
                input: MidiInputMode::Absolute,
                feedback: None,
            });
        };
        if b.knobs {
            push(format!("knob-{n}"), MidiControlKind::Knob, row);
            row += 1;
        }
        for k in 0..b.buttons {
            let button_id = if b.buttons == 1 {
                format!("button-{n}")
            } else {
                format!("button-{n}{}", char::from(b'a' + k))
            };
            push(button_id, MidiControlKind::Button, row);
            row += 1;
        }
        if b.faders {
            push(format!("fader-{n}"), MidiControlKind::Fader, row);
        }
    }
    MidiSurface {
        id,
        name,
        port_match: None,
        device: None,
        shift: None,
        controls,
    }
}

/// Name of the controller most likely being set up: the last active port, else the first
/// enabled one.
fn active_port_name(state: &UiState) -> Option<String> {
    state
        .midi
        .last_input
        .as_ref()
        .map(|i| i.port_name.clone())
        .or_else(|| {
            state
                .midi
                .ports
                .iter()
                .find(|p| p.enabled)
                .map(|p| p.name.clone())
        })
}

/// Saves a new surface, selects it, and opens the interactive layout editor.
fn create_and_edit(state: &UiState, mut surface: MidiSurface, acts: &mut Vec<MidiAct>) {
    surface.id = unique_surface_id(state, &surface.name);
    let id = surface.id.clone();
    acts.push(MidiAct::Command(UiCommand::SaveMidiSurface(surface)));
    acts.push(MidiAct::SelectSurface(id));
    acts.push(MidiAct::SetEditingLayout(true));
}

fn create_and_walk(state: &UiState, mut surface: MidiSurface, acts: &mut Vec<MidiAct>) {
    surface.id = unique_surface_id(state, &surface.name);
    let first = walk_start(&surface);
    acts.push(MidiAct::Command(UiCommand::SaveMidiSurface(
        surface.clone(),
    )));
    acts.push(MidiAct::SelectSurface(surface.id.clone()));
    if let Some(first) = first {
        start_walk(&surface, &first, false, acts);
    }
}

#[expect(clippy::too_many_lines, reason = "three setup cards")]
fn render_setup(state: &UiState, theme: &Theme, acts: &mut Vec<MidiAct>, ui: &mut Ui<'_>) {
    let any_enabled = state.midi.ports.iter().any(|p| p.enabled);
    ui.scroll().w_fill().h_fill().children(|ui| {
        ui.column().w_fill().p(28).gap(18).children(|ui| {
            ui.row().w_fill().items_center().gap(10).children(|ui| {
                ui.column().w_fill().gap(4).children(|ui| {
                    ui.text("Set up a controller")
                        .text_size(18)
                        .font_semibold()
                        .text_color(theme.foreground);
                    ui.text(
                        "Klang draws your controller, then you teach it each control by moving \
                         it. After that, assigning is just clicking.",
                    )
                    .text_size(12)
                    .text_color(theme.muted_foreground);
                });
                if !state.midi.surfaces.is_empty()
                    && ui.button("Cancel").small().outline().clicked()
                {
                    acts.push(MidiAct::SetCreating(false));
                }
            });
            if !any_enabled {
                ui.row()
                    .w_fill()
                    .px(12)
                    .py(10)
                    .gap(8)
                    .items_center()
                    .rounded(8)
                    .bg(theme.warning.alpha(0.12))
                    .border(1, theme.warning.alpha(0.5))
                    .children(|ui| {
                        ui.icon(IconName::Usb).size(14).text_color(theme.warning);
                        ui.text(
                            "Turn on your controller under Devices first, so Klang can hear it.",
                        )
                        .text_size(12)
                        .text_color(theme.foreground);
                    });
            }
            ui.flow().w_fill().gap(14).items_start().children(|ui| {
                setup_card(theme, ui, "1", "Pick your controller", |ui| {
                    ui.text("Start from a drawing of a known controller. Walking the board confirms every control.")
                        .text_size(11)
                        .text_color(theme.muted_foreground);
                    for t in &state.midi.surface_templates {
                        let detected = t.surface.port_match.as_deref().is_some_and(|g| {
                            state
                                .midi
                                .ports
                                .iter()
                                .any(|p| klang_protocol::port_glob_matches(g, &p.name))
                        });
                        ui.key(("midi-template", &t.id), |ui| {
                            ui.row()
                                .w_fill()
                                .px(10)
                                .py(8)
                                .gap(8)
                                .items_center()
                                .rounded(7)
                                .border(1, if detected { theme.success.alpha(0.6) } else { theme.border })
                                .children(|ui| {
                                    ui.column().w_fill().min_w(0).gap(1).children(|ui| {
                                        ui.row().gap(6).items_center().children(|ui| {
                                            ui.text(&t.name)
                                                .text_size(12)
                                                .truncate()
                                                .text_color(theme.foreground);
                                            if detected {
                                                ui.text("Plugged in")
                                                    .text_size(9)
                                                    .font_semibold()
                                                    .text_color(theme.success);
                                            }
                                        });
                                        ui.text(&t.description)
                                            .text_size(10)
                                            .truncate()
                                            .text_color(theme.muted_foreground);
                                    });
                                    if ui
                                        .button("Use")
                                        .small()
                                        .variant(if detected { ButtonVariant::Primary } else { ButtonVariant::Outline })
                                        .aria_label(format!("Use the {} template", t.name))
                                        .clicked()
                                    {
                                        create_and_walk(state, t.surface.clone(), acts);
                                    }
                                });
                        });
                    }
                });
                setup_card(theme, ui, "2", "Build my own", |ui| {
                    ui.text(
                        "Pick a quick form factor or build repeating channel strips, then \
                         customize controls directly on the board.",
                    )
                    .text_size(11)
                    .text_color(theme.muted_foreground);
                    ui.text("Quick presets")
                        .text_size(10)
                        .font_semibold()
                        .text_color(theme.muted_foreground);
                    ui.flow().w_fill().gap(6).children(|ui| {
                        for preset in FormFactorPreset::ALL {
                            if ui
                                .button(preset.label())
                                .small()
                                .outline()
                                .aria_label(format!("Create {} board", preset.label()))
                                .clicked()
                            {
                                let name = active_port_name(state)
                                    .unwrap_or_else(|| preset.default_name().to_owned());
                                create_and_edit(
                                    state,
                                    build_preset_surface(String::new(), name, preset),
                                    acts,
                                );
                            }
                        }
                    });
                    ui.separator();
                    let mut b = state.midi_ui.builder.clone();
                    let mut changed = false;
                    builder_field(theme, ui, "Strips", |ui| {
                        changed |= ui
                            .number_input(&mut b.strips, 1..=24)
                            .small()
                            .w(84)
                            .aria_label("Number of strips")
                            .changed();
                    });
                    builder_field(theme, ui, "Knob on top", |ui| {
                        changed |= ui.switch(&mut b.knobs, "").aria_label("Knob on top").changed();
                    });
                    builder_field(theme, ui, "Buttons", |ui| {
                        changed |= ui
                            .number_input(&mut b.buttons, 0..=4)
                            .small()
                            .w(84)
                            .aria_label("Buttons per strip")
                            .changed();
                    });
                    builder_field(theme, ui, "Fader at the bottom", |ui| {
                        changed |= ui.switch(&mut b.faders, "").aria_label("Fader at the bottom").changed();
                    });
                    if changed {
                        acts.push(MidiAct::UpdateBuilder(b.clone()));
                    }
                    strip_preview(theme, &b, ui);
                    let empty = !b.knobs && !b.faders && b.buttons == 0;
                    if ui
                        .button("Create and walk the board")
                        .icon(IconName::Play)
                        .small()
                        .primary()
                        .disabled(empty)
                        .clicked()
                    {
                        let name = active_port_name(state).unwrap_or_else(|| "My controller".to_owned());
                        create_and_walk(state, build_surface(String::new(), name, &b), acts);
                    }
                });
                setup_card(theme, ui, "3", "Just wiggle everything", |ui| {
                    ui.text(
                        "No drawing needed. Move every fader, knob, and button once, in any \
                         order. Klang works out what each one is (fader, button, endless \
                         encoder…) and arranges them into strips as they arrive.",
                    )
                    .text_size(11)
                    .text_color(theme.muted_foreground);
                    if ui
                        .button("Start discovering")
                        .icon(IconName::Shuffle)
                        .small()
                        .primary()
                        .disabled(!any_enabled)
                        .clicked()
                    {
                        let name = active_port_name(state).unwrap_or_else(|| "My controller".to_owned());
                        let mut surface = build_surface(String::new(), name, &SurfaceBuilder {
                            strips: 0,
                            ..SurfaceBuilder::default()
                        });
                        surface.id = unique_surface_id(state, &surface.name);
                        acts.push(MidiAct::Command(UiCommand::SaveMidiSurface(surface.clone())));
                        acts.push(MidiAct::SelectSurface(surface.id.clone()));
                        acts.push(MidiAct::Command(UiCommand::StartMidiCapture {
                            surface_id: surface.id,
                            control_id: None,
                        }));
                    }
                });
            });
        });
    });
}

fn setup_card(
    theme: &Theme,
    ui: &mut Ui<'_>,
    step: &str,
    title: &str,
    body: impl FnOnce(&mut Ui<'_>),
) {
    ui.column()
        .w(300)
        .p(16)
        .gap(10)
        .bg(theme.surface)
        .border(1, theme.border)
        .rounded(10)
        .children(|ui| {
            ui.row().items_center().gap(8).children(|ui| {
                ui.row()
                    .w(22)
                    .h(22)
                    .rounded(11)
                    .bg(theme.accent.alpha(0.18))
                    .center()
                    .children(|ui| {
                        ui.text(step)
                            .text_size(11)
                            .font_semibold()
                            .text_color(theme.accent);
                    });
                ui.text(title)
                    .text_size(13)
                    .font_semibold()
                    .text_color(theme.foreground);
            });
            body(ui);
        });
}

/// Tiny drawing of one strip from the builder form.
fn strip_preview(theme: &Theme, spec: &SurfaceBuilder, ui: &mut Ui<'_>) {
    let strips = spec.strips.min(12);
    ui.canvas(268, 70)
        .aria_role(Role::Image)
        .aria_label("Strip layout preview")
        .paint(|p| {
            let (width, height) = p.size();
            p.rounded(
                Rect::new(0.0, 0.0, width, height),
                6.0,
                theme.background.mix(theme.foreground, 0.04),
            );
            let col_w = (width - 12.0) / f32::from(strips.max(1));
            for i in 0..strips {
                let x = 6.0 + col_w * f32::from(i) + col_w / 2.0;
                let mut y = 6.0;
                if spec.knobs {
                    p.circle((x, y + 6.0), 5.0, 1.5, theme.muted_foreground);
                    y += 15.0;
                }
                for _ in 0..spec.buttons {
                    p.rounded(
                        Rect::new(x - 6.0, y, 12.0, 6.0),
                        2.0,
                        theme.muted_foreground,
                    );
                    y += 9.0;
                }
                if spec.faders {
                    let bottom = height - 6.0;
                    if bottom > y + 6.0 {
                        p.line((x, y + 2.0), (x, bottom), 2.0, theme.muted);
                        p.rounded(
                            Rect::new(x - 5.0, y + (bottom - y) * 0.3, 10.0, 6.0),
                            2.0,
                            theme.muted_foreground,
                        );
                    }
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builder_makes_strips_top_to_bottom() {
        let s = build_surface(
            "x".to_owned(),
            "X".to_owned(),
            &SurfaceBuilder {
                strips: 3,
                knobs: true,
                buttons: 2,
                faders: true,
            },
        );
        assert_eq!(s.controls.len(), 12);
        let fader = s.control("fader-3").unwrap();
        assert_eq!((fader.col, fader.row), (2, 3));
        assert!(s.control("button-1b").is_some());
        assert!(s.controls.iter().all(|c| c.matcher.is_none()));
    }

    #[test]
    fn surface_ids_are_unique_slugs() {
        let state = UiState::demo_console();
        assert_eq!(
            unique_surface_id(&state, "SZ-MiniControl"),
            "sz-minicontrol-2"
        );
        assert_eq!(
            unique_surface_id(&state, "nanoKONTROL2 MIDI 1"),
            "nanokontrol2-midi-1"
        );
        assert_eq!(unique_surface_id(&state, "!!!"), "controller");
    }

    #[test]
    fn gain_norm_inverts_the_taper() {
        assert!((gain_norm(MidiTaper::Linear, -60.0, 0.0, -30.0) - 0.5).abs() < 1e-6);
        assert!(gain_norm(MidiTaper::AudioDb, -60.0, 6.0, 6.0) > 0.99);
        assert!(gain_norm(MidiTaper::AudioDb, -60.0, 6.0, -80.0) < 0.01);
    }
}
