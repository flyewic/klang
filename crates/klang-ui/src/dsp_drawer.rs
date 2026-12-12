//! Docked effects drawer: chain tabs with bypass dots, an interactive Parametric EQ canvas
//! (response curve over the live FFT with draggable band nodes), a compact band-control row,
//! and per-effect editors with static transfer curves for the dynamics processors.

use cpui::accesskit::Role;
use cpui::{
    Color, FileDialog, FillRule, Font, IconName, Painter, Path, Rect, Sizing, StrokeStyle, Theme,
    Ui,
};
use klang_dsp::{BiquadCoeffs, BiquadKind};
use std::collections::BTreeMap;

use klang_protocol::{
    Decibels, DspEffectParams, DspPluginParamInfo, DspSlot, EqBand, EqFilterKind,
};

use crate::mixer::MixerAction;
use crate::plugins::{
    ParamFetchOutcome, ParamStatusPadding, format_chip, format_param_value, group_by_vendor,
    render_param_fetch_status,
};
use crate::state::{Fetch, FxTarget, PluginKey, UiCommand, UiState, format_label};
use crate::transfer::{ChainEdit, TransferCommand, autoeq_file_name};
use crate::widgets::{PillTone, idx_f32, pill, round_tenth};

/// Lowest and highest frequency on the EQ canvas.
const F_MIN: f32 = 20.0;
const F_MAX: f32 = 20_000.0;
/// Gain shown at the top / bottom edge of the EQ canvas (minus [`EQ_PAD`]).
const EQ_RANGE_DB: f32 = 15.0;
/// Vertical padding inside the EQ canvas.
const EQ_PAD: f32 = 10.0;
/// Number of points sampled along the response curve.
const CURVE_POINTS: u16 = 160;

/// Maps a frequency to `0..1` across the logarithmic axis.
pub(crate) fn freq_to_x(freq_hz: f32) -> f32 {
    ((freq_hz.max(F_MIN) / F_MIN).ln() / (F_MAX / F_MIN).ln()).clamp(0.0, 1.0)
}

/// Inverse of [`freq_to_x`], rounded to whole hertz.
pub(crate) fn x_to_freq(x: f32) -> f32 {
    (F_MIN * (F_MAX / F_MIN).powf(x.clamp(0.0, 1.0))).round()
}

fn gain_to_y(gain_db: f32, h: f32) -> f32 {
    let half = h / 2.0;
    half - gain_db.clamp(-EQ_RANGE_DB - 1.0, EQ_RANGE_DB + 1.0) * (half - EQ_PAD) / EQ_RANGE_DB
}

fn y_to_gain(y: f32, h: f32) -> f32 {
    let half = h / 2.0;
    let db = (half - y) * EQ_RANGE_DB / (half - EQ_PAD).max(1.0);
    round_tenth(db.clamp(-EQ_RANGE_DB, EQ_RANGE_DB))
}

const fn has_gain(kind: EqFilterKind) -> bool {
    matches!(
        kind,
        EqFilterKind::Peaking | EqFilterKind::LowShelf | EqFilterKind::HighShelf
    )
}

fn db(v: f32) -> Decibels {
    Decibels::new(v).unwrap_or(Decibels::ZERO)
}

/// Combined magnitude response of the enabled `bands` at `freq_hz`, excluding the preamp.
fn response_db(coeffs: &[BiquadCoeffs], freq_hz: f32, sr: f32) -> f32 {
    coeffs.iter().map(|c| c.magnitude_db(freq_hz, sr)).sum()
}

fn design(bands: &[EqBand], sr: f32) -> Vec<BiquadCoeffs> {
    bands
        .iter()
        .filter(|b| b.enabled)
        .map(|b| {
            let kind = match b.kind {
                EqFilterKind::Peaking => BiquadKind::Peaking,
                EqFilterKind::LowShelf => BiquadKind::LowShelf,
                EqFilterKind::HighShelf => BiquadKind::HighShelf,
                EqFilterKind::LowPass => BiquadKind::LowPass,
                EqFilterKind::HighPass => BiquadKind::HighPass,
                EqFilterKind::BandPass => BiquadKind::BandPass,
                EqFilterKind::Notch => BiquadKind::Notch,
            };
            BiquadCoeffs::design(kind, sr, b.freq_hz, b.q, b.gain_db.get())
        })
        .collect()
}

/// Everything the drawer's sub-renderers need about the effect being edited.
struct Editing<'s> {
    target: &'s str,
    slot: &'s DspSlot,
}

impl Editing<'_> {
    fn update(&self, effect: DspEffectParams) -> MixerAction {
        MixerAction::Command(UiCommand::UpdateEffect {
            target: self.target.to_owned(),
            slot_id: self.slot.slot_id.clone(),
            effect,
        })
    }
}

/// Renders the docked effects drawer for `node`.
pub(crate) fn render_dsp_drawer(
    state: &UiState,
    node: &FxTarget<'_>,
    theme: &Theme,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    let slots = node.dsp_chain;
    let current = slots.get(state.selected_dsp_slot);

    // Docked it keeps a fixed height under the graph; floating it fills its panel.
    let (height, min_h, pad): (Sizing, f32, f32) = if state.patchbay.fx_floating {
        (Sizing::FILL, 0.0, 0.0)
    } else {
        (320.0.into(), 220.0, 6.0)
    };
    ui.column()
        .w_fill()
        .h(height)
        .min_h(min_h)
        .px(pad)
        .pb(pad)
        .children(|ui| {
            ui.column()
                .fill()
                .bg(theme.background.mix(theme.surface, 0.6))
                .rounded(8)
                .children(|ui| {
                    render_toolbar(state, node, current, theme, actions, ui);
                    match current {
                        Some(slot) => {
                            let editing = Editing {
                                target: node.id,
                                slot,
                            };
                            if let DspEffectParams::ParametricEq { preamp_db, bands } = &slot.effect
                            {
                                ui.column().fill().px(14).pb(6).gap(2).children(|ui| {
                                    render_eq_canvas(state, &editing, preamp_db.get(), bands, theme, actions, ui);
                                    render_band_row(state, &editing, preamp_db.get(), bands, theme, actions, ui);
                                });
                            } else if let DspEffectParams::External { .. } = &slot.effect {
                                render_external_editor(state, &editing, theme, actions, ui);
                            } else {
                                render_effect_editor(
                                    state,
                                    &editing,
                                    theme,
                                    state.theme.signal.eq_curve,
                                    actions,
                                    ui,
                                );
                            }
                        }
                        None => {
                            ui.column().fill().center().children(|ui| {
                                ui.empty(format!("No effects on {}", node.label))
                                    .icon(IconName::Plus)
                                    .description(
                                        "Use + above to add a parametric EQ, gate, compressor, limiter, de-esser, noise suppression, or a CLAP / LV2 plugin.",
                                    );
                            });
                        }
                    }
                });
        });
}

fn render_toolbar(
    state: &UiState,
    node: &FxTarget<'_>,
    current: Option<&DspSlot>,
    theme: &Theme,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    ui.row()
        .w_fill()
        .h(40)
        .pl(14)
        .pr(8)
        .items_center()
        .gap(4)
        .children(|ui| {
            ui.text(node.label)
                .text_size(12)
                .font_semibold()
                .text_color(theme.foreground);
            ui.row().w(10).children(|_| {});
            render_chain_tabs(state, node, theme, actions, ui);
            render_add_effect(state, node.id, actions, ui);
            ui.spacer();
            render_transfer_menu(state, node, actions, ui);
            if let Some(slot) = current {
                render_slot_reorder(state, node, actions, ui);
                if ui
                    .button("Remove effect")
                    .icon(IconName::Trash)
                    .ghost()
                    .small()
                    .icon_only()
                    .tooltip("Remove this effect")
                    .clicked()
                {
                    actions.push(MixerAction::Command(UiCommand::RemoveEffect {
                        target: node.id.to_owned(),
                        slot_id: slot.slot_id.clone(),
                    }));
                }
            }
            let (label, icon) = if state.patchbay.fx_floating {
                ("Dock effects", IconName::PanelBottom)
            } else {
                ("Pop out effects", IconName::ExternalLink)
            };
            if ui
                .button(label)
                .icon(icon)
                .ghost()
                .small()
                .icon_only()
                .tooltip(label)
                .clicked()
            {
                actions.push(MixerAction::ToggleFxFloating);
            }
            // The floating panel has its own close button in its title bar.
            if !state.patchbay.fx_floating
                && ui
                    .button("Close effects")
                    .icon(IconName::Close)
                    .ghost()
                    .small()
                    .icon_only()
                    .tooltip("Close (Esc)")
                    .clicked()
            {
                actions.push(MixerAction::CloseEffects);
            }
        });
}

