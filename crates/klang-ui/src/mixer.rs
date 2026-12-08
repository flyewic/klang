//! Mixer Console view: virtual strips, hardware inputs/outputs, and docked DSP/EQ/FFT drawer.

use cpui::{Sizing, Theme, Ui};
use klang_protocol::{
    Decibels, DspEffectParams, MeterRecord, NodeInfo, NodeKind, VirtualNodeInfo, VirtualNodeKind,
};

use crate::state::{StripDensity, UiCommand, UiState};
use crate::theme::strip_accent;
use crate::widgets::{
    GainReduction, PillTone, eq_fft_canvas, format_gain, pill, stereo_meter, vertical_fader,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StripSelection {
    Selected,
    Unselected,
}

/// Renders the Mixer Console workspace and optional docked DSP drawer.
pub(crate) fn view_mixer(state: &mut UiState, ui: &mut Ui<'_>) {
    let theme = ui.theme();
    let strip_w = state.density.strip_width();
    let gr = match state.density {
        StripDensity::Broadcast => GainReduction::Shown,
        StripDensity::Compact | StripDensity::Standard => GainReduction::Hidden,
    };

    let mut commands = Vec::new();
    let mut select_for_dsp: Option<String> = None;
    let mut create_kind: Option<VirtualNodeKind> = None;
    let mut close_drawer = false;

    let has_inputs = state
        .nodes
        .iter()
        .any(|n| !n.klang_managed && n.kind == NodeKind::Source);
    let has_outputs = state
        .nodes
        .iter()
        .any(|n| !n.klang_managed && n.kind == NodeKind::Sink);

    ui.row().fill().bg(theme.background).children(|ui| {
        ui.scroll()
            .flex_row()
            .w_fill()
            .h_fill()
            .min_w(0)
            .overflow_hidden()
            .p(8)
            .gap(8)
            .children(|ui| {
                render_virtual_group(
                    state,
                    &state.virtual_nodes,
                    strip_w,
                    gr,
                    &theme,
                    &mut commands,
                    &mut select_for_dsp,
                    &mut create_kind,
                    ui,
                );
                if has_inputs {
                    render_hw_group(
                        "INPUTS",
                        "Input",
                        NodeKind::Source,
                        state,
                        strip_w,
                        gr,
                        &theme,
                        &mut commands,
                        ui,
                    );
                }
                if has_outputs {
                    render_hw_group(
                        "OUTPUTS",
                        "Output",
                        NodeKind::Sink,
                        state,
                        strip_w,
                        gr,
                        &theme,
                        &mut commands,
                        ui,
                    );
                }
            });

        if state.dsp_drawer_open
            && let Some(selected) = state.selected_virtual()
        {
            render_dsp_drawer(
                selected,
                &state.fft_bins,
                state.sample_rate_hz,
                &theme,
                &mut commands,
                &mut close_drawer,
                ui,
            );
        }
    });

    if close_drawer {
        state.close_dsp_drawer();
    }
    if let Some(id) = select_for_dsp {
        state.select_virtual_for_dsp(&id);
    }
    apply_mixer_commands(state, create_kind, commands);
}

fn apply_mixer_commands(
    state: &mut UiState,
    create_kind: Option<VirtualNodeKind>,
    mut commands: Vec<UiCommand>,
) {
    if let Some(kind) = create_kind {
        let prefix = match kind {
            VirtualNodeKind::Sink => "sink",
            VirtualNodeKind::Source => "source",
        };
        let id = state.next_unique_virtual_id(prefix);
        let label = id.replace('-', " ");
        commands.push(UiCommand::CreateVirtual { id, label, kind });
    }
    for cmd in commands {
        if let UiCommand::SetGain {
            ref target,
            gain_db,
        } = cmd
            && let Ok(db) = Decibels::new(gain_db)
        {
            if let Some(v) = state.virtual_nodes.iter_mut().find(|n| n.id == *target) {
                v.gain_db = db;
            } else if let Ok(raw) = target.parse::<u32>()
                && let Some(n) = state.nodes.iter_mut().find(|n| n.id.0 == raw)
            {
                n.gain_db = db;
            }
        }
        state.push_command(cmd);
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "group renderer forwards strip layout params"
)]
fn render_virtual_group(
    state: &UiState,
    virtuals: &[VirtualNodeInfo],
    strip_w: f32,
    gr: GainReduction,
    theme: &Theme,
    commands: &mut Vec<UiCommand>,
    select_for_dsp: &mut Option<String>,
    create_kind: &mut Option<VirtualNodeKind>,
    ui: &mut Ui<'_>,
) {
    render_strip_group("VIRTUAL", theme, ui, |ui| {
        for v in virtuals {
            let meter = v.node_id.and_then(|id| state.meters.get(&id).copied());
            let sel = if state.selected_virtual_id.as_deref() == Some(v.id.as_str()) {
                StripSelection::Selected
            } else {
                StripSelection::Unselected
            };
            render_virtual_strip(
                v,
                meter,
                sel,
                strip_w,
                gr,
                theme,
                commands,
                select_for_dsp,
                ui,
            );
        }
        render_add_strip_card(theme, create_kind, ui);
    });
}

fn render_add_strip_card(
    theme: &Theme,
    create_kind: &mut Option<VirtualNodeKind>,
    ui: &mut Ui<'_>,
) {
    ui.column()
        .w(88)
        .h_fill()
        .p(8)
        .gap(6)
        .bg(theme.surface)
        .rounded(6)
        .border(1, theme.border)
        .children(|ui| {
            ui.text("Add Strip")
                .text_size(11)
                .text_color(theme.muted_foreground);
            if pill(
                ui,
                "+ Sink",
                "Add virtual sink",
                PillTone::Accent,
                Sizing::FILL,
            ) {
                *create_kind = Some(VirtualNodeKind::Sink);
            }
            if pill(
                ui,
                "+ Source",
                "Add virtual source",
                PillTone::Neutral,
                Sizing::FILL,
            ) {
                *create_kind = Some(VirtualNodeKind::Source);
            }
        });
}

#[expect(
    clippy::too_many_arguments,
    reason = "group renderer forwards strip layout params"
)]
fn render_hw_group(
    title: &str,
    subtitle: &str,
    kind: NodeKind,
    state: &UiState,
    strip_w: f32,
    gr: GainReduction,
    theme: &Theme,
    commands: &mut Vec<UiCommand>,
    ui: &mut Ui<'_>,
) {
    render_strip_group(title, theme, ui, |ui| {
        for node in state
            .nodes
            .iter()
            .filter(|n| !n.klang_managed && n.kind == kind)
        {
            let meter = state.meters.get(&node.id).copied();
            render_hardware_strip(node, subtitle, meter, strip_w, gr, theme, commands, ui);
        }
    });
}

