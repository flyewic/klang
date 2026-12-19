//! Pure-logic MIDI message routing, ADC jitter deadband, soft-takeover pickup, MIDI Learn,
//! and built-in hardware surface presets.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use klang_config::{
    DEFAULT_MIDI_IDLE_DEADBAND, MAX_MIDI_IDLE_DEADBAND, MidiActionConfig, MidiBindingConfig,
    MidiButtonModeConfig, MidiConfig, MidiTakeoverConfig, MidiTaperConfig,
};
use klang_protocol::{
    MidiAction, MidiBinding, MidiButtonMode, MidiControlRef, MidiInputMode, MidiInputSummary,
    MidiLearnState, MidiMatcher, MidiPresetInfo, MidiSurface, MidiTakeover, MidiTaper,
    ToggleAction,
};

use super::convert::{
    control_ref_from_config, control_ref_to_config, input_from_config, input_to_config,
    matcher_from_config, matcher_to_config, surface_from_config, surface_to_config,
    surface_to_config_with_description,
};

/// Normalized change per relative encoder tick (100 ticks sweep the full range).
const RELATIVE_STEP: f32 = 0.01;

/// Normalized proximity threshold (`0.0..=1.0`) for soft-takeover pickup to engage.
const PICKUP_TOLERANCE: f32 = 0.03;

/// Minimum 7-bit CC movement required to capture a continuous control during MIDI Learn.
const MIN_LEARN_THRESHOLD_U7: u8 = 3;

/// How long after MIDI last drove a parameter a software resync keeps its pickup and value.
///
/// Each MIDI write echoes back through PipeWire as a graph event, and the resulting snapshot
/// lags a moving fader, so treating it as an external edit would drop pickup mid-move.
const ACTIVE_CONTROL_WINDOW: Duration = Duration::from_millis(1500);

/// Decoded MIDI 1.0 channel voice message relevant to control surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum MidiMessage {
    /// Control Change (`channel: 0..=15`, `controller: 0..=127`, `value: 0..=127`).
    ControlChange {
        channel: u8,
        controller: u8,
        value: u8,
    },
    /// Note On (`channel: 0..=15`, `note: 0..=127`, `velocity: 1..=127`).
    NoteOn { channel: u8, note: u8, velocity: u8 },
    /// Note Off (`channel: 0..=15`, `note: 0..=127`, `velocity: 0..=127`).
    NoteOff { channel: u8, note: u8, velocity: u8 },
    /// Program Change (`channel: 0..=15`, `program: 0..=127`).
    ProgramChange { channel: u8, program: u8 },
    /// 14-bit Pitch Bend (`channel: 0..=15`, `value: -8192..=8191`).
    PitchBend { channel: u8, value: i16 },
}

impl MidiMessage {
    pub(crate) const fn matcher(self) -> MidiMatcher {
        match self {
            Self::ControlChange {
                channel,
                controller,
                ..
            } => MidiMatcher::Cc {
                channel,
                controller,
            },
            Self::NoteOn { channel, note, .. } | Self::NoteOff { channel, note, .. } => {
                MidiMatcher::Note { channel, note }
            }
            Self::ProgramChange { channel, .. } => MidiMatcher::ProgramChange { channel },
            Self::PitchBend { channel, .. } => MidiMatcher::PitchBend { channel },
        }
    }

    pub(crate) fn raw_value(self) -> i16 {
        match self {
            Self::ControlChange { value, .. } => i16::from(value),
            Self::NoteOn { velocity, .. } => i16::from(velocity),
            Self::NoteOff { .. } => 0,
            Self::ProgramChange { program, .. } => i16::from(program),
            Self::PitchBend { value, .. } => value,
        }
    }

    pub(crate) fn describe(self) -> String {
        let base = self.matcher().display_label();
        match self {
            Self::ControlChange { value, .. } => format!("{base} = {value}"),
            Self::NoteOn { velocity, .. } => format!("{base} on ({velocity})"),
            Self::NoteOff { .. } => format!("{base} off"),
            Self::ProgramChange { program, .. } => format!("{base} = {program}"),
            Self::PitchBend { value, .. } => format!("{base} = {value}"),
        }
    }
}

/// High-level action emitted by [`MidiRouter`] to be dispatched against `EngineHandle`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum MidiDispatch {
    SetGain {
        target: String,
        gain_db: f32,
    },
    SetPan {
        target: String,
        pan: f32,
    },
    SetMute {
        target: String,
        action: ToggleAction,
    },
    SetSolo {
        target: String,
        action: ToggleAction,
    },
    SetMono {
        target: String,
        action: ToggleAction,
    },
    SetDspBypass {
        target: String,
        slot_id: Option<String>,
        action: ToggleAction,
    },
    SetDspParam {
        target: String,
        slot_id: String,
        param: String,
        value: f32,
    },
    LoadProfile {
        name: String,
    },
    Undo,
    Redo,
}

/// Appends `dispatch` to `out`, collapsing consecutive continuous updates (`SetGain`, `SetPan`,
/// `SetDspParam`) for the same target to the latest value while preserving order across discrete
/// actions (mute, bypass, profile load, undo/redo).
pub(crate) fn push_coalesced_dispatch(out: &mut Vec<MidiDispatch>, dispatch: MidiDispatch) {
    if is_continuous_dispatch(&dispatch) {
        for existing in out.iter_mut().rev() {
            if !is_continuous_dispatch(existing) {
                break;
            }
            if same_continuous_target(existing, &dispatch) {
                *existing = dispatch;
                return;
            }
        }
    }
    out.push(dispatch);
}

const fn is_continuous_dispatch(dispatch: &MidiDispatch) -> bool {
    matches!(
        dispatch,
        MidiDispatch::SetGain { .. }
            | MidiDispatch::SetPan { .. }
            | MidiDispatch::SetDspParam { .. }
    )
}

fn same_continuous_target(a: &MidiDispatch, b: &MidiDispatch) -> bool {
    match (a, b) {
        (MidiDispatch::SetGain { target: ta, .. }, MidiDispatch::SetGain { target: tb, .. })
        | (MidiDispatch::SetPan { target: ta, .. }, MidiDispatch::SetPan { target: tb, .. }) => {
            ta == tb
        }
        (
            MidiDispatch::SetDspParam {
                target: ta,
                slot_id: sa,
                param: pa,
                ..
            },
            MidiDispatch::SetDspParam {
                target: tb,
                slot_id: sb,
                param: pb,
                ..
            },
        ) => ta == tb && sa == sb && pa == pb,
        _ => false,
    }
}

impl MidiDispatch {
    /// Whether the dispatch flips a mute/solo/mono state whose result is only known after the
    /// engine applies it.
    pub(crate) const fn is_toggle(&self) -> bool {
        matches!(
            self,
            Self::SetMute { .. } | Self::SetSolo { .. } | Self::SetMono { .. }
        )
    }
}