fn render_chain_tabs(
    state: &UiState,
    node: &FxTarget<'_>,
    theme: &Theme,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    for (idx, slot) in node.dsp_chain.iter().enumerate() {
        let selected = state.selected_dsp_slot == idx;
        ui.key(("slot", idx), |ui| {
            let tab_bg = if selected {
                theme.muted
            } else {
                theme.background.mix(theme.surface, 0.6)
            };
            ui.row()
                .h(26)
                .bg(tab_bg)
                .rounded(5)
                .items_center()
                .children(|ui| {
                    let active = !slot.bypassed;
                    let dot = if active {
                        theme.success
                    } else {
                        theme.border_strong
                    };
                    let title = effect_title(&slot.effect);
                    let bypass = ui
                        .canvas(20, 26)
                        .focusable()
                        .rounded(5)
                        .aria_role(Role::Button)
                        .aria_label(format!("Bypass {title}"))
                        .aria_value(if active { "active" } else { "bypassed" })
                        .paint(|p| {
                            let (w, h) = p.size();
                            p.rounded(Rect::new(w / 2.0 - 3.0, h / 2.0 - 3.0, 6.0, 6.0), 3.0, dot);
                        });
                    if bypass.clicked() {
                        actions.push(MixerAction::Command(UiCommand::ToggleEffectBypass {
                            target: node.id.to_owned(),
                            slot_id: slot.slot_id.clone(),
                        }));
                    }
                    let label = match &slot.effect {
                        DspEffectParams::ParametricEq { bands, .. } => {
                            format!("{title} · {} bands", bands.len())
                        }
                        DspEffectParams::NoiseSuppression { .. }
                        | DspEffectParams::NoiseGate { .. }
                        | DspEffectParams::Compressor { .. }
                        | DspEffectParams::Limiter { .. }
                        | DspEffectParams::DeEsser { .. }
                        | DspEffectParams::Crossfeed { .. }
                        | DspEffectParams::StereoTools { .. }
                        | DspEffectParams::SignalGenerator { .. }
                        | DspEffectParams::Loudness { .. }
                        | DspEffectParams::MultibandCompressor { .. }
                        | DspEffectParams::Convolver { .. }
                        | DspEffectParams::SidechainDucker { .. }
                        | DspEffectParams::Crossover { .. } => title.to_owned(),
                        DspEffectParams::External {
                            plugin_id, format, ..
                        } => state.plugins.display_name(*format, plugin_id),
                    };
                    if ui.button(&label).ghost().small().clicked() {
                        actions.push(MixerAction::SelectSlot(idx));
                    }
                });
        });
    }
}

/// File menu for the chain: AutoEQ import/export and EasyEffects presets. Files dropped on the
/// window while the drawer is open are imported the same way, by extension.
fn render_transfer_menu(
    state: &UiState,
    node: &FxTarget<'_>,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    let busy = state.transfer.busy();
    let has_eq = node
        .dsp_chain
        .iter()
        .any(|s| matches!(s.effect, DspEffectParams::ParametricEq { .. }));
    let key = |what: &'static str| (what, node.id.to_owned());
    if busy {
        ui.spinner().size(12);
    } else if ui.files_hovering() {
        let muted = ui.theme().muted_foreground;
        ui.text("Drop an AutoEQ .txt or EasyEffects .json")
            .text_size(11)
            .text_color(muted);
    }
    let trigger = ui
        .button("Import or export")
        .icon(IconName::FileAudio)
        .ghost()
        .small()
        .icon_only()
        .tooltip("Import or export (AutoEQ, EasyEffects)")
        .response();
    ui.dropdown_menu(&trigger).children(|ui| {
        ui.menu_label("AutoEQ / EqualizerAPO");
        if ui
            .menu_item(if has_eq {
                "Import AutoEQ… (replaces the EQ)"
            } else {
                "Import AutoEQ…"
            })
            .icon(IconName::Download)
            .disabled(busy)
            .clicked()
        {
            ui.show_file_dialog(
                key("autoeq-import"),
                FileDialog::open_file()
                    .title(format!("Import AutoEQ into {}", node.label))
                    .filter("AutoEQ / EqualizerAPO", &["txt"]),
            );
        }
        if ui
            .menu_item("Export EQ as AutoEQ…")
            .icon(IconName::Upload)
            .disabled(busy || !has_eq)
            .clicked()
        {
            ui.show_file_dialog(
                key("autoeq-export"),
                FileDialog::save_file()
                    .title(format!("Export {}'s EQ", node.label))
                    .file_name(autoeq_file_name(node.label))
                    .filter("AutoEQ / EqualizerAPO", &["txt"]),
            );
        }
        ui.menu_separator();
        ui.menu_label("EasyEffects");
        let preset_dialog = || {
            FileDialog::open_file()
                .title(format!("Import EasyEffects preset into {}", node.label))
                .filter("EasyEffects preset", &["json"])
        };
        if ui
            .menu_item("Add EasyEffects preset…")
            .icon(IconName::Plus)
            .disabled(busy)
            .clicked()
        {
            ui.show_file_dialog(key("ee-append"), preset_dialog());
        }
        if ui
            .menu_item("Replace chain with EasyEffects preset…")
            .icon(IconName::Replace)
            .disabled(busy)
            .clicked()
        {
            ui.show_file_dialog(key("ee-replace"), preset_dialog());
        }
    });

    collect_transfer_results(state, node.id, actions, ui);
}

/// Turns closed file dialogs and dropped files into transfer commands for `target`.
fn collect_transfer_results(
    state: &UiState,
    target: &str,
    actions: &mut Vec<MixerAction>,
    ui: &Ui<'_>,
) {
    let key = |what: &'static str| (what, target.to_owned());
    let mut start = |cmd: TransferCommand| {
        actions.push(MixerAction::Command(UiCommand::Transfer(cmd)));
    };
    if let Some([path]) = ui.file_dialog_result(key("autoeq-import")) {
        start(TransferCommand::ImportAutoEq {
            target: target.to_owned(),
            path: path.clone(),
        });
    }
    if let Some([path]) = ui.file_dialog_result(key("autoeq-export")) {
        start(TransferCommand::ExportAutoEq {
            target: target.to_owned(),
            path: path.clone(),
        });
    }
    for (what, edit) in [
        ("ee-append", ChainEdit::Append),
        ("ee-replace", ChainEdit::Replace),
    ] {
        if let Some([path]) = ui.file_dialog_result(key(what)) {
            start(TransferCommand::ImportEasyEffectsPreset {
                target: target.to_owned(),
                path: path.clone(),
                edit,
            });
        }
    }
    if state.transfer.busy() {
        return;
    }
    for path in ui.dropped_files() {
        match dropped_kind(path) {
            Some(Dropped::AutoEq) => {
                start(TransferCommand::ImportAutoEq {
                    target: target.to_owned(),
                    path: path.clone(),
                });
                break;
            }
            Some(Dropped::EasyEffects) => {
                start(TransferCommand::ImportEasyEffectsPreset {
                    target: target.to_owned(),
                    path: path.clone(),
                    edit: ChainEdit::Append,
                });
                break;
            }
            None => {}
        }
    }
}

/// What a file dropped on the effects drawer imports as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dropped {
    AutoEq,
    EasyEffects,
}

fn dropped_kind(path: &std::path::Path) -> Option<Dropped> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "txt" => Some(Dropped::AutoEq),
        "json" => Some(Dropped::EasyEffects),
        _ => None,
    }
}

/// `+` menu appending a new effect with sensible starting parameters.
fn render_add_effect(
    state: &UiState,
    target: &str,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    let trigger = ui
        .button("Add effect")
        .icon(IconName::Plus)
        .ghost()
        .small()
        .icon_only()
        .tooltip("Add effect")
        .response();
    ui.dropdown_menu(&trigger).children(|ui| {
        add_effect_items(state, target, None, actions, ui);
    });
}

/// Items of every add/insert-effect menu: the built-in effects, then discovered CLAP and LV2
/// plugins grouped by vendor, then a jump to the Plugins view. `index` `None` appends.
pub(crate) fn add_effect_items(
    state: &UiState,
    target: &str,
    index: Option<usize>,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    let add = |effect: DspEffectParams, out: &mut Vec<MixerAction>| {
        out.push(MixerAction::Command(UiCommand::AddEffect {
            target: target.to_owned(),
            effect,
            index,
        }));
        if let Some(i) = index {
            out.push(MixerAction::SelectSlot(i));
        }
    };
    ui.menu_label("Built-in");
    for (label, effect) in effect_presets() {
        if ui.menu_item(label).clicked() {
            add(effect, actions);
        }
    }
    ui.menu_separator();
    ui.menu_label("Plugins");
    let plugins = state.plugins.plugins();
    if plugins.is_empty() {
        let note = if state.plugins.scanning {
            "Scanning…"
        } else {
            "No CLAP or LV2 plugins found"
        };
        ui.menu_item(note).disabled(true);
    } else {
        for (vendor, list) in &group_by_vendor(plugins) {
            ui.submenu(vendor).children(|ui| {
                for p in list {
                    let label = format!("{}  ·  {}", p.name, format_label(p.format));
                    if ui.menu_item(label).clicked() {
                        add(
                            DspEffectParams::External {
                                plugin_id: p.id.clone(),
                                format: p.format,
                                parameters: BTreeMap::new(),
                                state_blob_b64: None,
                            },
                            actions,
                        );
                    }
                }
            });
        }
    }
    if ui
        .menu_item("Browse plugins…")
        .icon(IconName::Modules)
        .clicked()
    {
        actions.push(MixerAction::BrowsePlugins(target.to_owned()));
    }
}