fn render_strip_group(
    title: &str,
    theme: &Theme,
    ui: &mut Ui<'_>,
    content: impl FnOnce(&mut Ui<'_>),
) {
    ui.column().h_fill().gap(6).children(|ui| {
        ui.text(title)
            .text_size(10)
            .text_color(theme.muted_foreground);
        ui.row().h_fill().gap(6).children(content);
    });
}

fn render_virtual_strip_toggles(
    v: &VirtualNodeInfo,
    commands: &mut Vec<UiCommand>,
    ui: &mut Ui<'_>,
) {
    ui.row().w_fill().gap(4).children(|ui| {
        let mute_tone = if v.muted {
            PillTone::Danger
        } else {
            PillTone::Neutral
        };
        if pill(
            ui,
            "M",
            &format!("Mute {}", v.label),
            mute_tone,
            Sizing::FILL,
        ) {
            commands.push(UiCommand::ToggleMute {
                target: v.id.clone(),
            });
        }
        let solo_tone = if v.solo {
            PillTone::Warning
        } else {
            PillTone::Neutral
        };
        if pill(
            ui,
            "S",
            &format!("Solo {}", v.label),
            solo_tone,
            Sizing::FILL,
        ) {
            commands.push(UiCommand::ToggleSolo {
                target: v.id.clone(),
            });
        }
        let mono_tone = if v.mono {
            PillTone::Accent
        } else {
            PillTone::Neutral
        };
        if pill(
            ui,
            "1",
            &format!("Mono {}", v.label),
            mono_tone,
            Sizing::FILL,
        ) {
            commands.push(UiCommand::ToggleMono {
                target: v.id.clone(),
            });
        }
    });
}

#[expect(
    clippy::too_many_arguments,
    reason = "strip renderer takes display fields and command sinks"
)]
fn render_virtual_strip(
    v: &VirtualNodeInfo,
    meter: Option<MeterRecord>,
    selection: StripSelection,
    width: f32,
    gr: GainReduction,
    theme: &Theme,
    commands: &mut Vec<UiCommand>,
    select_for_dsp: &mut Option<String>,
    ui: &mut Ui<'_>,
) {
    let accent = strip_accent(v.color.as_deref());
    let selected = selection == StripSelection::Selected;
    let border = if selected { accent } else { theme.border };
    let kind_sub = match v.kind {
        VirtualNodeKind::Sink => "Virtual Sink",
        VirtualNodeKind::Source => "Virtual Source",
    };

    ui.column()
        .w(width)
        .h_fill()
        .p(8)
        .gap(6)
        .bg(theme.surface)
        .rounded(6)
        .border(1, border)
        .children(|ui| {
            let _bar = ui.canvas(Sizing::FILL, 3).paint(|p| {
                let (w, h) = p.size();
                p.rounded(cpui::Rect::new(0.0, 0.0, w, h), 1.5, accent);
            });

            ui.text(&v.label).text_size(12).text_color(theme.foreground);
            ui.text(kind_sub)
                .text_size(10)
                .text_color(theme.muted_foreground);

            ui.row().h_fill().gap(8).children(|ui| {
                let aria = format!("{} gain", v.label);
                if let Some(new_db) =
                    vertical_fader(ui, &aria, v.gain_db.get(), accent, Sizing::FILL)
                {
                    commands.push(UiCommand::SetGain {
                        target: v.id.clone(),
                        gain_db: new_db,
                    });
                }
                stereo_meter(ui, meter, Sizing::FILL, gr);
            });

            let db_text = format!("{} dB", format_gain(v.gain_db.get()));
            ui.text(&db_text)
                .text_size(11)
                .text_color(theme.secondary_foreground);

            render_virtual_strip_toggles(v, commands, ui);

            let fx_label = if v.dsp_chain.is_empty() {
                "FX".to_owned()
            } else {
                format!("FX ({})", v.dsp_chain.len())
            };
            let fx_tone = if selected {
                PillTone::Accent
            } else {
                PillTone::Neutral
            };
            if pill(
                ui,
                &fx_label,
                &format!("Open DSP for {}", v.label),
                fx_tone,
                Sizing::FILL,
            ) {
                *select_for_dsp = Some(v.id.clone());
            }
        });
}