/// Result of routing one incoming [`MidiMessage`].
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MidiRouteResult {
    pub summary: MidiInputSummary,
    pub learned: bool,
    pub suppressed_jitter: bool,
    pub dispatches: Vec<MidiDispatch>,
    /// The message was a shift button that changed the active layer.
    pub layer_changed: bool,
}

#[derive(Debug, Clone, Copy)]
struct ContinuousSample {
    prev_norm: Option<f32>,
    norm: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ButtonEdge {
    Pressed,
    Released,
}

#[derive(Debug, Clone, Copy)]
enum ContinuousSampleOutcome {
    NotContinuous,
    FilteredDeadband,
    Sample(ContinuousSample),
}

#[derive(Debug, Clone, Copy)]
struct ContinuousState {
    last_raw: u8,
    active: bool,
    last_norm: f32,
}

#[derive(Debug, Clone)]
struct LearnSession {
    binding_id: Option<String>,
    action: Option<MidiAction>,
    baseline_u7: HashMap<(String, MidiMatcher), u8>,
}

enum LearnOutcome {
    NotCaptured,
    Captured(Option<String>),
}

/// Stateful MIDI router with ADC jitter deadband, soft-takeover pickup, and MIDI Learn.
#[derive(Debug)]
pub(crate) struct MidiRouter {
    idle_deadband: u8,
    bindings: Vec<MidiBinding>,
    continuous: HashMap<(String, MidiMatcher), ContinuousState>,
    software_gains: HashMap<String, f32>,
    software_pans: HashMap<String, f32>,
    software_dsp_params: HashMap<(String, String, String), f32>,
    picked_up: HashMap<String, bool>,
    /// When MIDI last confirmed a write, keyed by [`param_key`].
    last_driven: HashMap<String, Instant>,
    button_down: HashMap<(String, MidiMatcher), bool>,
    learn: Option<LearnSession>,
    next_id_seq: u64,
    surfaces: Vec<MidiSurface>,
    /// Optional descriptions of surfaces by ID (the protocol `MidiSurface` has no field for
    /// them, but `midi.toml` and shareable surface files do).
    surface_descriptions: HashMap<String, String>,
    layer: u8,
}

/// Consistent snapshot of router surface/binding state for rollback after a failed save.
#[derive(Debug, Clone)]
pub(crate) struct RouterSnapshot {
    surfaces: Vec<MidiSurface>,
    surface_descriptions: HashMap<String, String>,
    bindings: Vec<MidiBinding>,
}

impl MidiRouter {
    pub(crate) fn from_config(config: &MidiConfig) -> Self {
        let bindings: Vec<MidiBinding> = config.bindings.iter().map(binding_from_config).collect();
        let next_id_seq = next_binding_sequence(&bindings);
        let surface_descriptions: HashMap<String, String> = config
            .surfaces
            .iter()
            .filter_map(|s| s.description.as_ref().map(|d| (s.id.clone(), d.clone())))
            .collect();
        Self {
            idle_deadband: config.idle_deadband.min(MAX_MIDI_IDLE_DEADBAND),
            bindings,
            continuous: HashMap::new(),
            software_gains: HashMap::new(),
            software_pans: HashMap::new(),
            software_dsp_params: HashMap::new(),
            picked_up: HashMap::new(),
            last_driven: HashMap::new(),
            button_down: HashMap::new(),
            learn: None,
            next_id_seq,
            surfaces: config.surfaces.iter().map(surface_from_config).collect(),
            surface_descriptions,
            layer: 0,
        }
    }

    pub(crate) fn snapshot(&self) -> RouterSnapshot {
        RouterSnapshot {
            surfaces: self.surfaces.clone(),
            surface_descriptions: self.surface_descriptions.clone(),
            bindings: self.bindings.clone(),
        }
    }

    /// Restores a snapshot taken before a mutation whose persistence failed.
    pub(crate) fn restore(&mut self, snapshot: RouterSnapshot) {
        self.surfaces = snapshot.surfaces;
        self.surface_descriptions = snapshot.surface_descriptions;
        self.bindings = snapshot.bindings;
        self.next_id_seq = next_binding_sequence(&self.bindings);
        self.continuous.clear();
        self.picked_up.clear();
        self.button_down.clear();
        self.learn = None;
        self.layer = 0;
    }

    pub(crate) fn to_config(&self, enabled_ports: &[String]) -> MidiConfig {
        MidiConfig {
            enabled_ports: enabled_ports.to_vec(),
            idle_deadband: self.idle_deadband,
            bindings: self.bindings.iter().map(binding_to_config).collect(),
            surfaces: self
                .surfaces
                .iter()
                .map(|s| match self.surface_description(&s.id) {
                    Some(description) => surface_to_config_with_description(s, Some(description)),
                    None => surface_to_config(s),
                })
                .collect(),
        }
    }

    pub(crate) fn surface_description(&self, id: &str) -> Option<&str> {
        self.surface_descriptions.get(id).map(String::as_str)
    }

    pub(crate) fn set_surface_description(&mut self, id: &str, description: Option<String>) {
        match description {
            Some(description) => {
                self.surface_descriptions.insert(id.to_owned(), description);
            }
            None => {
                self.surface_descriptions.remove(id);
            }
        }
    }

    /// Live-monitor summary of a message, without routing it.
    pub(crate) fn summarize(
        port_id: &str,
        port_name: &str,
        message: MidiMessage,
    ) -> MidiInputSummary {
        MidiInputSummary {
            port_id: port_id.to_owned(),
            port_name: port_name.to_owned(),
            matcher: message.matcher(),
            value: message.raw_value(),
            summary: message.describe(),
            matched_binding_id: None,
        }
    }

    pub(crate) fn surfaces(&self) -> &[MidiSurface] {
        &self.surfaces
    }

    pub(crate) const fn layer(&self) -> u8 {
        self.layer
    }

    /// Inserts or replaces a surface, then re-syncs every binding attached to it: bindings keep
    /// their action but take the control's current matcher, device, and input mode. Bindings on
    /// controls that no longer exist (or are not learned yet) are detached from the surface and
    /// keep their last matcher.
    pub(crate) fn upsert_surface(&mut self, surface: &MidiSurface) {
        match self.surfaces.iter_mut().find(|s| s.id == surface.id) {
            Some(slot) => *slot = surface.clone(),
            None => self.surfaces.push(surface.clone()),
        }
        for binding in &mut self.bindings {
            let Some(r) = &binding.control else {
                continue;
            };
            if r.surface != surface.id {
                continue;
            }
            match surface
                .control(&r.control)
                .and_then(|c| c.matcher.map(|m| (c, m)))
            {
                Some((control, matcher)) => {
                    binding.matcher = matcher;
                    binding.device.clone_from(&surface.device);
                    binding.input = control.input;
                }
                None => binding.control = None,
            }
        }
        self.picked_up.clear();
        if surface.shift.is_none() {
            self.layer = 0;
        }
    }