/// Menu label and default parameters for every built-in effect.
#[expect(
    clippy::too_many_lines,
    reason = "declarative catalog of all built-in DSP effect presets"
)]
pub(crate) fn effect_presets() -> [(&'static str, DspEffectParams); 14] {
    let band = |kind, freq_hz| EqBand {
        enabled: true,
        kind,
        freq_hz,
        gain_db: Decibels::ZERO,
        q: 0.71,
        channel: klang_protocol::EqChannel::Both,
    };
    [
        (
            "Parametric EQ",
            DspEffectParams::ParametricEq {
                preamp_db: Decibels::ZERO,
                bands: vec![
                    band(EqFilterKind::LowShelf, 105.0),
                    band(EqFilterKind::Peaking, 250.0),
                    band(EqFilterKind::Peaking, 1_000.0),
                    band(EqFilterKind::Peaking, 4_000.0),
                    band(EqFilterKind::HighShelf, 10_000.0),
                ],
            },
        ),
        (
            "Noise gate",
            DspEffectParams::NoiseGate {
                threshold_db: db(-45.0),
                ratio: 10.0,
                attack_ms: 1.0,
                hold_ms: 50.0,
                release_ms: 120.0,
            },
        ),
        (
            "Compressor",
            DspEffectParams::Compressor {
                threshold_db: db(-18.0),
                ratio: 3.0,
                knee_db: 6.0,
                attack_ms: 10.0,
                release_ms: 120.0,
                makeup_db: Decibels::ZERO,
            },
        ),
        (
            "Limiter",
            DspEffectParams::Limiter {
                ceiling_db: db(-0.3),
                release_ms: 50.0,
            },
        ),
        (
            "Noise suppression",
            DspEffectParams::NoiseSuppression {
                vad_threshold: 0.5,
                mix: 1.0,
            },
        ),
        (
            "De-esser",
            DspEffectParams::DeEsser {
                freq_hz: 6_500.0,
                threshold_db: db(-24.0),
                ratio: 4.0,
                max_reduction_db: 12.0,
            },
        ),
        (
            "BS2B Crossfeed",
            DspEffectParams::Crossfeed {
                fcut_hz: 700.0,
                feed_db: 4.5,
            },
        ),
        (
            "Stereo tools",
            DspEffectParams::StereoTools {
                width: 1.0,
                swap_channels: false,
                invert_left: false,
                invert_right: false,
            },
        ),
        (
            "Loudness",
            DspEffectParams::Loudness {
                target_lufs: -16.0,
                max_boost_db: 9.0,
            },
        ),
        (
            "Multiband comp",
            DspEffectParams::MultibandCompressor {
                low_crossover_hz: 200.0,
                high_crossover_hz: 2_500.0,
                threshold_db: db(-18.0),
                ratio: 3.0,
                makeup_db: Decibels::ZERO,
            },
        ),
        (
            "Convolver",
            DspEffectParams::Convolver {
                ir_path: String::new(),
                gain_db: Decibels::ZERO,
                mix: 1.0,
            },
        ),
        (
            "Signal gen",
            DspEffectParams::SignalGenerator {
                kind: klang_protocol::TestSignalKind::PinkNoise,
                freq_hz: 1_000.0,
                level_db: db(-18.0),
                channel: klang_protocol::EqChannel::Both,
            },
        ),
        (
            "Sidechain ducker",
            DspEffectParams::SidechainDucker {
                key_target: "chat".to_owned(),
                threshold_db: db(-24.0),
                reduction_db: db(-12.0),
                attack_ms: 10.0,
                release_ms: 250.0,
            },
        ),
        (
            "2-way crossover",
            DspEffectParams::Crossover {
                crossover_hz: 120.0,
                low_gain_db: Decibels::ZERO,
                high_gain_db: Decibels::ZERO,
                invert_high: false,
            },
        ),
    ]
}

fn render_slot_reorder(
    state: &UiState,
    node: &FxTarget<'_>,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    let idx = state.selected_dsp_slot;
    let total = node.dsp_chain.len();
    if total < 2 {
        return;
    }
    let mut moved: Option<usize> = None;
    if idx > 0
        && ui
            .button("Move earlier")
            .icon(IconName::ArrowLeft)
            .ghost()
            .small()
            .icon_only()
            .tooltip("Move effect earlier in chain")
            .clicked()
    {
        moved = Some(idx - 1);
    }
    if idx + 1 < total
        && ui
            .button("Move later")
            .icon(IconName::ArrowRight)
            .ghost()
            .small()
            .icon_only()
            .tooltip("Move effect later in chain")
            .clicked()
    {
        moved = Some(idx + 1);
    }
    if let Some(to) = moved {
        let mut slot_ids: Vec<String> = node.dsp_chain.iter().map(|s| s.slot_id.clone()).collect();
        slot_ids.swap(idx, to);
        actions.push(MixerAction::Command(UiCommand::ReorderEffects {
            target: node.id.to_owned(),
            slot_ids,
        }));
        actions.push(MixerAction::SelectSlot(to));
    }
}

fn render_eq_canvas(
    state: &UiState,
    editing: &Editing<'_>,
    preamp_db: f32,
    bands: &[EqBand],
    theme: &Theme,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    let sr = sample_rate(state);
    // Bands only: the preamp is its own control, so the nodes sit on the curve.
    let coeffs = design(bands, sr);
    let selected = state.selected_eq_band;
    let fft = state.fft_bins.as_slice();
    let accent = state.theme.signal.eq_curve;
    let colors = GridColors {
        grid: theme.border,
        zero: theme.border_strong,
        label: theme.muted_foreground.alpha(0.6),
        fft: state.theme.signal.spectrum,
    };
    let node_bg = theme.background.mix(theme.surface, 0.6);
    let node_ink = theme.foreground;
    let sel_ink = theme.accent_foreground;

    let resp = ui
        .canvas(Sizing::FILL, Sizing::FILL)
        .aria_role(Role::Image)
        .aria_label("Parametric EQ response")
        .aria_value(format!("{} bands, preamp {preamp_db:+.1} dB", bands.len()))
        .paint(|p| {
            let (w, h) = p.size();
            let font = Font::mono(9.0);
            paint_grid_and_fft(p, fft, colors);
            let zero_y = gain_to_y(0.0, h);
            let mut curve = Path::new();
            let mut wash = Path::new();
            wash.move_to(0.0, zero_y);
            for step in 0..CURVE_POINTS {
                let frac = f32::from(step) / f32::from(CURVE_POINTS - 1);
                let py = gain_to_y(response_db(&coeffs, x_to_freq(frac), sr), h);
                let px = frac * w;
                if step == 0 {
                    curve.move_to(px, py);
                } else {
                    curve.line_to(px, py);
                }
                wash.line_to(px, py);
            }
            wash.line_to(w, zero_y).close();
            p.fill_path(&wash, FillRule::NonZero, accent.alpha(0.12));
            p.stroke_path(&curve, StrokeStyle::new(1.75), accent);

            for (i, band) in bands.iter().enumerate() {
                let (cx, cy) = node_center(band, w, h);
                let alpha = if band.enabled { 1.0 } else { 0.35 };
                let (fill, ink) = if i == selected {
                    (accent, sel_ink)
                } else {
                    (node_bg, node_ink)
                };
                p.rounded(
                    Rect::new(cx - 8.0, cy - 8.0, 16.0, 16.0),
                    8.0,
                    accent.alpha(alpha),
                );
                p.rounded(
                    Rect::new(cx - 6.0, cy - 6.0, 12.0, 12.0),
                    6.0,
                    fill.alpha(alpha),
                );
                let num = format!("{}", i + 1);
                let tw = p.measure(font, &num);
                p.text(font, (cx - tw / 2.0, cy - 6.5), num, ink.alpha(alpha));
            }
        });

    if resp.pressed()
        && let Some((px, py)) = ui.input().pointer
    {
        let r = resp.rect();
        let (lx, ly) = (px - r.x, py - r.y);
        let mut index = selected;
        if ui.input().pressed
            && let Some(nearest) = nearest_band(bands, lx, ly, r.w, r.h)
        {
            index = nearest;
            if nearest != selected {
                actions.push(MixerAction::SelectBand(nearest));
            }
        }
        if let Some(band) = bands.get(index) {
            let freq_hz = x_to_freq(lx / r.w.max(1.0));
            let gain_db = if has_gain(band.kind) {
                y_to_gain(ly, r.h)
            } else {
                band.gain_db.get()
            };
            if (freq_hz - band.freq_hz).abs() >= 1.0 || (gain_db - band.gain_db.get()).abs() >= 0.05
            {
                let mut next = bands.to_vec();
                if let Some(b) = next.get_mut(index) {
                    b.freq_hz = freq_hz;
                    b.gain_db = db(gain_db);
                }
                actions.push(editing.update(DspEffectParams::ParametricEq {
                    preamp_db: db(preamp_db),
                    bands: next,
                }));
            }
        }
    }
}

fn sample_rate(state: &UiState) -> f32 {
    // Hundreds of hertz fit in u16 for every rate up to 6.5 MHz.
    let hundreds = u16::try_from(state.sample_rate_hz.clamp(8_000, 768_000) / 100).unwrap_or(480);
    f32::from(hundreds) * 100.0
}

#[derive(Clone, Copy)]
struct GridColors {
    grid: Color,
    zero: Color,
    label: Color,
    fft: Color,
}

fn paint_grid_and_fft(p: &mut Painter<'_>, fft: &[f32], c: GridColors) {
    let (w, h) = p.size();
    let font = Font::mono(9.0);
    for (freq, label) in [(100.0, "100"), (1_000.0, "1k"), (10_000.0, "10k")] {
        let px = freq_to_x(freq) * w;
        p.rect(Rect::new(px, 0.0, 1.0, h), c.grid);
        p.text(font, (px + 4.0, h - 12.0), label, c.label);
    }
    for (gain, label) in [(12.0, "+12"), (0.0, "0"), (-12.0, "−12")] {
        let py = gain_to_y(gain, h);
        let color = if label == "0" { c.zero } else { c.grid };
        p.rect(Rect::new(0.0, py, w, 1.0), color);
        p.text(font, (2.0, py - 11.0), label, c.label);
    }
    if fft.is_empty() {
        return;
    }
    let mut area = Path::new();
    area.move_to(0.0, h);
    for (bin, level_db) in fft.iter().enumerate() {
        let level = if level_db.is_finite() {
            ((level_db + 90.0) / 90.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        area.line_to(bin_x(bin, fft.len()) * w, h - level * (h - EQ_PAD));
    }
    area.line_to(w, h).close();
    p.fill_path(&area, FillRule::NonZero, c.fft);
}

/// Centre of FFT bin `i` of `n` on the `0..1` axis (bins are log-spaced like the canvas).
fn bin_x(i: usize, n: usize) -> f32 {
    (idx_f32(i) + 0.5) / idx_f32(n.max(1))
}

fn node_center(band: &EqBand, w: f32, h: f32) -> (f32, f32) {
    let gain = if has_gain(band.kind) {
        band.gain_db.get()
    } else {
        0.0
    };
    (freq_to_x(band.freq_hz) * w, gain_to_y(gain, h))
}

fn nearest_band(bands: &[EqBand], x: f32, y: f32, w: f32, h: f32) -> Option<usize> {
    bands
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let (cx, cy) = node_center(b, w, h);
            (i, (cx - x).powi(2) + (cy - y).powi(2))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

#[expect(clippy::too_many_lines, reason = "one row of related band controls")]
fn render_band_row(
    state: &UiState,
    editing: &Editing<'_>,
    preamp_db: f32,
    bands: &[EqBand],
    theme: &Theme,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    let idx = state.selected_eq_band;
    let label = |row: &mut Ui<'_>, text: &str| {
        row.text(text)
            .text_size(11)
            .text_color(theme.muted_foreground);
    };
    let readout = |row: &mut Ui<'_>, text: &str, width: f32| {
        row.row().w(width).children(|cell| {
            cell.text(text)
                .mono()
                .text_size(11)
                .text_color(theme.foreground);
        });
    };
    let mut next_bands: Option<Vec<EqBand>> = None;
    let mut next_preamp = preamp_db;

    ui.row()
        .w_fill()
        .h(32)
        .items_center()
        .gap(12)
        .children(|ui| {
            ui.row().gap(2).items_center().children(|ui| {
                for (i, band) in bands.iter().enumerate() {
                    ui.key(("band", i), |ui| {
                        let aria = format!("Band {} {}", i + 1, filter_kind_code(band.kind));
                        if pill(
                            ui,
                            &format!("{}", i + 1),
                            &aria,
                            PillTone::from(i == idx),
                            22,
                        ) {
                            actions.push(MixerAction::SelectBand(i));
                        }
                    });
                }
            });

            if let Some(band) = bands.get(idx) {
                let mut edited = band.clone();
                let code = filter_kind_code(band.kind);
                if pill(
                    ui,
                    code,
                    &format!("Filter type {code}"),
                    PillTone::Neutral,
                    38,
                ) {
                    edited.kind = next_filter_kind(band.kind);
                }
                let mut x = freq_to_x(band.freq_hz);
                let mut gain = band.gain_db.get();
                let mut q = band.q;
                ui.row()
                    .items_center()
                    .gap(6)
                    .w_fill()
                    .min_w(0)
                    .max_w(210)
                    .children(|ui| {
                        label(ui, "Freq");
                        ui.slider(&mut x, 0.0..=1.0)
                            .w_fill()
                            .aria_label("Band frequency");
                        readout(ui, &format_freq(band.freq_hz), 64.0);
                    });
                if has_gain(band.kind) {
                    ui.row()
                        .items_center()
                        .gap(6)
                        .w_fill()
                        .min_w(0)
                        .max_w(200)
                        .children(|ui| {
                            label(ui, "Gain");
                            ui.slider(&mut gain, -EQ_RANGE_DB..=EQ_RANGE_DB)
                                .w_fill()
                                .aria_label("Band gain");
                            readout(ui, &format!("{:+.1} dB", band.gain_db.get()), 56.0);
                        });
                }
                ui.row()
                    .items_center()
                    .gap(6)
                    .w_fill()
                    .min_w(0)
                    .max_w(140)
                    .children(|ui| {
                        label(ui, "Q");
                        ui.slider(&mut q, 0.1..=10.0).w_fill().aria_label("Band Q");
                        readout(ui, &format!("{:.2}", band.q), 34.0);
                    });
                let on_label = if band.enabled { "On" } else { "Off" };
                if pill(
                    ui,
                    on_label,
                    "Band enabled",
                    PillTone::from(band.enabled),
                    34,
                ) {
                    edited.enabled = !band.enabled;
                }
                edited.freq_hz = x_to_freq(x);
                edited.gain_db = db(round_tenth(gain));
                edited.q = (q * 100.0).round() / 100.0;
                let changed = edited.kind != band.kind
                    || edited.enabled != band.enabled
                    || (edited.freq_hz - band.freq_hz).abs() >= 1.0
                    || (edited.gain_db.get() - band.gain_db.get()).abs() > 0.05
                    || (edited.q - band.q).abs() > 0.005;
                if changed {
                    let mut all = bands.to_vec();
                    if let Some(slot) = all.get_mut(idx) {
                        *slot = edited;
                    }
                    next_bands = Some(all);
                }
            }

            ui.row()
                .items_center()
                .gap(6)
                .w_fill()
                .min_w(0)
                .max_w(200)
                .children(|ui| {
                    label(ui, "Preamp");
                    ui.slider(&mut next_preamp, -18.0..=6.0)
                        .w_fill()
                        .aria_label("EQ preamp");
                    readout(ui, &format!("{preamp_db:+.1} dB"), 56.0);
                });
        });

    let preamp_changed = (next_preamp - preamp_db).abs() > 0.05;
    if next_bands.is_some() || preamp_changed {
        actions.push(editing.update(DspEffectParams::ParametricEq {
            preamp_db: db(round_tenth(next_preamp)),
            bands: next_bands.unwrap_or_else(|| bands.to_vec()),
        }));
    }
}

fn format_freq(freq_hz: f32) -> String {
    if freq_hz >= 10_000.0 {
        format!("{:.1} kHz", freq_hz / 1000.0)
    } else if freq_hz >= 1000.0 {
        format!("{:.2} kHz", freq_hz / 1000.0)
    } else {
        format!("{freq_hz:.0} Hz")
    }
}

const fn filter_kind_code(kind: EqFilterKind) -> &'static str {
    match kind {
        EqFilterKind::Peaking => "PK",
        EqFilterKind::LowShelf => "LSC",
        EqFilterKind::HighShelf => "HSC",
        EqFilterKind::LowPass => "LP",
        EqFilterKind::HighPass => "HP",
        EqFilterKind::BandPass => "BP",
        EqFilterKind::Notch => "NO",
    }
}

const fn next_filter_kind(kind: EqFilterKind) -> EqFilterKind {
    match kind {
        EqFilterKind::Peaking => EqFilterKind::LowShelf,
        EqFilterKind::LowShelf => EqFilterKind::HighShelf,
        EqFilterKind::HighShelf => EqFilterKind::LowPass,
        EqFilterKind::LowPass => EqFilterKind::HighPass,
        EqFilterKind::HighPass => EqFilterKind::BandPass,
        EqFilterKind::BandPass => EqFilterKind::Notch,
        EqFilterKind::Notch => EqFilterKind::Peaking,
    }
}

/// Human-readable effect name for chain tabs.
pub(crate) const fn effect_title(effect: &DspEffectParams) -> &'static str {
    match effect {
        DspEffectParams::ParametricEq { .. } => "Param EQ",
        DspEffectParams::NoiseSuppression { .. } => "Denoise",
        DspEffectParams::NoiseGate { .. } => "Gate",
        DspEffectParams::Compressor { .. } => "Comp",
        DspEffectParams::Limiter { .. } => "Limiter",
        DspEffectParams::DeEsser { .. } => "De-esser",
        DspEffectParams::Crossfeed { .. } => "Crossfeed",
        DspEffectParams::StereoTools { .. } => "Stereo",
        DspEffectParams::SignalGenerator { .. } => "Signal",
        DspEffectParams::Loudness { .. } => "Loudness",
        DspEffectParams::MultibandCompressor { .. } => "Multiband",
        DspEffectParams::Convolver { .. } => "Convolver",
        DspEffectParams::SidechainDucker { .. } => "Ducker",
        DspEffectParams::Crossover { .. } => "Crossover",
        DspEffectParams::External { .. } => "Plugin",
    }
}