#[expect(
    clippy::too_many_arguments,
    reason = "hardware strip renderer takes display metadata and command sink"
)]
fn render_hardware_strip(
    node: &NodeInfo,
    subtitle: &str,
    meter: Option<MeterRecord>,
    width: f32,
    gr: GainReduction,
    theme: &Theme,
    commands: &mut Vec<UiCommand>,
    ui: &mut Ui<'_>,
) {
    let target = node.id.0.to_string();
    let gain_db = node.gain_db.get();
    ui.column()
        .w(width)
        .h_fill()
        .p(8)
        .gap(6)
        .bg(theme.surface)
        .rounded(6)
        .border(1, theme.border)
        .children(|ui| {
            // Matching 3 px top bar keeps title, fader, and dB readout pixel-aligned with virtual strips.
            let _bar = ui.canvas(Sizing::FILL, 3).paint(|p| {
                let (w, h) = p.size();
                p.rounded(cpui::Rect::new(0.0, 0.0, w, h), 1.5, theme.border_strong);
            });

            ui.text(&node.label)
                .text_size(12)
                .text_color(theme.foreground);
            ui.text(subtitle)
                .text_size(10)
                .text_color(theme.muted_foreground);

            ui.row().h_fill().gap(8).children(|ui| {
                let aria = format!("{} gain", node.label);
                if let Some(new_db) = vertical_fader(ui, &aria, gain_db, theme.accent, Sizing::FILL)
                {
                    commands.push(UiCommand::SetGain {
                        target: target.clone(),
                        gain_db: new_db,
                    });
                }
                stereo_meter(ui, meter, Sizing::FILL, gr);
            });

            let db_text = format!("{} dB", format_gain(gain_db));
            ui.text(&db_text)
                .text_size(11)
                .text_color(theme.secondary_foreground);

            let mute_tone = if node.muted {
                PillTone::Danger
            } else {
                PillTone::Neutral
            };
            if pill(
                ui,
                "M",
                &format!("Mute {}", node.label),
                mute_tone,
                Sizing::FILL,
            ) {
                commands.push(UiCommand::ToggleMute { target });
            }
            let _hw_pad = ui.canvas(Sizing::FILL, 22).paint(|p| {
                let (w, h) = p.size();
                let font = cpui::Font::ui(10.0);
                let tw = p.measure(font, "HW");
                p.text(
                    font,
                    (((w - tw) / 2.0).max(2.0), (h - 12.0) / 2.0),
                    "HW",
                    theme.muted_foreground,
                );
            });
        });
}