    /// Replaces the bindings of one surface control on one layer with a single binding for
    /// `action` (or none when `action` is `None`). The control must exist and be learned for a
    /// binding to be created; otherwise the control is only cleared.
    pub(crate) fn assign_control(
        &mut self,
        control_ref: &MidiControlRef,
        layer: u8,
        action: Option<MidiAction>,
    ) {
        let removed: Vec<String> = self
            .bindings
            .iter()
            .filter(|b| b.layer == layer && b.control.as_ref() == Some(control_ref))
            .map(|b| b.id.clone())
            .collect();
        // Keep a label the user gave the control's previous binding on this layer.
        let label = self
            .bindings
            .iter()
            .find(|b| removed.contains(&b.id))
            .and_then(|b| b.label.clone());
        self.bindings.retain(|b| !removed.contains(&b.id));
        for id in &removed {
            self.picked_up.remove(id);
        }
        let Some(action) = action else {
            return;
        };
        let Some(surface) = self.surfaces.iter().find(|s| s.id == control_ref.surface) else {
            return;
        };
        let Some((control, matcher)) = surface
            .control(&control_ref.control)
            .and_then(|c| c.matcher.map(|m| (c, m)))
        else {
            return;
        };
        let binding = MidiBinding {
            id: String::new(),
            label,
            enabled: true,
            device: surface.device.clone(),
            matcher,
            action,
            control: Some(control_ref.clone()),
            layer,
            input: control.input,
        };
        let id = self.next_binding_id();
        self.bindings.push(MidiBinding { id, ..binding });
    }

    /// Removes a surface and detaches its bindings. Returns `false` if it did not exist.
    pub(crate) fn remove_surface(&mut self, id: &str) -> bool {
        let before = self.surfaces.len();
        self.surfaces.retain(|s| s.id != id);
        if self.surfaces.len() == before {
            return false;
        }
        self.surface_descriptions.remove(id);
        for binding in &mut self.bindings {
            if binding.control.as_ref().is_some_and(|r| r.surface == id) {
                binding.control = None;
            }
        }
        self.layer = 0;
        true
    }

    pub(crate) const fn idle_deadband(&self) -> u8 {
        self.idle_deadband
    }

    pub(crate) fn set_idle_deadband(&mut self, deadband: u8) {
        self.idle_deadband = deadband.min(MAX_MIDI_IDLE_DEADBAND);
    }

    pub(crate) fn bindings(&self) -> &[MidiBinding] {
        &self.bindings
    }

    pub(crate) fn learning_state(&self) -> Option<MidiLearnState> {
        self.learn.as_ref().map(|s| MidiLearnState {
            binding_id: s.binding_id.clone(),
            action: s.action.clone(),
        })
    }

    pub(crate) fn next_binding_id(&mut self) -> String {
        loop {
            let candidate = format!("midi-{}", self.next_id_seq);
            self.next_id_seq = self.next_id_seq.saturating_add(1);
            if !self.bindings.iter().any(|b| b.id == candidate) {
                return candidate;
            }
        }
    }

    pub(crate) fn add_binding(&mut self, binding: MidiBinding) -> MidiBinding {
        self.bindings.push(binding.clone());
        binding
    }

    pub(crate) fn update_binding(&mut self, updated: MidiBinding) -> Option<MidiBinding> {
        let slot = self.bindings.iter_mut().find(|b| b.id == updated.id)?;
        *slot = updated.clone();
        self.picked_up.remove(&updated.id);
        Some(updated)
    }

    pub(crate) fn remove_binding(&mut self, id: &str) -> bool {
        let before = self.bindings.len();
        self.bindings.retain(|b| b.id != id);
        if self.bindings.len() == before {
            false
        } else {
            self.picked_up.remove(id);
            if self
                .learn
                .as_ref()
                .is_some_and(|l| l.binding_id.as_deref() == Some(id))
            {
                self.learn = None;
            }
            true
        }
    }

    pub(crate) fn replace_bindings(&mut self, bindings: Vec<MidiBinding>) {
        self.bindings = bindings;
        self.next_id_seq = next_binding_sequence(&self.bindings);
        self.continuous.clear();
        self.picked_up.clear();
        self.button_down.clear();
        self.learn = None;
    }

    /// Marks all continuous controls as idle so the ADC jitter deadband re-engages.
    pub(crate) fn mark_all_idle(&mut self) {
        for state in self.continuous.values_mut() {
            state.active = false;
        }
    }

    /// Records a gain value confirmed by `klang-engine` for soft-takeover pickup comparison.
    pub(crate) fn confirm_gain(&mut self, target: &str, gain_db: f32) {
        self.software_gains.insert(target.to_owned(), gain_db);
        self.last_driven
            .insert(param_key("gain", target, "", ""), Instant::now());
    }

    /// Records a pan value confirmed by `klang-engine` for soft-takeover pickup comparison.
    pub(crate) fn confirm_pan(&mut self, target: &str, pan: f32) {
        self.software_pans.insert(target.to_owned(), pan);
        self.last_driven
            .insert(param_key("pan", target, "", ""), Instant::now());
    }

    /// Records a DSP parameter value confirmed by `klang-engine` for soft-takeover pickup.
    pub(crate) fn confirm_dsp_param(&mut self, target: &str, slot_id: &str, param: &str, val: f32) {
        self.software_dsp_params.insert(
            (target.to_owned(), slot_id.to_owned(), param.to_owned()),
            val,
        );
        self.last_driven
            .insert(param_key("dsp", target, slot_id, param), Instant::now());
    }

    pub(crate) fn start_learn(
        &mut self,
        binding_id: Option<String>,
        action: Option<MidiAction>,
    ) -> Result<(), String> {
        if let Some(ref id) = binding_id {
            if !self.bindings.iter().any(|b| b.id == *id) {
                return Err(format!("unknown MIDI binding id {id:?}"));
            }
        } else if action.is_none() {
            return Err("midi.learn_start requires either binding_id or action".to_owned());
        }
        self.learn = Some(LearnSession {
            binding_id,
            action,
            baseline_u7: HashMap::new(),
        });
        Ok(())
    }

    pub(crate) fn cancel_learn(&mut self) {
        self.learn = None;
    }

    /// Replaces the software-side values used for soft-takeover pickup.
    ///
    /// Pickup is only reset for bindings whose value changed outside MIDI. Parameters MIDI drove
    /// within [`ACTIVE_CONTROL_WINDOW`] keep both their pickup and their confirmed value.
    pub(crate) fn sync_software_state(
        &mut self,
        gains: HashMap<String, f32>,
        pans: HashMap<String, f32>,
        dsp_params: HashMap<(String, String, String), f32>,
    ) {
        self.sync_software_state_at(gains, pans, dsp_params, Instant::now());
    }