/// One labelled slider in an effect editor: `(name, value, range, readout)`.
struct Param<'a> {
    name: &'static str,
    value: &'a mut f32,
    min: f32,
    max: f32,
    readout: String,
}

fn param_row(ui: &mut Ui<'_>, theme: &Theme, params: Vec<Param<'_>>) {
    ui.row().w_fill().gap(18).children(|ui| {
        for p in params {
            ui.column().w(180).gap(4).children(|ui| {
                ui.row().w_fill().items_center().children(|ui| {
                    ui.text(p.name)
                        .text_size(11)
                        .text_color(theme.muted_foreground);
                    ui.spacer();
                    ui.text(&p.readout)
                        .mono()
                        .text_size(11)
                        .text_color(theme.foreground);
                });
                ui.slider(p.value, p.min..=p.max)
                    .w_fill()
                    .aria_label(p.name);
            });
        }
    });
}

fn changed(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() > eps
}

#[expect(clippy::too_many_lines, reason = "one editor arm per built-in effect")]
fn render_effect_editor(
    state: &UiState,
    editing: &Editing<'_>,
    theme: &Theme,
    curve: Color,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    let mut updated: Option<DspEffectParams> = None;
    ui.row()
        .fill()
        .px(14)
        .pb(10)
        .pt(4)
        .gap(18)
        .items_center()
        .children(|ui| match &editing.slot.effect {
            DspEffectParams::NoiseGate {
                threshold_db,
                ratio,
                attack_ms,
                hold_ms,
                release_ms,
            } => {
                let t = threshold_db.get();
                transfer_canvas(
                    theme,
                    curve,
                    "Noise gate transfer curve",
                    t,
                    |x| gate_transfer_db(x, t, *ratio),
                    ui,
                );
                let (mut thr, mut rat, mut atk, mut hld, mut rel) =
                    (t, *ratio, *attack_ms, *hold_ms, *release_ms);
                ui.column().fill().gap(8).children(|ui| {
                    param_row(
                        ui,
                        theme,
                        vec![
                            Param {
                                name: "Threshold",
                                value: &mut thr,
                                min: -80.0,
                                max: 0.0,
                                readout: format!("{t:.1} dB"),
                            },
                            Param {
                                name: "Ratio",
                                value: &mut rat,
                                min: 1.0,
                                max: 20.0,
                                readout: format!("{ratio:.1}:1"),
                            },
                            Param {
                                name: "Attack",
                                value: &mut atk,
                                min: 0.5,
                                max: 100.0,
                                readout: format!("{attack_ms:.1} ms"),
                            },
                        ],
                    );
                    param_row(
                        ui,
                        theme,
                        vec![
                            Param {
                                name: "Hold",
                                value: &mut hld,
                                min: 0.0,
                                max: 500.0,
                                readout: format!("{hold_ms:.0} ms"),
                            },
                            Param {
                                name: "Release",
                                value: &mut rel,
                                min: 10.0,
                                max: 1000.0,
                                readout: format!("{release_ms:.0} ms"),
                            },
                        ],
                    );
                });
                if changed(thr, t, 0.05)
                    || changed(rat, *ratio, 0.05)
                    || changed(atk, *attack_ms, 0.1)
                    || changed(hld, *hold_ms, 0.5)
                    || changed(rel, *release_ms, 0.5)
                {
                    updated = Some(DspEffectParams::NoiseGate {
                        threshold_db: db(round_tenth(thr)),
                        ratio: round_tenth(rat),
                        attack_ms: round_tenth(atk),
                        hold_ms: hld.round(),
                        release_ms: rel.round(),
                    });
                }
            }
            DspEffectParams::Compressor {
                threshold_db,
                ratio,
                knee_db,
                attack_ms,
                release_ms,
                makeup_db,
            } => {
                let (t, mk0) = (threshold_db.get(), makeup_db.get());
                transfer_canvas(
                    theme,
                    curve,
                    "Compressor transfer curve",
                    t,
                    |x| compressor_transfer_db(x, t, *ratio, *knee_db, mk0),
                    ui,
                );
                let (mut thr, mut rat, mut knee, mut atk, mut rel, mut mk) =
                    (t, *ratio, *knee_db, *attack_ms, *release_ms, mk0);
                ui.column().fill().gap(8).children(|ui| {
                    param_row(
                        ui,
                        theme,
                        vec![
                            Param {
                                name: "Threshold",
                                value: &mut thr,
                                min: -60.0,
                                max: 0.0,
                                readout: format!("{t:.1} dB"),
                            },
                            Param {
                                name: "Ratio",
                                value: &mut rat,
                                min: 1.0,
                                max: 20.0,
                                readout: format!("{ratio:.1}:1"),
                            },
                            Param {
                                name: "Knee",
                                value: &mut knee,
                                min: 0.0,
                                max: 24.0,
                                readout: format!("{knee_db:.1} dB"),
                            },
                        ],
                    );
                    param_row(
                        ui,
                        theme,
                        vec![
                            Param {
                                name: "Attack",
                                value: &mut atk,
                                min: 0.5,
                                max: 100.0,
                                readout: format!("{attack_ms:.1} ms"),
                            },
                            Param {
                                name: "Release",
                                value: &mut rel,
                                min: 10.0,
                                max: 1000.0,
                                readout: format!("{release_ms:.0} ms"),
                            },
                            Param {
                                name: "Makeup",
                                value: &mut mk,
                                min: -12.0,
                                max: 18.0,
                                readout: format!("{mk0:+.1} dB"),
                            },
                        ],
                    );
                });
                if changed(thr, t, 0.05)
                    || changed(rat, *ratio, 0.05)
                    || changed(knee, *knee_db, 0.05)
                    || changed(atk, *attack_ms, 0.1)
                    || changed(rel, *release_ms, 0.5)
                    || changed(mk, mk0, 0.05)
                {
                    updated = Some(DspEffectParams::Compressor {
                        threshold_db: db(round_tenth(thr)),
                        ratio: round_tenth(rat),
                        knee_db: round_tenth(knee),
                        attack_ms: round_tenth(atk),
                        release_ms: rel.round(),
                        makeup_db: db(round_tenth(mk)),
                    });
                }
            }
            DspEffectParams::Limiter {
                ceiling_db,
                release_ms,
            } => {
                let c = ceiling_db.get();
                transfer_canvas(theme, curve, "Limiter transfer curve", c, |x| x.min(c), ui);
                let (mut ceil, mut rel) = (c, *release_ms);
                ui.column().fill().gap(8).children(|ui| {
                    param_row(
                        ui,
                        theme,
                        vec![
                            Param {
                                name: "Ceiling",
                                value: &mut ceil,
                                min: -24.0,
                                max: 0.0,
                                readout: format!("{c:.1} dBFS"),
                            },
                            Param {
                                name: "Release",
                                value: &mut rel,
                                min: 5.0,
                                max: 500.0,
                                readout: format!("{release_ms:.0} ms"),
                            },
                        ],
                    );
                });
                if changed(ceil, c, 0.05) || changed(rel, *release_ms, 0.5) {
                    updated = Some(DspEffectParams::Limiter {
                        ceiling_db: db(round_tenth(ceil)),
                        release_ms: rel.round(),
                    });
                }
            }
            DspEffectParams::NoiseSuppression { vad_threshold, mix } => {
                let (mut vad, mut wet) = (*vad_threshold, *mix);
                ui.column().fill().gap(10).children(|ui| {
                    ui.text("RNNoise neural speech denoiser (48 kHz, 10 ms frames)")
                        .text_size(11)
                        .text_color(theme.muted_foreground);
                    param_row(
                        ui,
                        theme,
                        vec![
                            Param {
                                name: "VAD threshold",
                                value: &mut vad,
                                min: 0.0,
                                max: 1.0,
                                readout: format!("{:.0}%", vad_threshold * 100.0),
                            },
                            Param {
                                name: "Wet / dry",
                                value: &mut wet,
                                min: 0.0,
                                max: 1.0,
                                readout: format!("{:.0}%", mix * 100.0),
                            },
                        ],
                    );
                });
                if changed(vad, *vad_threshold, 0.005) || changed(wet, *mix, 0.005) {
                    updated = Some(DspEffectParams::NoiseSuppression {
                        vad_threshold: (vad * 100.0).round() / 100.0,
                        mix: (wet * 100.0).round() / 100.0,
                    });
                }
            }
            DspEffectParams::DeEsser {
                freq_hz,
                threshold_db,
                ratio,
                max_reduction_db,
            } => {
                let t = threshold_db.get();
                let (mut freq, mut thr, mut rat, mut max_red) =
                    (*freq_hz, t, *ratio, *max_reduction_db);
                ui.column().fill().gap(8).children(|ui| {
                    param_row(
                        ui,
                        theme,
                        vec![
                            Param {
                                name: "Frequency",
                                value: &mut freq,
                                min: 2_000.0,
                                max: 12_000.0,
                                readout: format_freq(*freq_hz),
                            },
                            Param {
                                name: "Threshold",
                                value: &mut thr,
                                min: -60.0,
                                max: 0.0,
                                readout: format!("{t:.1} dB"),
                            },
                            Param {
                                name: "Ratio",
                                value: &mut rat,
                                min: 1.0,
                                max: 12.0,
                                readout: format!("{ratio:.1}:1"),
                            },
                        ],
                    );
                    param_row(
                        ui,
                        theme,
                        vec![Param {
                            name: "Max reduction",
                            value: &mut max_red,
                            min: 0.0,
                            max: 24.0,
                            readout: format!("{max_reduction_db:.1} dB"),
                        }],
                    );
                });
                if changed(freq, *freq_hz, 0.9)
                    || changed(thr, t, 0.05)
                    || changed(rat, *ratio, 0.05)
                    || changed(max_red, *max_reduction_db, 0.05)
                {
                    updated = Some(DspEffectParams::DeEsser {
                        freq_hz: freq.round(),
                        threshold_db: db(round_tenth(thr)),
                        ratio: round_tenth(rat),
                        max_reduction_db: round_tenth(max_red),
                    });
                }
            }
            DspEffectParams::Crossfeed { fcut_hz, feed_db } => {
                let mut fcut = *fcut_hz;
                let mut feed = *feed_db;
                ui.column().fill().gap(8).children(|ui| {
                    param_row(
                        ui,
                        theme,
                        vec![
                            Param {
                                name: "Cutoff",
                                value: &mut fcut,
                                min: 300.0,
                                max: 2_000.0,
                                readout: format!("{fcut_hz:.0} Hz"),
                            },
                            Param {
                                name: "Feed",
                                value: &mut feed,
                                min: 1.0,
                                max: 15.0,
                                readout: format!("{feed_db:.1} dB"),
                            },
                        ],
                    );
                });
                if changed(fcut, *fcut_hz, 0.9) || changed(feed, *feed_db, 0.05) {
                    updated = Some(DspEffectParams::Crossfeed {
                        fcut_hz: fcut.round(),
                        feed_db: round_tenth(feed),
                    });
                }
            }
            DspEffectParams::StereoTools {
                width,
                swap_channels,
                invert_left,
                invert_right,
            } => {
                let mut w = *width;
                let mut swap = *swap_channels;
                let mut inv_l = *invert_left;
                let mut inv_r = *invert_right;
                ui.column().fill().gap(8).children(|ui| {
                    param_row(
                        ui,
                        theme,
                        vec![Param {
                            name: "Width",
                            value: &mut w,
                            min: 0.0,
                            max: 2.0,
                            readout: format!("{:.0}%", width * 100.0),
                        }],
                    );
                    ui.row().gap(10).children(|ui| {
                        drop(ui.checkbox(&mut swap, "Swap L/R"));
                        drop(ui.checkbox(&mut inv_l, "Invert L"));
                        drop(ui.checkbox(&mut inv_r, "Invert R"));
                    });
                });
                if changed(w, *width, 0.01)
                    || swap != *swap_channels
                    || inv_l != *invert_left
                    || inv_r != *invert_right
                {
                    updated = Some(DspEffectParams::StereoTools {
                        width: (w * 100.0).round() / 100.0,
                        swap_channels: swap,
                        invert_left: inv_l,
                        invert_right: inv_r,
                    });
                }
            }
            DspEffectParams::SignalGenerator {
                kind,
                freq_hz,
                level_db,
                channel,
            } => {
                let mut next_kind = *kind;
                let mut next_channel = *channel;
                let mut freq = *freq_hz;
                let mut lvl = level_db.get();
                ui.column().fill().gap(8).children(|ui| {
                    ui.row().gap(6).children(|ui| {
                        for (label, k) in [
                            ("Pink", klang_protocol::TestSignalKind::PinkNoise),
                            ("White", klang_protocol::TestSignalKind::WhiteNoise),
                            ("Sine", klang_protocol::TestSignalKind::Sine),
                        ] {
                            let btn = ui.button(label).small();
                            let clicked = if next_kind == k {
                                btn.primary().clicked()
                            } else {
                                btn.ghost().clicked()
                            };
                            if clicked {
                                next_kind = k;
                            }
                        }
                        for (label, ch) in [
                            ("Both", klang_protocol::EqChannel::Both),
                            ("L", klang_protocol::EqChannel::Left),
                            ("R", klang_protocol::EqChannel::Right),
                        ] {
                            let btn = ui.button(label).small();
                            let clicked = if next_channel == ch {
                                btn.primary().clicked()
                            } else {
                                btn.ghost().clicked()
                            };
                            if clicked {
                                next_channel = ch;
                            }
                        }
                    });
                    param_row(
                        ui,
                        theme,
                        vec![
                            Param {
                                name: "Freq",
                                value: &mut freq,
                                min: 20.0,
                                max: 20_000.0,
                                readout: format!("{:.0} Hz", *freq_hz),
                            },
                            Param {
                                name: "Level",
                                value: &mut lvl,
                                min: -60.0,
                                max: -3.0,
                                readout: format!("{:+.1} dB", level_db.get()),
                            },
                        ],
                    );
                });
                if next_kind != *kind
                    || next_channel != *channel
                    || changed(freq, *freq_hz, 1.0)
                    || changed(lvl, level_db.get(), 0.25)
                {
                    updated = Some(DspEffectParams::SignalGenerator {
                        kind: next_kind,
                        freq_hz: freq.round(),
                        level_db: db((lvl * 2.0).round() / 2.0),
                        channel: next_channel,
                    });
                }
            }
            DspEffectParams::Loudness {
                target_lufs,
                max_boost_db,
            } => {
                let mut tgt = *target_lufs;
                let mut boost = *max_boost_db;
                param_row(
                    ui,
                    theme,
                    vec![
                        Param {
                            name: "Target",
                            value: &mut tgt,
                            min: -36.0,
                            max: -6.0,
                            readout: format!("{target_lufs:.1} LUFS"),
                        },
                        Param {
                            name: "Max boost",
                            value: &mut boost,
                            min: 0.0,
                            max: 18.0,
                            readout: format!("+{max_boost_db:.1} dB"),
                        },
                    ],
                );
                if changed(tgt, *target_lufs, 0.25) || changed(boost, *max_boost_db, 0.25) {
                    updated = Some(DspEffectParams::Loudness {
                        target_lufs: (tgt * 2.0).round() / 2.0,
                        max_boost_db: (boost * 2.0).round() / 2.0,
                    });
                }
            }
            DspEffectParams::MultibandCompressor {
                low_crossover_hz,
                high_crossover_hz,
                threshold_db,
                ratio,
                makeup_db,
            } => {
                let mut lo = *low_crossover_hz;
                let mut hi = *high_crossover_hz;
                let mut thr = threshold_db.get();
                let mut r = *ratio;
                let mut mk = makeup_db.get();
                ui.column().fill().gap(8).children(|ui| {
                    param_row(
                        ui,
                        theme,
                        vec![
                            Param {
                                name: "Low XO",
                                value: &mut lo,
                                min: 60.0,
                                max: (hi * 0.8).clamp(60.0, 1_000.0),
                                readout: format!("{low_crossover_hz:.0} Hz"),
                            },
                            Param {
                                name: "High XO",
                                value: &mut hi,
                                min: 1_000.0,
                                max: 12_000.0,
                                readout: format!("{high_crossover_hz:.0} Hz"),
                            },
                        ],
                    );
                    param_row(
                        ui,
                        theme,
                        vec![
                            Param {
                                name: "Threshold",
                                value: &mut thr,
                                min: -60.0,
                                max: 0.0,
                                readout: format!("{:.1} dB", threshold_db.get()),
                            },
                            Param {
                                name: "Ratio",
                                value: &mut r,
                                min: 1.0,
                                max: 20.0,
                                readout: format!("{ratio:.1}:1"),
                            },
                            Param {
                                name: "Makeup",
                                value: &mut mk,
                                min: -12.0,
                                max: 24.0,
                                readout: format!("{:+.1} dB", makeup_db.get()),
                            },
                        ],
                    );
                });
                if changed(lo, *low_crossover_hz, 5.0)
                    || changed(hi, *high_crossover_hz, 20.0)
                    || changed(thr, threshold_db.get(), 0.25)
                    || changed(r, *ratio, 0.1)
                    || changed(mk, makeup_db.get(), 0.25)
                {
                    let clamped_hi = hi.round().clamp(1_000.0, 12_000.0);
                    let clamped_lo = lo.round().clamp(60.0, (clamped_hi * 0.8).min(1_000.0));
                    updated = Some(DspEffectParams::MultibandCompressor {
                        low_crossover_hz: clamped_lo,
                        high_crossover_hz: clamped_hi,
                        threshold_db: db((thr * 2.0).round() / 2.0),
                        ratio: (r * 10.0).round() / 10.0,
                        makeup_db: db((mk * 2.0).round() / 2.0),
                    });
                }
            }
            DspEffectParams::Convolver {
                ir_path,
                gain_db,
                mix,
            } => {
                let mut g = gain_db.get();
                let mut m = *mix;
                let mut next_path = ir_path.clone();
                let dialog_key = (
                    "convolver-ir",
                    editing.target.to_owned(),
                    editing.slot.slot_id.clone(),
                );
                if let Some([path]) = ui.file_dialog_result(dialog_key.clone()) {
                    next_path = path.to_string_lossy().into_owned();
                }
                ui.column().fill().gap(6).children(|ui| {
                    ui.row().w_fill().items_center().gap(8).children(|ui| {
                        let ir_label = if next_path.trim().is_empty() {
                            "IR file: (none)".to_owned()
                        } else {
                            format!("IR file: {next_path}")
                        };
                        ui.text(&ir_label).muted();
                        ui.spacer();
                        if ui
                            .button("Choose IR…")
                            .ghost()
                            .icon(IconName::FolderOpen)
                            .clicked()
                        {
                            ui.show_file_dialog(
                                dialog_key,
                                FileDialog::open_file()
                                    .title("Choose Impulse Response WAV")
                                    .filter("Impulse Response", &["wav", "irs"]),
                            );
                        }
                    });
                    param_row(
                        ui,
                        theme,
                        vec![
                            Param {
                                name: "Gain",
                                value: &mut g,
                                min: -24.0,
                                max: 24.0,
                                readout: format!("{:+.1} dB", gain_db.get()),
                            },
                            Param {
                                name: "Mix",
                                value: &mut m,
                                min: 0.0,
                                max: 1.0,
                                readout: format!("{:.0}%", mix * 100.0),
                            },
                        ],
                    );
                });
                if next_path != *ir_path
                    || changed(g, gain_db.get(), 0.25)
                    || changed(m, *mix, 0.01)
                {
                    updated = Some(DspEffectParams::Convolver {
                        ir_path: next_path,
                        gain_db: db((g * 2.0).round() / 2.0),
                        mix: (m * 100.0).round() / 100.0,
                    });
                }
            }
            DspEffectParams::SidechainDucker {
                key_target,
                threshold_db,
                reduction_db,
                attack_ms,
                release_ms,
            } => {
                let mut thr = threshold_db.get();
                let mut red = reduction_db.get();
                let mut atk = *attack_ms;
                let mut rel = *release_ms;
                let mut next_key = key_target.clone();
                ui.column().fill().gap(8).children(|ui| {
                    ui.row().w_fill().items_center().gap(8).children(|ui| {
                        ui.text("Key source:").muted();
                        let hw_devices: Vec<&klang_protocol::NodeInfo> = state
                            .nodes
                            .iter()
                            .filter(|n| {
                                !n.klang_managed
                                    && matches!(
                                        n.kind,
                                        klang_protocol::NodeKind::Sink
                                            | klang_protocol::NodeKind::Source
                                    )
                            })
                            .collect();
                        let current_label = state
                            .virtual_nodes
                            .iter()
                            .find(|v| v.id == next_key)
                            .map(|v| v.label.as_str())
                            .or_else(|| {
                                hw_devices
                                    .iter()
                                    .find(|d| d.name == next_key)
                                    .map(|d| d.label.as_str())
                            })
                            .unwrap_or(next_key.as_str());
                        let trigger = ui.button(current_label).ghost().response();
                        ui.dropdown_menu(&trigger).children(|ui| {
                            if !state.virtual_nodes.is_empty() {
                                ui.menu_label("Virtual Nodes");
                                for v in &state.virtual_nodes {
                                    if v.id == editing.target {
                                        continue;
                                    }
                                    if ui.menu_item(&v.label).clicked() {
                                        next_key.clone_from(&v.id);
                                    }
                                }
                            }
                            if !hw_devices.is_empty() {
                                ui.menu_separator();
                                ui.menu_label("Hardware Devices");
                                for d in &hw_devices {
                                    if d.name == editing.target {
                                        continue;
                                    }
                                    if ui.menu_item(&d.label).clicked() {
                                        next_key.clone_from(&d.name);
                                    }
                                }
                            }
                        });
                    });
                    param_row(
                        ui,
                        theme,
                        vec![
                            Param {
                                name: "Threshold",
                                value: &mut thr,
                                min: -60.0,
                                max: 0.0,
                                readout: format!("{:.1} dB", threshold_db.get()),
                            },
                            Param {
                                name: "Reduction",
                                value: &mut red,
                                min: -48.0,
                                max: 0.0,
                                readout: format!("{:.1} dB", reduction_db.get()),
                            },
                        ],
                    );
                    param_row(
                        ui,
                        theme,
                        vec![
                            Param {
                                name: "Attack",
                                value: &mut atk,
                                min: 1.0,
                                max: 200.0,
                                readout: format!("{attack_ms:.0} ms"),
                            },
                            Param {
                                name: "Release",
                                value: &mut rel,
                                min: 20.0,
                                max: 2_000.0,
                                readout: format!("{release_ms:.0} ms"),
                            },
                        ],
                    );
                });
                if next_key != *key_target
                    || changed(thr, threshold_db.get(), 0.25)
                    || changed(red, reduction_db.get(), 0.25)
                    || changed(atk, *attack_ms, 1.0)
                    || changed(rel, *release_ms, 5.0)
                {
                    updated = Some(DspEffectParams::SidechainDucker {
                        key_target: next_key,
                        threshold_db: db((thr * 2.0).round() / 2.0),
                        reduction_db: db((red * 2.0).round() / 2.0),
                        attack_ms: atk.round(),
                        release_ms: rel.round(),
                    });
                }
            }
            DspEffectParams::Crossover {
                crossover_hz,
                low_gain_db,
                high_gain_db,
                invert_high,
            } => {
                let mut xo = *crossover_hz;
                let mut lo = low_gain_db.get();
                let mut hi = high_gain_db.get();
                let mut inv = *invert_high;
                ui.column().fill().gap(8).children(|ui| {
                    param_row(
                        ui,
                        theme,
                        vec![
                            Param {
                                name: "Freq",
                                value: &mut xo,
                                min: 40.0,
                                max: 16_000.0,
                                readout: format!("{crossover_hz:.0} Hz"),
                            },
                            Param {
                                name: "Low",
                                value: &mut lo,
                                min: -24.0,
                                max: 12.0,
                                readout: format!("{:+.1} dB", low_gain_db.get()),
                            },
                            Param {
                                name: "High",
                                value: &mut hi,
                                min: -24.0,
                                max: 12.0,
                                readout: format!("{:+.1} dB", high_gain_db.get()),
                            },
                        ],
                    );
                    drop(ui.checkbox(&mut inv, "Invert high band"));
                });
                if changed(xo, *crossover_hz, 2.0)
                    || changed(lo, low_gain_db.get(), 0.25)
                    || changed(hi, high_gain_db.get(), 0.25)
                    || inv != *invert_high
                {
                    updated = Some(DspEffectParams::Crossover {
                        crossover_hz: xo.round(),
                        low_gain_db: db((lo * 2.0).round() / 2.0),
                        high_gain_db: db((hi * 2.0).round() / 2.0),
                        invert_high: inv,
                    });
                }
            }
            DspEffectParams::ParametricEq { .. } | DspEffectParams::External { .. } => {}
        });

    if let Some(effect) = updated {
        actions.push(editing.update(effect));
    }
}