fn render_dsp_drawer(
    node: &VirtualNodeInfo,
    fft_bins: &[f32],
    sample_rate_hz: u32,
    theme: &Theme,
    commands: &mut Vec<UiCommand>,
    close_drawer: &mut bool,
    ui: &mut Ui<'_>,
) {
    let (preamp_db, eq_bands) = active_eq_params(node);

    ui.column()
        .w(340)
        .h_fill()
        .p(12)
        .gap(10)
        .bg(theme.surface)
        .border(1, theme.border_strong)
        .children(|ui| {
            ui.row().w_fill().gap(8).children(|ui| {
                ui.text(format!("DSP · {}", node.label))
                    .text_size(13)
                    .text_color(theme.foreground);
                ui.spacer();
                if pill(ui, "Close", "Close DSP drawer", PillTone::Neutral, 54) {
                    *close_drawer = true;
                }
            });

            eq_fft_canvas(ui, preamp_db, eq_bands, fft_bins, sample_rate_hz);
            render_add_effect_bar(&node.id, commands, ui);
            render_slot_list(node, theme, commands, ui);
        });
}

fn active_eq_params(node: &VirtualNodeInfo) -> (f32, &[klang_protocol::EqBand]) {
    node.dsp_chain
        .iter()
        .find_map(|slot| match &slot.effect {
            DspEffectParams::ParametricEq { preamp_db, bands } if !slot.bypassed => {
                Some((preamp_db.get(), bands.as_slice()))
            }
            DspEffectParams::ParametricEq { .. }
            | DspEffectParams::NoiseSuppression { .. }
            | DspEffectParams::NoiseGate { .. }
            | DspEffectParams::Compressor { .. }
            | DspEffectParams::Limiter { .. }
            | DspEffectParams::DeEsser { .. }
            | DspEffectParams::External { .. } => None,
        })
        .unwrap_or((0.0, &[]))
}