    pub(crate) fn sync_software_state_at(
        &mut self,
        mut gains: HashMap<String, f32>,
        mut pans: HashMap<String, f32>,
        mut dsp_params: HashMap<(String, String, String), f32>,
        now: Instant,
    ) {
        self.last_driven
            .retain(|_, at| now.saturating_duration_since(*at) < ACTIVE_CONTROL_WINDOW);
        for (key, value) in &self.software_gains {
            if self
                .last_driven
                .contains_key(&param_key("gain", key, "", ""))
            {
                gains.insert(key.clone(), *value);
            }
        }
        for (key, value) in &self.software_pans {
            if self
                .last_driven
                .contains_key(&param_key("pan", key, "", ""))
            {
                pans.insert(key.clone(), *value);
            }
        }
        for ((t, s, p), value) in &self.software_dsp_params {
            if self.last_driven.contains_key(&param_key("dsp", t, s, p)) {
                dsp_params.insert((t.clone(), s.clone(), p.clone()), *value);
            }
        }

        let mut stale_bindings = Vec::new();
        for binding in &self.bindings {
            let diverged = match &binding.action {
                MidiAction::Gain { target, .. } => {
                    value_diverged(self.software_gains.get(target), gains.get(target), 0.05)
                }
                MidiAction::Pan { target, .. } => {
                    value_diverged(self.software_pans.get(target), pans.get(target), 0.005)
                }
                MidiAction::DspParam {
                    target,
                    slot_id,
                    param,
                    min,
                    max,
                    ..
                } => {
                    let key = (target.clone(), slot_id.clone(), param.clone());
                    let eps = ((*max - *min).abs() * 0.005).max(1e-3);
                    value_diverged(
                        self.software_dsp_params.get(&key),
                        dsp_params.get(&key),
                        eps,
                    )
                }
                MidiAction::Mute { .. }
                | MidiAction::Solo { .. }
                | MidiAction::Mono { .. }
                | MidiAction::DspBypass { .. }
                | MidiAction::LoadProfile { .. }
                | MidiAction::Undo
                | MidiAction::Redo => false,
            };
            if diverged {
                stale_bindings.push(binding.id.clone());
            }
        }
        for id in stale_bindings {
            self.picked_up.remove(&id);
        }
        self.software_gains = gains;
        self.software_pans = pans;
        self.software_dsp_params = dsp_params;
    }