/// Parameter editor for a CLAP / LV2 slot: identity row with reset, then one slider (or switch)
/// per exposed parameter, using the metadata `dsp.plugins.params` reports.
fn render_external_editor(
    state: &UiState,
    editing: &Editing<'_>,
    theme: &Theme,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    let DspEffectParams::External {
        plugin_id,
        format,
        parameters,
        state_blob_b64,
    } = &editing.slot.effect
    else {
        return;
    };
    let key = PluginKey {
        format: *format,
        id: plugin_id.clone(),
    };
    let info = state.plugins.find(*format, plugin_id);
    let name = state.plugins.display_name(*format, plugin_id);
    let fetch = state.plugins.params.get(&key);
    let rebuild = |next_params: BTreeMap<String, f32>| DspEffectParams::External {
        plugin_id: plugin_id.clone(),
        format: *format,
        parameters: next_params,
        state_blob_b64: state_blob_b64.clone(),
    };

    let changed_count = external_changed_count(fetch, parameters);

    ui.key(
        ("ext-editor", editing.target, editing.slot.slot_id.as_str()),
        |ui| {
            ui.column().fill().px(14).pb(8).gap(8).children(|ui| {
                render_external_header(
                    *format,
                    &name,
                    info.and_then(|i| i.vendor.as_deref()),
                    changed_count,
                    &key,
                    editing,
                    &rebuild,
                    theme,
                    actions,
                    ui,
                );
                if info.is_none() && state.plugins.scan.ready().is_some() {
                    render_missing_plugin_banner(plugin_id, ui);
                }
                match render_param_fetch_status(fetch, theme, ParamStatusPadding::None, ui) {
                    ParamFetchOutcome::Ready(list) => {
                        ui.scroll().w_fill().h_fill().children(|ui| {
                            ui.flow().w_fill().gap(14).pb(4).children(|ui| {
                                for p in list {
                                    ui.key(("ext-param", p.id.as_str()), |ui| {
                                        let value =
                                            parameters.get(&p.id).copied().unwrap_or(p.default);
                                        if let Some(v) = external_param(ui, theme, p, value) {
                                            let mut next = parameters.clone();
                                            next.insert(p.id.clone(), v);
                                            actions.push(editing.update(rebuild(next)));
                                        }
                                    });
                                }
                            });
                        });
                    }
                    ParamFetchOutcome::Retry => {
                        actions.push(MixerAction::Command(UiCommand::FetchPluginParams(
                            key.clone(),
                        )));
                    }
                    ParamFetchOutcome::Handled => {}
                }
            });
        },
    );
}