fn render_add_effect_bar(target: &str, commands: &mut Vec<UiCommand>, ui: &mut Ui<'_>) {
    ui.row().w_fill().gap(4).children(|ui| {
        if pill(
            ui,
            "+ EQ",
            "Add Parametric EQ",
            PillTone::Accent,
            Sizing::FILL,
        ) {
            commands.push(UiCommand::AddEffect {
                target: target.to_owned(),
                effect: DspEffectParams::ParametricEq {
                    preamp_db: Decibels::ZERO,
                    bands: Vec::new(),
                },
            });
        }
        if pill(
            ui,
            "+ Comp",
            "Add Compressor",
            PillTone::Neutral,
            Sizing::FILL,
        ) {
            commands.push(UiCommand::AddEffect {
                target: target.to_owned(),
                effect: DspEffectParams::Compressor {
                    threshold_db: Decibels::new(-18.0).unwrap_or(Decibels::ZERO),
                    ratio: 4.0,
                    knee_db: 6.0,
                    attack_ms: 10.0,
                    release_ms: 100.0,
                    makeup_db: Decibels::ZERO,
                },
            });
        }
        if pill(ui, "+ Lim", "Add Limiter", PillTone::Neutral, Sizing::FILL) {
            commands.push(UiCommand::AddEffect {
                target: target.to_owned(),
                effect: DspEffectParams::Limiter {
                    ceiling_db: Decibels::new(-1.0).unwrap_or(Decibels::ZERO),
                    release_ms: 50.0,
                },
            });
        }
        if pill(
            ui,
            "+ Gate",
            "Add Noise Gate",
            PillTone::Neutral,
            Sizing::FILL,
        ) {
            commands.push(UiCommand::AddEffect {
                target: target.to_owned(),
                effect: DspEffectParams::NoiseGate {
                    threshold_db: Decibels::new(-40.0).unwrap_or(Decibels::ZERO),
                    ratio: 6.0,
                    attack_ms: 2.0,
                    hold_ms: 40.0,
                    release_ms: 120.0,
                },
            });
        }
    });
    ui.row().w_fill().gap(4).children(|ui| {
        if pill(
            ui,
            "+ Denoise",
            "Add Noise Suppression",
            PillTone::Neutral,
            Sizing::FILL,
        ) {
            commands.push(UiCommand::AddEffect {
                target: target.to_owned(),
                effect: DspEffectParams::NoiseSuppression {
                    vad_threshold: 0.5,
                    mix: 1.0,
                },
            });
        }
        if pill(
            ui,
            "+ De-Ess",
            "Add De-Esser",
            PillTone::Neutral,
            Sizing::FILL,
        ) {
            commands.push(UiCommand::AddEffect {
                target: target.to_owned(),
                effect: DspEffectParams::DeEsser {
                    freq_hz: 6500.0,
                    threshold_db: Decibels::new(-24.0).unwrap_or(Decibels::ZERO),
                    ratio: 4.0,
                    max_reduction_db: 9.0,
                },
            });
        }
    });
}

fn render_slot_list(
    node: &VirtualNodeInfo,
    theme: &Theme,
    commands: &mut Vec<UiCommand>,
    ui: &mut Ui<'_>,
) {
    ui.scroll().w_fill().h_fill().gap(6).children(|ui| {
        if node.dsp_chain.is_empty() {
            ui.text("No effects in chain. Add an effect above.")
                .text_size(11)
                .text_color(theme.muted_foreground);
        }
        for slot in &node.dsp_chain {
            let title = effect_title(&slot.effect);
            ui.row()
                .w_fill()
                .p(8)
                .gap(6)
                .bg(theme.muted)
                .rounded(5)
                .children(|ui| {
                    ui.column().w_fill().gap(2).children(|ui| {
                        ui.text(title).text_size(12).text_color(theme.foreground);
                        ui.text(&slot.slot_id)
                            .text_size(10)
                            .text_color(theme.muted_foreground);
                    });
                    let bypass_tone = if slot.bypassed {
                        PillTone::Warning
                    } else {
                        PillTone::Accent
                    };
                    if pill(
                        ui,
                        if slot.bypassed { "Bypassed" } else { "On" },
                        &format!("Toggle bypass for {}", slot.slot_id),
                        bypass_tone,
                        62,
                    ) {
                        commands.push(UiCommand::ToggleEffectBypass {
                            target: node.id.clone(),
                            slot_id: slot.slot_id.clone(),
                        });
                    }
                    if pill(
                        ui,
                        "×",
                        &format!("Remove {}", slot.slot_id),
                        PillTone::Danger,
                        26,
                    ) {
                        commands.push(UiCommand::RemoveEffect {
                            target: node.id.clone(),
                            slot_id: slot.slot_id.clone(),
                        });
                    }
                });
        }
    });
}

const fn effect_title(effect: &DspEffectParams) -> &'static str {
    match effect {
        DspEffectParams::ParametricEq { .. } => "Parametric EQ",
        DspEffectParams::NoiseSuppression { .. } => "Noise Suppression",
        DspEffectParams::NoiseGate { .. } => "Noise Gate",
        DspEffectParams::Compressor { .. } => "Compressor",
        DspEffectParams::Limiter { .. } => "Limiter",
        DspEffectParams::DeEsser { .. } => "De-Esser",
        DspEffectParams::External { .. } => "External Plugin",
    }
}