    #[expect(
        clippy::too_many_lines,
        reason = "learn, shift, and routing stages of one message"
    )]
    pub(crate) fn handle_message(
        &mut self,
        port_id: &str,
        port_name: &str,
        message: MidiMessage,
    ) -> MidiRouteResult {
        let matcher = message.matcher();

        if let LearnOutcome::Captured(learned_id) = self.try_handle_learn(port_name, message) {
            return MidiRouteResult {
                summary: MidiInputSummary {
                    port_id: port_id.to_owned(),
                    port_name: port_name.to_owned(),
                    matcher,
                    value: message.raw_value(),
                    summary: message.describe(),
                    matched_binding_id: learned_id,
                },
                learned: true,
                suppressed_jitter: false,
                dispatches: Vec::new(),
                layer_changed: false,
            };
        }

        // If learning is active but the message did not cross the threshold yet, do not fire
        // bindings while the user is calibrating.
        if self.learn.is_some() {
            return MidiRouteResult {
                summary: MidiInputSummary {
                    port_id: port_id.to_owned(),
                    port_name: port_name.to_owned(),
                    matcher,
                    value: message.raw_value(),
                    summary: message.describe(),
                    matched_binding_id: None,
                },
                learned: false,
                suppressed_jitter: false,
                dispatches: Vec::new(),
                layer_changed: false,
            };
        }

        // A surface's shift button switches layers and never fires bindings itself.
        if let Some(layer_changed) = self.try_handle_shift(port_name, message) {
            return MidiRouteResult {
                summary: MidiInputSummary {
                    port_id: port_id.to_owned(),
                    port_name: port_name.to_owned(),
                    matcher,
                    value: message.raw_value(),
                    summary: message.describe(),
                    matched_binding_id: None,
                },
                learned: false,
                suppressed_jitter: false,
                dispatches: Vec::new(),
                layer_changed,
            };
        }

        let layer = self.layer;
        let matching_indices: Vec<usize> = self
            .bindings
            .iter()
            .enumerate()
            .filter_map(|(idx, b)| {
                let device_ok = b
                    .device
                    .as_deref()
                    .is_none_or(|d| d.eq_ignore_ascii_case(port_name));
                (b.enabled && device_ok && b.layer == layer && b.matcher == matcher).then_some(idx)
            })
            .collect();

        // Compute continuous sample (including idle ADC deadband) and button edge once per
        // incoming message so multiple bindings on the same physical control see identical
        // `prev_norm`/`norm` and press/release transitions. Relative encoders bypass the
        // absolute sampler: their messages are increments, not positions.
        let has_continuous = matching_indices.iter().any(|&idx| {
            self.bindings.get(idx).is_some_and(|b| {
                is_continuous_action(&b.action)
                    && !matches!(b.input, MidiInputMode::Relative { .. })
            })
        });
        let continuous_outcome = if has_continuous {
            self.sample_continuous(port_name, matcher, message)
        } else {
            ContinuousSampleOutcome::NotContinuous
        };
        let suppressed_jitter = matches!(
            continuous_outcome,
            ContinuousSampleOutcome::FilteredDeadband
        );
        let continuous_sample = match continuous_outcome {
            ContinuousSampleOutcome::Sample(s) => Some(s),
            ContinuousSampleOutcome::NotContinuous | ContinuousSampleOutcome::FilteredDeadband => {
                None
            }
        };

        let has_button = matching_indices.iter().any(|&idx| {
            self.bindings
                .get(idx)
                .is_some_and(|b| !is_continuous_action(&b.action))
        });
        let button_edge = if has_button {
            self.eval_button_edge(port_name, matcher, message)
        } else {
            None
        };

        let mut dispatches = Vec::new();
        let mut first_matched_id = None;
        for idx in matching_indices {
            let Some(binding) = self.bindings.get(idx).cloned() else {
                continue;
            };
            if first_matched_id.is_none() {
                first_matched_id = Some(binding.id.clone());
            }
            if let Some(dispatch) =
                self.eval_binding(&binding, continuous_sample, button_edge, message)
            {
                dispatches.push(dispatch);
            }
        }

        MidiRouteResult {
            summary: MidiInputSummary {
                port_id: port_id.to_owned(),
                port_name: port_name.to_owned(),
                matcher,
                value: message.raw_value(),
                summary: message.describe(),
                matched_binding_id: first_matched_id,
            },
            learned: false,
            suppressed_jitter,
            dispatches,
            layer_changed: false,
        }
    }

    /// Updates the active layer if `message` comes from a surface's shift button. Returns
    /// `Some(changed)` when the message was a shift button (consumed), `None` otherwise.
    fn try_handle_shift(&mut self, port_name: &str, message: MidiMessage) -> Option<bool> {
        let matcher = message.matcher();
        let input = self.surfaces.iter().find_map(|s| {
            let device_ok = s
                .device
                .as_deref()
                .is_none_or(|d| d.eq_ignore_ascii_case(port_name));
            let shift = s.control(s.shift.as_deref()?)?;
            (device_ok && shift.matcher == Some(matcher)).then_some(shift.input)
        })?;
        let pressed = match message {
            MidiMessage::ControlChange { value, .. } => value >= 64,
            MidiMessage::NoteOn { velocity, .. } => velocity > 0,
            MidiMessage::NoteOff { .. } => false,
            MidiMessage::ProgramChange { .. } | MidiMessage::PitchBend { .. } => return None,
        };
        let next = if input == MidiInputMode::Latching {
            // A latching shift flips on every message (each physical press).
            u8::from(self.layer == 0)
        } else {
            u8::from(pressed)
        };
        if next == self.layer {
            return Some(false);
        }
        self.layer = next;
        // Faders must be picked up again: the new layer's targets sit elsewhere.
        self.picked_up.clear();
        Some(true)
    }

    fn try_handle_learn(&mut self, port_name: &str, message: MidiMessage) -> LearnOutcome {
        let Some(session) = self.learn.as_mut() else {
            return LearnOutcome::NotCaptured;
        };
        let is_continuous = match (&session.binding_id, &session.action) {
            (Some(id), _) => self
                .bindings
                .iter()
                .find(|b| b.id == *id)
                .is_some_and(|b| is_continuous_action(&b.action)),
            (None, Some(action)) => is_continuous_action(action),
            (None, None) => false,
        };

        let matcher = message.matcher();
        let threshold = self.idle_deadband.max(MIN_LEARN_THRESHOLD_U7);
        let triggered = if is_continuous {
            match message {
                MidiMessage::ControlChange { value, .. } => {
                    let key = (port_name.to_owned(), matcher);
                    let baseline = *session.baseline_u7.entry(key).or_insert(value);
                    value.abs_diff(baseline) >= threshold
                }
                MidiMessage::PitchBend { .. } => true,
                MidiMessage::NoteOn { .. }
                | MidiMessage::NoteOff { .. }
                | MidiMessage::ProgramChange { .. } => false,
            }
        } else {
            match message {
                MidiMessage::ControlChange { value, .. } => value >= 64,
                MidiMessage::NoteOn { velocity, .. } => velocity > 0,
                MidiMessage::ProgramChange { .. } => true,
                MidiMessage::NoteOff { .. } | MidiMessage::PitchBend { .. } => false,
            }
        };

        if !triggered {
            return LearnOutcome::NotCaptured;
        }

        let Some(finished) = self.learn.take() else {
            return LearnOutcome::NotCaptured;
        };
        if let Some(id) = finished.binding_id {
            let mut control_ref = None;
            if let Some(binding) = self.bindings.iter_mut().find(|b| b.id == id) {
                binding.matcher = matcher;
                binding.device = Some(port_name.to_owned());
                control_ref.clone_from(&binding.control);
            }
            if let Some(r) = control_ref {
                let device_changed = self
                    .surfaces
                    .iter_mut()
                    .find(|s| s.id == r.surface)
                    .and_then(|surface| {
                        let control = surface.controls.iter_mut().find(|c| c.id == r.control)?;
                        control.matcher = Some(matcher);
                        control.confirmed = true;
                        let changed = surface.device.as_deref() != Some(port_name);
                        surface.device = Some(port_name.to_owned());
                        Some(changed)
                    });
                if let Some(surface_device_changed) = device_changed {
                    for sibling in &mut self.bindings {
                        if sibling.control.as_ref() == Some(&r) {
                            sibling.matcher = matcher;
                            sibling.device = Some(port_name.to_owned());
                            self.picked_up.remove(&sibling.id);
                        } else if surface_device_changed
                            && sibling
                                .control
                                .as_ref()
                                .is_some_and(|c| c.surface == r.surface)
                        {
                            sibling.device = Some(port_name.to_owned());
                            self.picked_up.remove(&sibling.id);
                        }
                    }
                } else if let Some(binding) = self.bindings.iter_mut().find(|b| b.id == id) {
                    // The referenced control disappeared; keep the binding alive detached.
                    binding.control = None;
                }
            }
            self.picked_up.remove(&id);
            LearnOutcome::Captured(Some(id))
        } else if let Some(action) = finished.action {
            let id = self.next_binding_id();
            let binding = MidiBinding {
                id: id.clone(),
                label: None,
                enabled: true,
                device: Some(port_name.to_owned()),
                matcher,
                action,
                control: None,
                layer: self.layer,
                input: MidiInputMode::Absolute,
            };
            self.bindings.push(binding);
            LearnOutcome::Captured(Some(id))
        } else {
            LearnOutcome::Captured(None)
        }
    }

    #[expect(clippy::too_many_lines, reason = "one arm per action and input mode")]
    fn eval_binding(
        &mut self,
        binding: &MidiBinding,
        continuous_sample: Option<ContinuousSample>,
        button_edge: Option<ButtonEdge>,
        message: MidiMessage,
    ) -> Option<MidiDispatch> {
        let relative_ticks = match (binding.input, message) {
            (MidiInputMode::Relative { encoding }, MidiMessage::ControlChange { value, .. }) => {
                Some(encoding.decode(value))
            }
            _ => None,
        };
        // A hardware-latching button sends "on" and "off" on alternate presses, so for
        // toggle/trigger actions every message is a press.
        let button_edge = match (binding.input, message) {
            (
                MidiInputMode::Latching,
                MidiMessage::ControlChange { .. }
                | MidiMessage::NoteOn { .. }
                | MidiMessage::NoteOff { .. },
            ) if action_mode(&binding.action) != Some(MidiButtonMode::Momentary) => {
                Some(ButtonEdge::Pressed)
            }
            _ => button_edge,
        };
        match &binding.action {
            MidiAction::Gain {
                target,
                min_db,
                max_db,
                taper,
                takeover,
            } => {
                let lo = min_db.min(*max_db);
                let hi = min_db.max(*max_db);
                let soft_norm = self
                    .software_gains
                    .get(target)
                    .map(|&db| invert_gain_taper(*taper, lo, hi, db));
                let norm = if let Some(ticks) = relative_ticks {
                    if ticks == 0 {
                        return None;
                    }
                    let current = soft_norm.unwrap_or(0.75);
                    (current + f32::from(ticks) * RELATIVE_STEP).clamp(0.0, 1.0)
                } else {
                    let sample = continuous_sample?;
                    self.eval_pickup(&binding.id, sample, *takeover, soft_norm)?
                };
                let gain_db = if norm <= 0.0 && lo <= -60.0 {
                    klang_protocol::Decibels::MIN_FLOOR.get()
                } else {
                    evaluate_gain_taper(*taper, lo, hi, norm)
                        .clamp(klang_protocol::Decibels::MIN_FLOOR.get(), 18.0)
                };
                if relative_ticks.is_some() {
                    // Encoders step from the last value they produced, without waiting for
                    // the engine round-trip.
                    self.software_gains.insert(target.clone(), gain_db);
                }
                Some(MidiDispatch::SetGain {
                    target: target.clone(),
                    gain_db,
                })
            }
            MidiAction::Pan { target, takeover } => {
                let soft_norm = self
                    .software_pans
                    .get(target)
                    .map(|&p| f32::midpoint(p, 1.0).clamp(0.0, 1.0));
                let norm = if let Some(ticks) = relative_ticks {
                    if ticks == 0 {
                        return None;
                    }
                    let current = soft_norm.unwrap_or(0.5);
                    (current + f32::from(ticks) * RELATIVE_STEP).clamp(0.0, 1.0)
                } else {
                    let sample = continuous_sample?;
                    self.eval_pickup(&binding.id, sample, *takeover, soft_norm)?
                };
                let pan = (norm * 2.0 - 1.0).clamp(-1.0, 1.0);
                if relative_ticks.is_some() {
                    self.software_pans.insert(target.clone(), pan);
                }
                Some(MidiDispatch::SetPan {
                    target: target.clone(),
                    pan,
                })
            }
            MidiAction::Mute { target, mode } => {
                let action = eval_button_action(button_edge?, *mode)?;
                Some(MidiDispatch::SetMute {
                    target: target.clone(),
                    action,
                })
            }
            MidiAction::Solo { target, mode } => {
                let action = eval_button_action(button_edge?, *mode)?;
                Some(MidiDispatch::SetSolo {
                    target: target.clone(),
                    action,
                })
            }
            MidiAction::Mono { target, mode } => {
                let action = eval_button_action(button_edge?, *mode)?;
                Some(MidiDispatch::SetMono {
                    target: target.clone(),
                    action,
                })
            }
            MidiAction::DspBypass {
                target,
                slot_id,
                mode,
            } => {
                let action = eval_button_action(button_edge?, *mode)?;
                Some(MidiDispatch::SetDspBypass {
                    target: target.clone(),
                    slot_id: slot_id.clone(),
                    action,
                })
            }
            MidiAction::DspParam {
                target,
                slot_id,
                param,
                min,
                max,
                takeover,
            } => {
                let span = *max - *min;
                let key = (target.clone(), slot_id.clone(), param.clone());
                let soft_norm = self.software_dsp_params.get(&key).and_then(|&v| {
                    (span.abs() > 1e-6).then(|| ((v - *min) / span).clamp(0.0, 1.0))
                });
                let norm = if let Some(ticks) = relative_ticks {
                    if ticks == 0 {
                        return None;
                    }
                    let current = soft_norm.unwrap_or(0.5);
                    (current + f32::from(ticks) * RELATIVE_STEP).clamp(0.0, 1.0)
                } else {
                    let sample = continuous_sample?;
                    self.eval_pickup(&binding.id, sample, *takeover, soft_norm)?
                };
                let value = *min + norm * span;
                if relative_ticks.is_some() {
                    self.software_dsp_params.insert(key, value);
                }
                Some(MidiDispatch::SetDspParam {
                    target: target.clone(),
                    slot_id: slot_id.clone(),
                    param: param.clone(),
                    value,
                })
            }
            MidiAction::LoadProfile { name } => (button_edge? == ButtonEdge::Pressed)
                .then(|| MidiDispatch::LoadProfile { name: name.clone() }),
            MidiAction::Undo => (button_edge? == ButtonEdge::Pressed).then_some(MidiDispatch::Undo),
            MidiAction::Redo => (button_edge? == ButtonEdge::Pressed).then_some(MidiDispatch::Redo),
        }
    }

    fn sample_continuous(
        &mut self,
        port_name: &str,
        matcher: MidiMatcher,
        message: MidiMessage,
    ) -> ContinuousSampleOutcome {
        let key = (port_name.to_owned(), matcher);
        match message {
            MidiMessage::ControlChange { value, .. } => {
                let norm = f32::from(value) / 127.0;
                if let Some(state) = self.continuous.get_mut(&key) {
                    let diff = value.abs_diff(state.last_raw);
                    let at_endpoint = value == 0 || value == 127;
                    if !state.active && (diff == 0 || (!at_endpoint && diff < self.idle_deadband)) {
                        return ContinuousSampleOutcome::FilteredDeadband;
                    }
                    let prev = state.last_norm;
                    state.last_raw = value;
                    state.active = true;
                    state.last_norm = norm;
                    ContinuousSampleOutcome::Sample(ContinuousSample {
                        prev_norm: Some(prev),
                        norm,
                    })
                } else {
                    self.continuous.insert(
                        key,
                        ContinuousState {
                            last_raw: value,
                            active: true,
                            last_norm: norm,
                        },
                    );
                    ContinuousSampleOutcome::Sample(ContinuousSample {
                        prev_norm: None,
                        norm,
                    })
                }
            }
            MidiMessage::PitchBend { value, .. } => {
                let norm = ((f32::from(value) + 8192.0) / 16383.0).clamp(0.0, 1.0);
                ContinuousSampleOutcome::Sample(ContinuousSample {
                    prev_norm: None,
                    norm,
                })
            }
            MidiMessage::NoteOn { .. }
            | MidiMessage::NoteOff { .. }
            | MidiMessage::ProgramChange { .. } => ContinuousSampleOutcome::NotContinuous,
        }
    }

    fn eval_pickup(
        &mut self,
        binding_id: &str,
        sample: ContinuousSample,
        takeover: MidiTakeover,
        software_norm: Option<f32>,
    ) -> Option<f32> {
        if takeover == MidiTakeover::Pickup
            && let Some(soft) = software_norm
        {
            let already_picked = self.picked_up.get(binding_id).copied().unwrap_or(false);
            if !already_picked {
                let close = (sample.norm - soft).abs() <= PICKUP_TOLERANCE;
                let crossed = sample.prev_norm.is_some_and(|prev| {
                    (prev <= soft && sample.norm >= soft) || (prev >= soft && sample.norm <= soft)
                });
                if !close && !crossed {
                    return None;
                }
                self.picked_up.insert(binding_id.to_owned(), true);
            }
        }
        Some(sample.norm)
    }

    fn eval_button_edge(
        &mut self,
        port_name: &str,
        matcher: MidiMatcher,
        message: MidiMessage,
    ) -> Option<ButtonEdge> {
        let pressed = match message {
            MidiMessage::ControlChange { value, .. } => value >= 64,
            MidiMessage::NoteOn { velocity, .. } => velocity > 0,
            MidiMessage::NoteOff { .. } => false,
            MidiMessage::ProgramChange { .. } => return Some(ButtonEdge::Pressed),
            MidiMessage::PitchBend { .. } => return None,
        };
        let key = (port_name.to_owned(), matcher);
        let was_down = self.button_down.get(&key).copied().unwrap_or(false);
        if pressed == was_down {
            return None;
        }
        self.button_down.insert(key, pressed);
        Some(if pressed {
            ButtonEdge::Pressed
        } else {
            ButtonEdge::Released
        })
    }
}