fn external_changed_count(
    fetch: Option<&Fetch<Vec<DspPluginParamInfo>>>,
    parameters: &BTreeMap<String, f32>,
) -> usize {
    match fetch {
        Some(Fetch::Ready(list)) => list
            .iter()
            .filter(|p| {
                parameters
                    .get(&p.id)
                    .is_some_and(|&v| (v - p.default).abs() > f32::EPSILON)
            })
            .count(),
        None | Some(Fetch::Idle | Fetch::Loading | Fetch::Failed(_)) => parameters.len(),
    }
}

fn render_missing_plugin_banner(plugin_id: &str, ui: &mut Ui<'_>) {
    ui.alert(format!(
        "{plugin_id} is not installed here; klangd passes audio through this slot."
    ))
    .warning();
}

#[expect(
    clippy::too_many_arguments,
    reason = "split out of render_external_editor to keep each UI section concise"
)]
fn render_external_header(
    format: klang_protocol::DspPluginFormat,
    name: &str,
    vendor: Option<&str>,
    changed_count: usize,
    key: &PluginKey,
    editing: &Editing<'_>,
    rebuild: &impl Fn(BTreeMap<String, f32>) -> DspEffectParams,
    theme: &Theme,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    ui.row().w_fill().items_center().gap(8).children(|ui| {
        format_chip(ui, format);
        ui.text(name)
            .text_size(13)
            .font_semibold()
            .truncate()
            .text_color(theme.foreground);
        if let Some(vendor) = vendor {
            ui.text(vendor)
                .text_size(11)
                .truncate()
                .text_color(theme.muted_foreground);
        }
        ui.spacer();
        if changed_count > 0 {
            ui.text(format!("{changed_count} changed"))
                .text_size(11)
                .text_color(theme.accent);
        }
        if ui
            .button("Reset")
            .icon(IconName::RotateCcw)
            .ghost()
            .small()
            .disabled(changed_count == 0)
            .tooltip("Return every parameter to the plugin's default")
            .clicked()
        {
            actions.push(editing.update(rebuild(BTreeMap::new())));
        }
        if ui
            .button("Show in library")
            .icon(IconName::Modules)
            .ghost()
            .small()
            .icon_only()
            .tooltip("Show in the plugin library")
            .clicked()
        {
            actions.push(MixerAction::ShowPlugin(key.clone()));
        }
    });
}