const fn eval_button_action(edge: ButtonEdge, mode: MidiButtonMode) -> Option<ToggleAction> {
    match mode {
        MidiButtonMode::Toggle | MidiButtonMode::Trigger => match edge {
            ButtonEdge::Pressed => Some(ToggleAction::Toggle),
            ButtonEdge::Released => None,
        },
        MidiButtonMode::Momentary => Some(match edge {
            ButtonEdge::Pressed => ToggleAction::Enable,
            ButtonEdge::Released => ToggleAction::Disable,
        }),
    }
}

fn param_key(kind: &str, target: &str, slot_id: &str, param: &str) -> String {
    format!("{kind}\u{1f}{target}\u{1f}{slot_id}\u{1f}{param}")
}

fn value_diverged(prev: Option<&f32>, next: Option<&f32>, eps: f32) -> bool {
    match (prev, next) {
        (Some(&a), Some(&b)) => (a - b).abs() > eps,
        (None, None) => false,
        (Some(_), None) | (None, Some(_)) => true,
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
        | MidiAction::DspParam { .. }
        | MidiAction::LoadProfile { .. }
        | MidiAction::Undo
        | MidiAction::Redo => None,
    }
}

pub(crate) const fn is_continuous_action(action: &MidiAction) -> bool {
    matches!(
        action,
        MidiAction::Gain { .. } | MidiAction::Pan { .. } | MidiAction::DspParam { .. }
    )
}

/// Evaluates a gain taper curve for normalized `t` in `0.0..=1.0`.
pub(crate) fn evaluate_gain_taper(taper: MidiTaper, min_db: f32, max_db: f32, t: f32) -> f32 {
    let clamped = t.clamp(0.0, 1.0);
    match taper {
        MidiTaper::AudioDb => {
            let shaped = 1.0 - (1.0 - clamped).powi(2);
            min_db + (max_db - min_db) * shaped
        }
        MidiTaper::Linear => min_db + (max_db - min_db) * clamped,
    }
}

/// Inverts a gain taper curve to normalized `0.0..=1.0` for soft-takeover pickup comparison.
pub(crate) fn invert_gain_taper(taper: MidiTaper, min_db: f32, max_db: f32, gain_db: f32) -> f32 {
    let span = max_db - min_db;
    if span.abs() <= 1e-4 {
        return 0.0;
    }
    let frac = ((gain_db - min_db) / span).clamp(0.0, 1.0);
    match taper {
        MidiTaper::AudioDb => 1.0 - (1.0 - frac).sqrt(),
        MidiTaper::Linear => frac,
    }
}

/// Built-in hardware controller presets advertised in `MidiState::presets`.
pub(crate) fn available_presets() -> Vec<MidiPresetInfo> {
    vec![MidiPresetInfo {
        id: "sz-minicontrol".to_owned(),
        name: "SubZero MiniControl".to_owned(),
        description: "Maps faders (CC 3..11), knobs (CC 14..22), and mute buttons (CC 23..31) to your channels.".to_owned(),
    }]
}

/// Builds bindings for a named built-in controller preset mapped onto `virtual_channels`
/// `(id, label)` pairs.
#[expect(clippy::too_many_lines, reason = "one literal table per preset")]
pub(crate) fn build_preset(
    preset_id: &str,
    virtual_channels: &[(String, String)],
) -> Option<Vec<MidiBinding>> {
    match preset_id {
        "sz-minicontrol" => {
            let fallback = [
                ("mic", "Mic"),
                ("desktop", "Desktop"),
                ("comms", "Comms"),
                ("media", "Media"),
            ];
            let targets: Vec<(String, String)> = if virtual_channels.is_empty() {
                fallback
                    .iter()
                    .map(|(id, label)| ((*id).to_owned(), (*label).to_owned()))
                    .collect()
            } else {
                virtual_channels.iter().take(9).cloned().collect()
            };

            let mut out = Vec::with_capacity(targets.len() * 3);
            let mut seq = 1_u64;
            for (idx, (id, label)) in targets.into_iter().enumerate() {
                let Ok(offset) = u8::try_from(idx) else {
                    break;
                };
                out.push(MidiBinding {
                    id: format!("midi-{seq}"),
                    label: Some(format!("{label} Fader")),
                    enabled: true,
                    device: None,
                    matcher: MidiMatcher::Cc {
                        channel: 0,
                        controller: 3 + offset,
                    },
                    action: MidiAction::Gain {
                        target: id.clone(),
                        min_db: -60.0,
                        max_db: 12.0,
                        taper: MidiTaper::AudioDb,
                        takeover: MidiTakeover::Immediate,
                    },
                    control: None,
                    layer: 0,
                    input: MidiInputMode::Absolute,
                });
                seq += 1;
                out.push(MidiBinding {
                    id: format!("midi-{seq}"),
                    label: Some(format!("{label} Pan")),
                    enabled: true,
                    device: None,
                    matcher: MidiMatcher::Cc {
                        channel: 0,
                        controller: 14 + offset,
                    },
                    action: MidiAction::Pan {
                        target: id.clone(),
                        takeover: MidiTakeover::Pickup,
                    },
                    control: None,
                    layer: 0,
                    input: MidiInputMode::Absolute,
                });
                seq += 1;
                out.push(MidiBinding {
                    id: format!("midi-{seq}"),
                    label: Some(format!("{label} Mute")),
                    enabled: true,
                    device: None,
                    matcher: MidiMatcher::Cc {
                        channel: 0,
                        controller: 23 + offset,
                    },
                    action: MidiAction::Mute {
                        target: id,
                        mode: MidiButtonMode::Toggle,
                    },
                    control: None,
                    layer: 0,
                    input: MidiInputMode::Absolute,
                });
                seq += 1;
            }
            // Transport Rew (CC 47) -> Undo, FF (CC 48) -> Redo (verified on SZ-MINICONTROL).
            out.push(MidiBinding {
                id: format!("midi-{seq}"),
                label: Some("Undo (Rew)".to_owned()),
                enabled: true,
                device: None,
                matcher: MidiMatcher::Cc {
                    channel: 0,
                    controller: 47,
                },
                action: MidiAction::Undo,
                control: None,
                layer: 0,
                input: MidiInputMode::Absolute,
            });
            seq += 1;
            out.push(MidiBinding {
                id: format!("midi-{seq}"),
                label: Some("Redo (FF)".to_owned()),
                enabled: true,
                device: None,
                matcher: MidiMatcher::Cc {
                    channel: 0,
                    controller: 48,
                },
                action: MidiAction::Redo,
                control: None,
                layer: 0,
                input: MidiInputMode::Absolute,
            });
            Some(out)
        }
        _ => None,
    }
}

fn next_binding_sequence(bindings: &[MidiBinding]) -> u64 {
    let max_existing = bindings
        .iter()
        .filter_map(|b| b.id.strip_prefix("midi-"))
        .filter_map(|n| n.parse::<u64>().ok())
        .max()
        .unwrap_or(0);
    max_existing.saturating_add(1)
}