/// One plugin parameter cell (name, readout, and a slider or switch). Returns the new value
/// when the user changed it.
fn external_param(
    ui: &mut Ui<'_>,
    theme: &Theme,
    p: &DspPluginParamInfo,
    value: f32,
) -> Option<f32> {
    let modified = (value - p.default).abs() > f32::EPSILON;
    let mut out = None;
    ui.column().w(196).gap(4).children(|ui| {
        ui.row().w_fill().items_center().gap(6).children(|ui| {
            let name_color = if modified {
                theme.accent
            } else {
                theme.muted_foreground
            };
            ui.text(&p.name)
                .text_size(11)
                .truncate()
                .text_color(name_color)
                .tooltip(format!("{} · ID {}", p.name, p.id));
            ui.spacer();
            if p.is_toggle {
                let mut on = value > f32::midpoint(p.min, p.max);
                if ui.switch(&mut on, "").aria_label(&p.name).changed() {
                    out = Some(if on { p.max } else { p.min });
                }
            } else {
                ui.text(format_param_value(p, value))
                    .mono()
                    .text_size(11)
                    .text_color(theme.foreground);
            }
        });
        if !p.is_toggle {
            let valid_range = p.min.is_finite() && p.max.is_finite() && p.max > p.min;
            if valid_range {
                let mut v = value.clamp(p.min, p.max);
                {
                    let slider = ui
                        .slider(&mut v, p.min..=p.max)
                        .w_fill()
                        .aria_label(&p.name);
                    if p.is_stepped {
                        slider.step(1.0);
                    }
                }
                let (v, eps) = if p.is_stepped {
                    (v.round().clamp(p.min, p.max), 0.5)
                } else {
                    (v, ((p.max - p.min).abs() / 1_000.0).max(f32::EPSILON))
                };
                if (v - value).abs() > eps {
                    out = Some(v);
                }
            } else {
                let mut dummy = 0.0_f32;
                ui.slider(&mut dummy, 0.0..=1.0)
                    .w_fill()
                    .disabled(true)
                    .aria_label(&p.name);
            }
        }
    });
    out
}