pub(crate) fn binding_from_config(cfg: &MidiBindingConfig) -> MidiBinding {
    MidiBinding {
        id: cfg.id.clone(),
        label: cfg.label.clone(),
        enabled: cfg.enabled,
        device: cfg.device.clone(),
        matcher: matcher_from_config(cfg.matcher),
        control: cfg.control.as_ref().map(control_ref_from_config),
        layer: cfg.layer,
        input: input_from_config(cfg.input),
        action: match &cfg.action {
            MidiActionConfig::Gain {
                target,
                min_db,
                max_db,
                taper,
                takeover,
            } => MidiAction::Gain {
                target: target.clone(),
                min_db: *min_db,
                max_db: *max_db,
                taper: match taper {
                    MidiTaperConfig::AudioDb => MidiTaper::AudioDb,
                    MidiTaperConfig::Linear => MidiTaper::Linear,
                },
                takeover: match takeover {
                    MidiTakeoverConfig::Pickup => MidiTakeover::Pickup,
                    MidiTakeoverConfig::Immediate => MidiTakeover::Immediate,
                },
            },
            MidiActionConfig::Pan { target, takeover } => MidiAction::Pan {
                target: target.clone(),
                takeover: match takeover {
                    MidiTakeoverConfig::Pickup => MidiTakeover::Pickup,
                    MidiTakeoverConfig::Immediate => MidiTakeover::Immediate,
                },
            },
            MidiActionConfig::Mute { target, mode } => MidiAction::Mute {
                target: target.clone(),
                mode: button_mode_from_config(*mode),
            },
            MidiActionConfig::Solo { target, mode } => MidiAction::Solo {
                target: target.clone(),
                mode: button_mode_from_config(*mode),
            },
            MidiActionConfig::Mono { target, mode } => MidiAction::Mono {
                target: target.clone(),
                mode: button_mode_from_config(*mode),
            },
            MidiActionConfig::DspBypass {
                target,
                slot_id,
                mode,
            } => MidiAction::DspBypass {
                target: target.clone(),
                slot_id: slot_id.clone(),
                mode: button_mode_from_config(*mode),
            },
            MidiActionConfig::DspParam {
                target,
                slot_id,
                param,
                min,
                max,
                takeover,
            } => MidiAction::DspParam {
                target: target.clone(),
                slot_id: slot_id.clone(),
                param: param.clone(),
                min: *min,
                max: *max,
                takeover: match takeover {
                    MidiTakeoverConfig::Pickup => MidiTakeover::Pickup,
                    MidiTakeoverConfig::Immediate => MidiTakeover::Immediate,
                },
            },
            MidiActionConfig::LoadProfile { name } => {
                MidiAction::LoadProfile { name: name.clone() }
            }
            MidiActionConfig::Undo => MidiAction::Undo,
            MidiActionConfig::Redo => MidiAction::Redo,
        },
    }
}

pub(crate) fn binding_to_config(binding: &MidiBinding) -> MidiBindingConfig {
    MidiBindingConfig {
        id: binding.id.clone(),
        label: binding.label.clone(),
        enabled: binding.enabled,
        device: binding.device.clone(),
        matcher: matcher_to_config(binding.matcher),
        control: binding.control.as_ref().map(control_ref_to_config),
        layer: binding.layer,
        input: input_to_config(binding.input),
        action: match &binding.action {
            MidiAction::Gain {
                target,
                min_db,
                max_db,
                taper,
                takeover,
            } => MidiActionConfig::Gain {
                target: target.clone(),
                min_db: *min_db,
                max_db: *max_db,
                taper: match taper {
                    MidiTaper::AudioDb => MidiTaperConfig::AudioDb,
                    MidiTaper::Linear => MidiTaperConfig::Linear,
                },
                takeover: match takeover {
                    MidiTakeover::Pickup => MidiTakeoverConfig::Pickup,
                    MidiTakeover::Immediate => MidiTakeoverConfig::Immediate,
                },
            },
            MidiAction::Pan { target, takeover } => MidiActionConfig::Pan {
                target: target.clone(),
                takeover: match takeover {
                    MidiTakeover::Pickup => MidiTakeoverConfig::Pickup,
                    MidiTakeover::Immediate => MidiTakeoverConfig::Immediate,
                },
            },
            MidiAction::Mute { target, mode } => MidiActionConfig::Mute {
                target: target.clone(),
                mode: button_mode_to_config(*mode),
            },
            MidiAction::Solo { target, mode } => MidiActionConfig::Solo {
                target: target.clone(),
                mode: button_mode_to_config(*mode),
            },
            MidiAction::Mono { target, mode } => MidiActionConfig::Mono {
                target: target.clone(),
                mode: button_mode_to_config(*mode),
            },
            MidiAction::DspBypass {
                target,
                slot_id,
                mode,
            } => MidiActionConfig::DspBypass {
                target: target.clone(),
                slot_id: slot_id.clone(),
                mode: button_mode_to_config(*mode),
            },
            MidiAction::DspParam {
                target,
                slot_id,
                param,
                min,
                max,
                takeover,
            } => MidiActionConfig::DspParam {
                target: target.clone(),
                slot_id: slot_id.clone(),
                param: param.clone(),
                min: *min,
                max: *max,
                takeover: match takeover {
                    MidiTakeover::Pickup => MidiTakeoverConfig::Pickup,
                    MidiTakeover::Immediate => MidiTakeoverConfig::Immediate,
                },
            },
            MidiAction::LoadProfile { name } => {
                MidiActionConfig::LoadProfile { name: name.clone() }
            }
            MidiAction::Undo => MidiActionConfig::Undo,
            MidiAction::Redo => MidiActionConfig::Redo,
        },
    }
}

const fn button_mode_from_config(mode: MidiButtonModeConfig) -> MidiButtonMode {
    match mode {
        MidiButtonModeConfig::Toggle => MidiButtonMode::Toggle,
        MidiButtonModeConfig::Momentary => MidiButtonMode::Momentary,
        MidiButtonModeConfig::Trigger => MidiButtonMode::Trigger,
    }
}

const fn button_mode_to_config(mode: MidiButtonMode) -> MidiButtonModeConfig {
    match mode {
        MidiButtonMode::Toggle => MidiButtonModeConfig::Toggle,
        MidiButtonMode::Momentary => MidiButtonModeConfig::Momentary,
        MidiButtonMode::Trigger => MidiButtonModeConfig::Trigger,
    }
}

pub(crate) fn validate_binding(binding: &MidiBinding) -> Result<(), String> {
    let cfg = MidiConfig {
        enabled_ports: Vec::new(),
        idle_deadband: DEFAULT_MIDI_IDLE_DEADBAND,
        bindings: vec![binding_to_config(binding)],
        surfaces: Vec::new(),
    };
    cfg.validate().map_err(|e| e.to_string())
}

pub(crate) fn validate_action(action: &MidiAction) -> Result<(), String> {
    let probe = MidiBinding {
        id: "probe".to_owned(),
        label: None,
        enabled: true,
        device: None,
        matcher: MidiMatcher::Cc {
            channel: 0,
            controller: 0,
        },
        action: action.clone(),
        control: None,
        layer: 0,
        input: MidiInputMode::Absolute,
    };
    validate_binding(&probe)
}

#[cfg(test)]
mod tests;