fn transfer_canvas(
    theme: &Theme,
    curve_color: Color,
    aria_label: &str,
    threshold_db: f32,
    transfer: impl Fn(f32) -> f32,
    ui: &mut Ui<'_>,
) {
    let accent = curve_color;
    let grid = theme.border;
    let unity = theme.border_strong;
    let bg = theme.surface;
    let label_color = theme.muted_foreground.alpha(0.65);

    ui.canvas(176, 176)
        .rounded(6)
        .aria_role(Role::Image)
        .aria_label(aria_label)
        .aria_value(format!("Threshold {threshold_db:.1} dB"))
        .paint(|p| {
            let (w, h) = p.size();
            p.rounded(Rect::new(0.0, 0.0, w, h), 6.0, bg);
            let pad = 12.0;
            let plot_w = (w - pad * 2.0).max(1.0);
            let plot_h = (h - pad * 2.0).max(1.0);
            let map_x = |v: f32| pad + ((v + 60.0) / 60.0).clamp(0.0, 1.0) * plot_w;
            let map_y = |v: f32| pad + (1.0 - ((v + 60.0) / 60.0).clamp(0.0, 1.0)) * plot_h;

            for g in [-48.0, -36.0, -24.0, -12.0] {
                p.rect(Rect::new(map_x(g), pad, 1.0, plot_h), grid);
                p.rect(Rect::new(pad, map_y(g), plot_w, 1.0), grid);
            }
            let mut diag = Path::new();
            diag.move_to(map_x(-60.0), map_y(-60.0));
            diag.line_to(map_x(0.0), map_y(0.0));
            p.stroke_path(&diag, StrokeStyle::new(1.0), unity);
            p.rect(
                Rect::new(map_x(threshold_db), pad, 1.0, plot_h),
                accent.alpha(0.45),
            );

            let mut curve = Path::new();
            for s in 0_u16..=60 {
                let in_db = -60.0 + f32::from(s);
                let (px, py) = (map_x(in_db), map_y(transfer(in_db).clamp(-60.0, 0.0)));
                if s == 0 {
                    curve.move_to(px, py);
                } else {
                    curve.line_to(px, py);
                }
            }
            p.stroke_path(&curve, StrokeStyle::new(1.75), accent);
            let font = Font::mono(8.5);
            p.text(font, (pad + 2.0, pad + 2.0), "0 dB", label_color);
            p.text(font, (pad + 2.0, h - pad - 10.0), "−60", label_color);
        });
}

/// Static noise-gate / downward-expander transfer curve in dB.
pub(crate) fn gate_transfer_db(in_db: f32, threshold_db: f32, ratio: f32) -> f32 {
    if in_db >= threshold_db {
        in_db
    } else {
        threshold_db - (threshold_db - in_db) * ratio.max(1.0)
    }
}

/// Static soft-knee compressor transfer curve in dB.
pub(crate) fn compressor_transfer_db(
    in_db: f32,
    threshold_db: f32,
    ratio: f32,
    knee_db: f32,
    makeup_db: f32,
) -> f32 {
    let r = ratio.max(1.0);
    let half_knee = knee_db.max(0.0) / 2.0;
    let over = in_db - threshold_db;
    let compressed = if half_knee > 0.0 && over.abs() < half_knee {
        let x = over + half_knee;
        in_db + (1.0 / r - 1.0) * x * x / (2.0 * knee_db)
    } else if over > 0.0 {
        threshold_db + over / r
    } else {
        in_db
    };
    compressed + makeup_db
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_frequency_axis_round_trips() {
        assert!(freq_to_x(20.0).abs() < 1e-6);
        assert!((freq_to_x(20_000.0) - 1.0).abs() < 1e-6);
        assert!((freq_to_x(632.5) - 0.5).abs() < 0.01);
        for f in [50.0_f32, 380.0, 3200.0, 10_000.0] {
            assert!((x_to_freq(freq_to_x(f)) - f).abs() <= 1.0, "{f}");
        }
    }

    #[test]
    fn gain_axis_maps_unity_to_center_and_clamps() {
        let h = 200.0;
        assert!((gain_to_y(0.0, h) - 100.0).abs() < 1e-6);
        assert!((y_to_gain(gain_to_y(6.0, h), h) - 6.0).abs() < 0.11);
        assert!((y_to_gain(-500.0, h) - EQ_RANGE_DB).abs() < 1e-6);
    }

    #[test]
    fn dynamics_transfer_curves_behave() {
        assert!((gate_transfer_db(-30.0, -40.0, 4.0) + 30.0).abs() < 1e-6);
        assert!((gate_transfer_db(-50.0, -40.0, 2.0) + 60.0).abs() < 1e-6);
        assert!((compressor_transfer_db(-10.0, -20.0, 2.0, 0.0, 0.0) + 15.0).abs() < 1e-6);
        assert!((compressor_transfer_db(-40.0, -20.0, 4.0, 6.0, 3.0) + 37.0).abs() < 1e-6);
    }

    #[test]
    fn every_preset_has_a_distinct_effect_kind() {
        let titles: std::collections::HashSet<&str> = effect_presets()
            .iter()
            .map(|(_, e)| effect_title(e))
            .collect();
        assert_eq!(titles.len(), effect_presets().len());
    }
}
