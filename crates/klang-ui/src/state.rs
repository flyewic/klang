//! Pure protocol-backed UI state and outbound command queue for `klang-ui`.

use std::collections::{BTreeMap, HashMap, HashSet};

use klang_protocol::{
    AddMidiBindingParams, AppStreamInfo, DaemonSnapshot, Decibels, DspEffectParams, DspSlot,
    EqBand, EqFilterKind, HistoryEntry, LinkId, LinkInfo, MeterRecord, MidiAction, MidiBinding,
    MidiLearnState, MidiState, NodeId, NodeInfo, NodeKind, Pan, PortDirection, PortId, PortInfo,
    ProfileSummary, Revision, RoutingRule, TelemetryFrame, VirtualNodeInfo, VirtualNodeKind,
};

use crate::theme::ThemeMode;

/// Primary navigation view in the Klang desktop window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ActiveView {
    /// Channel strip mixer console, device rack, and docked effects drawer.
    #[default]
    Mixer,
    /// Free-form PipeWire node graph with port-level wiring.
    Patchbay,
    /// MIDI controller devices, mappings table, and MIDI Learn.
    Midi,
    /// Appearance, profiles, routing rules, history, and daemon info.
    Settings,
}

/// Channel strip layout density preset.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum StripDensity {
    /// Narrow strips for high channel counts (no dB scale, pan, or app list).
    Compact,
    /// Balanced default strip width.
    #[default]
    Standard,
    /// Wide broadcast-style strips with gain-reduction meters.
    Broadcast,
}

impl StripDensity {
    /// Pixel width of a single mixer channel strip.
    pub const fn strip_width(self) -> f32 {
        match self {
            Self::Compact => 108.0,
            Self::Standard => 124.0,
            Self::Broadcast => 152.0,
        }
    }

    /// Whether strips show the dB scale, pan slider, and assigned apps.
    pub const fn roomy(self) -> bool {
        !matches!(self, Self::Compact)
    }

    /// Display label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Compact => "Compact",
            Self::Standard => "Standard",
            Self::Broadcast => "Broadcast",
        }
    }
}

/// How the patchbay draws a node's audio ports.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum PortGrouping {
    /// One port per channel (`FL`, `FR`, ...) with one wire per PipeWire link.
    #[default]
    Channels,
    /// One port per direction; parallel channel links collapse into a single wire.
    Bundled,
}

/// Presentation-only patchbay state: node positions and port grouping.
#[derive(Debug, Clone, Default)]
pub struct PatchbayState {
    /// Top-left canvas position per node, assigned by auto-layout and moved by dragging.
    pub positions: HashMap<NodeId, (f32, f32)>,
    /// Port display mode.
    pub grouping: PortGrouping,
    /// Chain (`dsp.*` target) to scroll into view on the next patchbay frame.
    pub reveal: Option<String>,
}

/// Outbound user intent emitted by UI widgets and dispatched over `klang-client` by `klang-gui`.
#[derive(Debug, Clone, PartialEq)]
pub enum UiCommand {
    /// Set mixer gain on a virtual ID or PipeWire node ID string.
    SetGain {
        /// Target virtual ID or numeric node ID.
        target: String,
        /// Target gain in dB.
        gain_db: f32,
    },
    /// Set stereo balance on a virtual strip.
    SetPan {
        /// Target virtual ID.
        target: String,
        /// Balance in `[-1.0, 1.0]`.
        pan: f32,
    },
    /// Toggle mute on a target.
    ToggleMute {
        /// Target virtual ID or numeric node ID.
        target: String,
    },
    /// Toggle solo on a virtual strip.
    ToggleSolo {
        /// Target virtual ID.
        target: String,
    },
    /// Toggle mono sum on a virtual strip.
    ToggleMono {
        /// Target virtual ID.
        target: String,
    },
    /// Create a new virtual sink or source.
    CreateVirtual {
        /// Logical slug ID.
        id: String,
        /// Display label.
        label: String,
        /// Sink or source.
        kind: VirtualNodeKind,
    },
    /// Delete a virtual node.
    DeleteVirtual {
        /// Logical slug ID.
        id: String,
    },
    /// Rename a virtual node (`virtual.update` with a new label).
    RenameVirtual {
        /// Logical slug ID.
        id: String,
        /// New display label (trimmed, non-empty).
        label: String,
    },
    /// Append a DSP effect to a virtual node.
    AddEffect {
        /// Target virtual ID or device `node.name`.
        target: String,
        /// Effect parameters.
        effect: DspEffectParams,
        /// Zero-based insertion index; `None` appends.
        index: Option<usize>,
    },
    /// Replace the parameters of an existing DSP slot.
    UpdateEffect {
        /// Target virtual ID.
        target: String,
        /// Slot ID.
        slot_id: String,
        /// Replacement parameters.
        effect: DspEffectParams,
    },
    /// Reorder a virtual node's DSP chain.
    ReorderEffects {
        /// Target virtual ID.
        target: String,
        /// Complete desired slot order.
        slot_ids: Vec<String>,
    },
    /// Toggle bypass on a single DSP slot.
    ToggleEffectBypass {
        /// Target virtual ID.
        target: String,
        /// Slot ID.
        slot_id: String,
    },
    /// Remove a DSP slot from a virtual node.
    RemoveEffect {
        /// Target virtual ID.
        target: String,
        /// Slot ID.
        slot_id: String,
    },
    /// Move an application stream onto a virtual or hardware node.
    AssignApp {
        /// Application stream node ID.
        app_node: NodeId,
        /// Target virtual ID or numeric node ID.
        target: String,
    },
    /// Link two nodes, letting `klangd` match channels automatically.
    LinkNodes {
        /// Output node ID.
        output_node: NodeId,
        /// Input node ID.
        input_node: NodeId,
    },
    /// Remove all links between two nodes.
    UnlinkNodes {
        /// Output node ID.
        output_node: NodeId,
        /// Input node ID.
        input_node: NodeId,
    },
    /// Remove a single link by ID.
    UnlinkLink(LinkId),
    /// Remove a persistent auto-routing rule.
    RemoveRule {
        /// Rule ID.
        id: String,
    },
    /// Load a saved profile by name.
    LoadProfile {
        /// Profile name.
        name: String,
    },
    /// Save the active state to a profile name.
    SaveProfile {
        /// Profile name.
        name: String,
    },
    /// Undo the most recent transaction.
    Undo,
    /// Redo the most recently undone transaction.
    Redo,
    /// Start or stop listening to a MIDI input port.
    SetMidiPortEnabled {
        /// Port ID (e.g. `"20:0"`).
        port_id: String,
        /// Whether `klangd` should listen to the port.
        enabled: bool,
    },
    /// Create a new MIDI binding.
    AddMidiBinding(AddMidiBindingParams),
    /// Replace an existing MIDI binding (matched by `id`).
    UpdateMidiBinding(MidiBinding),
    /// Delete a MIDI binding.
    RemoveMidiBinding {
        /// Binding ID.
        id: String,
    },
    /// Start MIDI Learn: re-learn `binding_id`, or learn a new binding for `action`.
    StartMidiLearn {
        /// Existing binding to re-learn.
        binding_id: Option<String>,
        /// Action for a brand-new binding when `binding_id` is `None`.
        action: Option<MidiAction>,
    },
    /// Cancel the active MIDI Learn session.
    CancelMidiLearn,
    /// Set the idle ADC jitter deadband in 7-bit ticks (`0..=16`).
    SetMidiDeadband(u8),
    /// Load a built-in controller preset by ID.
    LoadMidiPreset {
        /// Preset ID (e.g. `"sz-minicontrol"`).
        preset: String,
    },
    /// Request live FFT telemetry for the selected node (or `None` to stop FFT).
    InspectFft(Option<NodeId>),
    /// Force a full state refresh from `klangd`.
    Refresh,
}

/// What the effects drawer edits: a channel's chain or a hardware device's (device FX).
#[derive(Debug, Clone, Copy)]
pub(crate) struct FxTarget<'s> {
    /// `dsp.*` target: a virtual node ID or a device `node.name`.
    pub id: &'s str,
    /// Display label.
    pub label: &'s str,
    /// PipeWire node whose meters and FFT belong to the chain.
    pub node_id: Option<NodeId>,
    /// Ordered effect chain.
    pub dsp_chain: &'s [DspSlot],
}

/// A hardware device with its console short label (`A1`, `A2` for outputs, `I1` for inputs).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Device<'s> {
    /// PipeWire node.
    pub node: &'s NodeInfo,
    /// Short console label.
    pub short: &'static str,
}

const OUTPUT_LABELS: [&str; 8] = ["A1", "A2", "A3", "A4", "A5", "A6", "A7", "A8"];
const INPUT_LABELS: [&str; 8] = ["I1", "I2", "I3", "I4", "I5", "I6", "I7", "I8"];

/// Complete client-side UI state rendered by [`crate::KlangApp`].
#[derive(Debug, Clone)]
pub struct UiState {
    /// Whether connected to a live `klangd` instance.
    pub connected: bool,
    /// Reported `klangd` version string.
    pub daemon_version: String,
    /// Active PipeWire sample rate in Hz.
    pub sample_rate_hz: u32,
    /// Active PipeWire quantum in frames.
    pub quantum: u32,
    /// Authoritative daemon revision.
    pub revision: Revision,
    /// Active profile name, if any.
    pub active_profile: Option<String>,
    /// Available profiles on disk.
    pub profiles: Vec<ProfileSummary>,
    /// Klang-managed virtual sinks and sources.
    pub virtual_nodes: Vec<VirtualNodeInfo>,
    /// All known PipeWire graph nodes.
    pub nodes: Vec<NodeInfo>,
    /// All known PipeWire audio ports.
    pub ports: Vec<PortInfo>,
    /// Active PipeWire links.
    pub links: Vec<LinkInfo>,
    /// Application playback streams and their routing targets.
    pub apps: Vec<AppStreamInfo>,
    /// Stored auto-routing rules.
    pub rules: Vec<RoutingRule>,
    /// Latest stereo Peak/RMS/GR meter reading per PipeWire node ID.
    pub meters: HashMap<NodeId, MeterRecord>,
    /// Currently inspected FFT node ID.
    pub fft_node_id: Option<NodeId>,
    /// Latest log-spaced FFT magnitudes in dBFS for `fft_node_id`.
    pub fft_bins: Vec<f32>,
    /// Recent undo history entries.
    pub history: Vec<HistoryEntry>,
    /// Active top-level view.
    pub view: ActiveView,
    /// Mixer strip density.
    pub density: StripDensity,
    /// Active theme mode.
    pub theme_mode: ThemeMode,
    /// Currently selected virtual node ID (strip highlight and effects drawer target).
    pub selected_virtual_id: Option<String>,
    /// Whether the docked effects drawer is open.
    pub dsp_drawer_open: bool,
    /// Hardware device (`node.name`) whose device FX the drawer edits; `None` means the
    /// selected channel's effects.
    pub fx_device: Option<String>,
    /// Index of the effect shown in the drawer.
    pub selected_dsp_slot: usize,
    /// Index of the selected Parametric EQ band.
    pub selected_eq_band: usize,
    /// Patchbay node positions and port grouping.
    pub patchbay: PatchbayState,
    /// Optional status/error toast banner.
    pub toast: Option<String>,
    /// Queued outbound commands awaiting dispatch to `klangd`.
    pub pending_commands: Vec<UiCommand>,
    /// Channel whose name is being edited inline, if any.
    pub renaming: Option<RenameDraft>,
    /// Live MIDI subsystem state (devices, bindings, learn session, last input).
    pub midi: MidiState,
    /// MIDI binding whose label is being edited inline (`id` is the binding ID), if any.
    pub midi_renaming: Option<RenameDraft>,
    next_virtual_seq: u32,
}

/// An in-progress inline rename of a virtual channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameDraft {
    /// Logical slug ID of the channel being renamed.
    pub id: String,
    /// Text currently in the name field.
    pub draft: String,
    /// Whether the name field has held focus, so losing it later commits the edit.
    pub had_focus: bool,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            connected: false,
            daemon_version: env!("CARGO_PKG_VERSION").to_owned(),
            sample_rate_hz: 48_000,
            quantum: 256,
            revision: Revision::default(),
            active_profile: None,
            profiles: Vec::new(),
            virtual_nodes: Vec::new(),
            nodes: Vec::new(),
            ports: Vec::new(),
            links: Vec::new(),
            apps: Vec::new(),
            rules: Vec::new(),
            meters: HashMap::new(),
            fft_node_id: None,
            fft_bins: Vec::new(),
            history: Vec::new(),
            view: ActiveView::Mixer,
            density: StripDensity::Standard,
            theme_mode: ThemeMode::DarkDiscord,
            selected_virtual_id: None,
            dsp_drawer_open: false,
            fx_device: None,
            selected_dsp_slot: 0,
            selected_eq_band: 0,
            patchbay: PatchbayState::default(),
            toast: None,
            pending_commands: Vec::new(),
            renaming: None,
            midi: MidiState::default(),
            midi_renaming: None,
            next_virtual_seq: 1,
        }
    }
}

impl UiState {
    /// Queues an outbound [`UiCommand`] and applies continuous edits (gain, pan, effect
    /// parameters) optimistically so drags track the pointer before `klangd` confirms.
    pub fn push_command(&mut self, cmd: UiCommand) {
        self.apply_optimistic(&cmd);
        self.pending_commands.push(cmd);
    }

    /// Drains all queued outbound [`UiCommand`]s.
    pub fn drain_commands(&mut self) -> Vec<UiCommand> {
        std::mem::take(&mut self.pending_commands)
    }

    fn apply_optimistic(&mut self, cmd: &UiCommand) {
        match cmd {
            UiCommand::SetGain { target, gain_db } => {
                let Ok(db) = Decibels::new(*gain_db) else {
                    return;
                };
                if let Some(v) = self.virtual_nodes.iter_mut().find(|n| n.id == *target) {
                    v.gain_db = db;
                } else if let Ok(raw) = target.parse::<u32>()
                    && let Some(n) = self.nodes.iter_mut().find(|n| n.id.0 == raw)
                {
                    n.gain_db = db;
                }
            }
            UiCommand::SetPan { target, pan } => {
                if let Ok(p) = Pan::new(*pan)
                    && let Some(v) = self.virtual_nodes.iter_mut().find(|n| n.id == *target)
                {
                    v.pan = p;
                }
            }
            UiCommand::UpdateEffect {
                target,
                slot_id,
                effect,
            } => {
                if let Some(slot) = self
                    .chain_mut(target)
                    .and_then(|c| c.iter_mut().find(|s| s.slot_id == *slot_id))
                {
                    slot.effect = effect.clone();
                }
            }
            UiCommand::ReorderEffects { target, slot_ids } => {
                // Reorder now so a dragged effect node does not jump back until klangd confirms.
                if let Some(chain) = self.chain_mut(target)
                    && chain.len() == slot_ids.len()
                {
                    chain.sort_by_key(|s| slot_ids.iter().position(|id| *id == s.slot_id));
                }
            }
            UiCommand::RenameVirtual { id, label } => {
                if let Some(v) = self.virtual_nodes.iter_mut().find(|v| v.id == *id) {
                    v.label.clone_from(label);
                }
            }
            UiCommand::SetMidiPortEnabled { port_id, enabled } => {
                if let Some(p) = self.midi.ports.iter_mut().find(|p| p.id == *port_id) {
                    p.enabled = *enabled;
                }
            }
            UiCommand::UpdateMidiBinding(binding) => {
                if let Some(b) = self.midi.bindings.iter_mut().find(|b| b.id == binding.id) {
                    b.clone_from(binding);
                }
            }
            UiCommand::RemoveMidiBinding { id } => {
                self.midi.bindings.retain(|b| b.id != *id);
                if self
                    .midi
                    .learning
                    .as_ref()
                    .is_some_and(|l| l.binding_id.as_deref() == Some(id.as_str()))
                {
                    self.midi.learning = None;
                }
            }
            UiCommand::StartMidiLearn { binding_id, action } => {
                self.midi.learning = Some(MidiLearnState {
                    binding_id: binding_id.clone(),
                    action: action.clone(),
                });
            }
            UiCommand::CancelMidiLearn => self.midi.learning = None,
            UiCommand::SetMidiDeadband(ticks) => self.midi.idle_deadband = (*ticks).min(16),
            UiCommand::ToggleMute { .. }
            | UiCommand::AddMidiBinding(_)
            | UiCommand::LoadMidiPreset { .. }
            | UiCommand::ToggleSolo { .. }
            | UiCommand::ToggleMono { .. }
            | UiCommand::CreateVirtual { .. }
            | UiCommand::DeleteVirtual { .. }
            | UiCommand::AddEffect { .. }
            | UiCommand::ToggleEffectBypass { .. }
            | UiCommand::RemoveEffect { .. }
            | UiCommand::AssignApp { .. }
            | UiCommand::LinkNodes { .. }
            | UiCommand::UnlinkNodes { .. }
            | UiCommand::UnlinkLink(_)
            | UiCommand::RemoveRule { .. }
            | UiCommand::LoadProfile { .. }
            | UiCommand::SaveProfile { .. }
            | UiCommand::Undo
            | UiCommand::Redo
            | UiCommand::InspectFft(_)
            | UiCommand::Refresh => {}
        }
    }

    /// Applies an incoming binary [`TelemetryFrame`] to meter bars and FFT bins.
    pub fn apply_telemetry(&mut self, frame: TelemetryFrame) {
        for m in frame.meters {
            self.meters.insert(m.node_id, m);
        }
        if self.dsp_drawer_open && self.fft_node_id.is_some() && !frame.fft_bins.is_empty() {
            self.fft_bins = frame.fft_bins;
        }
    }

    /// Generates a unique virtual node slug ID that does not collide with existing strips
    /// or rapidly queued creations.
    pub fn next_unique_virtual_id(&mut self, prefix: &str) -> String {
        loop {
            let candidate = format!("{prefix}-{}", self.next_virtual_seq);
            self.next_virtual_seq = self.next_virtual_seq.saturating_add(1);
            if !self.virtual_nodes.iter().any(|n| n.id == candidate) {
                return candidate;
            }
        }
    }

    /// Applies a full [`DaemonSnapshot`] fetched from `klangd`.
    pub fn apply_snapshot(&mut self, snap: DaemonSnapshot) {
        self.connected = true;
        self.sample_rate_hz = snap.status.sample_rate;
        self.quantum = snap.status.quantum;
        self.revision = snap.revision;
        self.active_profile = snap.status.active_profile;
        self.nodes = snap.nodes;
        self.links = snap.links;
        self.virtual_nodes = snap.virtual_nodes;
        self.apps = snap.apps;
        self.rules = snap.rules;
        self.profiles = snap.profiles;

        let valid_ids: HashSet<NodeId> = self
            .nodes
            .iter()
            .map(|n| n.id)
            .chain(self.virtual_nodes.iter().filter_map(|v| v.node_id))
            .collect();
        self.meters.retain(|id, _| valid_ids.contains(id));
        self.patchbay
            .positions
            .retain(|id, _| valid_ids.contains(id));

        // Reconcile drawer selection and FFT subscription against the updated graph.
        if let Some(device) = self.fx_device.clone() {
            if let Some(node) = self.nodes.iter().find(|n| n.name == device) {
                let (node_id, chain_len) = (node.id, node.dsp_chain.len());
                if self.dsp_drawer_open && self.fft_node_id != Some(node_id) {
                    self.fft_node_id = Some(node_id);
                    self.fft_bins.clear();
                    self.push_command(UiCommand::InspectFft(Some(node_id)));
                }
                if self.selected_dsp_slot >= chain_len {
                    self.selected_dsp_slot = chain_len.saturating_sub(1);
                }
            } else {
                self.fx_device = None;
                self.close_dsp_drawer();
            }
        } else if let Some(selected_id) = self.selected_virtual_id.clone() {
            if let Some(node) = self.virtual_nodes.iter().find(|n| n.id == selected_id) {
                let chain_len = node.dsp_chain.len();
                if self.dsp_drawer_open && self.fft_node_id != node.node_id {
                    self.fft_node_id = node.node_id;
                    self.fft_bins.clear();
                    self.push_command(UiCommand::InspectFft(node.node_id));
                }
                if self.selected_dsp_slot >= chain_len {
                    self.selected_dsp_slot = chain_len.saturating_sub(1);
                }
            } else {
                self.close_dsp_drawer();
            }
        }
    }

    /// Replaces the known PipeWire port list (fetched alongside each snapshot).
    pub fn apply_ports(&mut self, ports: Vec<PortInfo>) {
        self.ports = ports;
    }

    /// Starts editing `virtual_id`'s name inline, seeded with its current label.
    pub fn begin_rename(&mut self, virtual_id: &str) {
        let draft = self
            .virtual_nodes
            .iter()
            .find(|v| v.id == virtual_id)
            .map_or_else(String::new, |v| v.label.clone());
        self.renaming = Some(RenameDraft {
            id: virtual_id.to_owned(),
            draft,
            had_focus: false,
        });
    }

    /// Ends the inline rename, queueing [`UiCommand::RenameVirtual`] when the trimmed draft is
    /// non-empty and differs from the current label.
    pub fn commit_rename(&mut self) {
        let Some(r) = self.renaming.take() else {
            return;
        };
        let label = r.draft.trim().to_owned();
        let changed = self
            .virtual_nodes
            .iter()
            .any(|v| v.id == r.id && v.label != label);
        if !label.is_empty() && changed {
            self.push_command(UiCommand::RenameVirtual { id: r.id, label });
        }
    }

    /// Ends the inline rename without changing anything.
    pub fn cancel_rename(&mut self) {
        self.renaming = None;
    }

    /// Replaces the live MIDI state (fetched alongside snapshots and on `midi` events).
    pub fn apply_midi(&mut self, midi: MidiState) {
        if let Some(r) = &self.midi_renaming
            && !midi.bindings.iter().any(|b| b.id == r.id)
        {
            self.midi_renaming = None;
        }
        self.midi = midi;
    }

    /// Starts editing a MIDI binding's label inline, seeded with its current label.
    pub fn begin_midi_rename(&mut self, binding_id: &str) {
        let draft = self
            .midi
            .bindings
            .iter()
            .find(|b| b.id == binding_id)
            .and_then(|b| b.label.clone())
            .unwrap_or_default();
        self.midi_renaming = Some(RenameDraft {
            id: binding_id.to_owned(),
            draft,
            had_focus: false,
        });
    }

    /// Ends the inline MIDI label edit, queueing [`UiCommand::UpdateMidiBinding`] when the
    /// trimmed label changed (an empty label clears it).
    pub fn commit_midi_rename(&mut self) {
        let Some(r) = self.midi_renaming.take() else {
            return;
        };
        let label = r.draft.trim();
        let label = (!label.is_empty()).then(|| label.to_owned());
        if let Some(b) = self.midi.bindings.iter().find(|b| b.id == r.id)
            && b.label != label
        {
            let mut next = b.clone();
            next.label = label;
            self.push_command(UiCommand::UpdateMidiBinding(next));
        }
    }

    /// Whether a text field (channel or MIDI mapping name) currently owns the keyboard.
    pub fn editing_text(&self) -> bool {
        self.renaming.is_some() || self.midi_renaming.is_some()
    }

    /// Closes the effects drawer, keeps the strip selected, and stops any FFT subscription.
    pub fn close_dsp_drawer(&mut self) {
        self.dsp_drawer_open = false;
        self.fft_bins.clear();
        if self.fft_node_id.is_some() {
            self.fft_node_id = None;
            self.push_command(UiCommand::InspectFft(None));
        }
    }

    /// Returns the currently selected [`VirtualNodeInfo`], if any.
    pub fn selected_virtual(&self) -> Option<&VirtualNodeInfo> {
        let id = self.selected_virtual_id.as_deref()?;
        self.virtual_nodes.iter().find(|n| n.id == id)
    }

    /// The effect chain behind a `dsp.*` target: a virtual node ID or a device `node.name`.
    fn chain_mut(&mut self, target: &str) -> Option<&mut Vec<DspSlot>> {
        if let Some(v) = self.virtual_nodes.iter_mut().find(|n| n.id == target) {
            return Some(&mut v.dsp_chain);
        }
        self.nodes
            .iter_mut()
            .find(|n| n.name == target)
            .map(|n| &mut n.dsp_chain)
    }

    /// Opens the effects panel on any chain (`dsp.*` target: virtual ID or device `node.name`).
    pub fn open_chain(&mut self, target: &str) {
        if self.virtual_nodes.iter().any(|v| v.id == target) {
            self.select_virtual_for_dsp(target);
        } else {
            self.open_device_fx(target);
        }
    }

    /// Opens the effects panel on any chain with `slot` selected.
    pub fn open_fx(&mut self, target: &str, slot: usize) {
        self.open_chain(target);
        if self.selected_dsp_slot != slot {
            self.selected_dsp_slot = slot;
            self.selected_eq_band = 0;
        }
    }

    /// What the effects drawer edits: the device whose FX are open, else the selected channel.
    pub(crate) fn fx_target(&self) -> Option<FxTarget<'_>> {
        if let Some(name) = self.fx_device.as_deref() {
            let node = self.nodes.iter().find(|n| n.name == name)?;
            return Some(FxTarget {
                id: &node.name,
                label: &node.label,
                node_id: Some(node.id),
                dsp_chain: &node.dsp_chain,
            });
        }
        self.selected_virtual().map(|v| FxTarget {
            id: &v.id,
            label: &v.label,
            node_id: v.node_id,
            dsp_chain: &v.dsp_chain,
        })
    }

    /// Opens the effects drawer on a hardware device's FX (by `node.name`).
    pub fn open_device_fx(&mut self, device: &str) {
        if self.fx_device.as_deref() != Some(device) {
            self.selected_dsp_slot = 0;
            self.selected_eq_band = 0;
        }
        self.fx_device = Some(device.to_owned());
        self.dsp_drawer_open = true;
        let node_id = self.nodes.iter().find(|n| n.name == device).map(|n| n.id);
        if self.fft_node_id != node_id {
            self.fft_node_id = node_id;
            self.fft_bins.clear();
            self.push_command(UiCommand::InspectFft(node_id));
        }
    }

    /// Selects a strip without opening the effects drawer.
    pub fn select_virtual(&mut self, virtual_id: &str) {
        if self.fx_device.is_some() && self.dsp_drawer_open {
            // Selecting a channel moves an open drawer from the device to that channel.
            self.fx_device = None;
            self.selected_virtual_id = None;
        }
        if self.selected_virtual_id.as_deref() != Some(virtual_id) {
            self.selected_virtual_id = Some(virtual_id.to_owned());
            self.selected_dsp_slot = 0;
            self.selected_eq_band = 0;
            if self.dsp_drawer_open {
                self.select_virtual_for_dsp(virtual_id);
            }
        }
    }

    /// Opens the effects drawer for `virtual_id` and requests live FFT telemetry for its node.
    pub fn select_virtual_for_dsp(&mut self, virtual_id: &str) {
        if self.fx_device.take().is_some()
            || self.selected_virtual_id.as_deref() != Some(virtual_id)
        {
            self.selected_dsp_slot = 0;
            self.selected_eq_band = 0;
        }
        self.selected_virtual_id = Some(virtual_id.to_owned());
        self.dsp_drawer_open = true;
        let node_id = self
            .virtual_nodes
            .iter()
            .find(|n| n.id == virtual_id)
            .and_then(|n| n.node_id);
        if self.fft_node_id != node_id {
            self.fft_node_id = node_id;
            self.fft_bins.clear();
            self.push_command(UiCommand::InspectFft(node_id));
        }
    }

    /// Hardware playback devices (not Klang-managed) with `A1`, `A2`, ... labels.
    pub(crate) fn hardware_outputs(&self) -> Vec<Device<'_>> {
        self.hardware(NodeKind::Sink, &OUTPUT_LABELS)
    }

    /// Hardware capture devices (not Klang-managed) with `I1`, `I2`, ... labels.
    pub(crate) fn hardware_inputs(&self) -> Vec<Device<'_>> {
        self.hardware(NodeKind::Source, &INPUT_LABELS)
    }

    fn hardware(&self, kind: NodeKind, labels: &[&'static str]) -> Vec<Device<'_>> {
        self.nodes
            .iter()
            .filter(|n| !n.klang_managed && n.kind == kind)
            .enumerate()
            .map(|(i, node)| Device {
                node,
                short: labels.get(i).copied().unwrap_or("·"),
            })
            .collect()
    }

    /// Whether any PipeWire link connects `output` to `input`.
    pub(crate) fn is_linked(&self, output: NodeId, input: NodeId) -> bool {
        self.links
            .iter()
            .any(|l| l.output_node == output && l.input_node == input)
    }

    /// Builds a deterministic, realistic demo console for headless visual tests and offline preview.
    pub fn demo_console() -> Self {
        let mut state = Self {
            connected: true,
            daemon_version: "0.2.0".to_owned(),
            revision: Revision(14),
            active_profile: Some("streaming".to_owned()),
            profiles: ["default", "streaming", "gaming"]
                .into_iter()
                .map(|name| ProfileSummary {
                    name: name.to_owned(),
                    active: name == "streaming",
                })
                .collect(),
            ..Self::default()
        };
        state.virtual_nodes = demo::virtual_nodes();
        state.nodes = demo::nodes();
        state.ports = demo::ports(&state);
        state.links = demo::links(&state.ports);
        state.apps = demo::apps();
        state.rules = demo::rules();
        state.meters = demo::meters();
        state.fft_node_id = Some(NodeId(101));
        state.fft_bins = demo::fft_bins();
        state.midi = demo::midi();
        state
    }
}

/// Deterministic fixture data for [`UiState::demo_console`].
mod demo {
    use super::{
        AppStreamInfo, BTreeMap, Decibels, DspEffectParams, DspSlot, EqBand, EqFilterKind, HashMap,
        LinkId, LinkInfo, MeterRecord, MidiState, NodeId, NodeInfo, NodeKind, Pan, PortDirection,
        PortId, PortInfo, RoutingRule, UiState, VirtualNodeInfo, VirtualNodeKind,
    };

    fn db(v: f32) -> Decibels {
        Decibels::new(v).unwrap_or(Decibels::ZERO)
    }

    fn strip(
        id: &str,
        node: u32,
        label: &str,
        kind: VirtualNodeKind,
        color: &str,
        gain: f32,
        dsp_chain: Vec<DspSlot>,
    ) -> VirtualNodeInfo {
        VirtualNodeInfo {
            id: id.to_owned(),
            node_id: Some(NodeId(node)),
            label: label.to_owned(),
            kind,
            channels: 2,
            color: Some(color.to_owned()),
            gain_db: db(gain),
            pan: Pan::CENTER,
            muted: false,
            solo: false,
            mono: false,
            sends: BTreeMap::new(),
            dsp_chain,
        }
    }

    fn band(kind: EqFilterKind, freq_hz: f32, gain: f32, q: f32) -> EqBand {
        EqBand {
            enabled: true,
            kind,
            freq_hz,
            gain_db: db(gain),
            q,
        }
    }

    fn slot(id: &str, effect: DspEffectParams) -> DspSlot {
        DspSlot {
            slot_id: id.to_owned(),
            bypassed: false,
            effect,
        }
    }

    pub(super) fn virtual_nodes() -> Vec<VirtualNodeInfo> {
        use VirtualNodeKind::{Sink, Source};
        let eq = DspEffectParams::ParametricEq {
            preamp_db: db(-3.0),
            bands: vec![
                band(EqFilterKind::LowShelf, 90.0, 3.0, 0.71),
                band(EqFilterKind::Peaking, 2_800.0, -3.0, 1.4),
                band(EqFilterKind::HighShelf, 10_000.0, 1.5, 0.71),
            ],
        };
        let comp = DspEffectParams::Compressor {
            threshold_db: db(-20.0),
            ratio: 4.0,
            knee_db: 6.0,
            attack_ms: 8.0,
            release_ms: 90.0,
            makeup_db: db(3.0),
        };
        let mic_eq = DspEffectParams::ParametricEq {
            preamp_db: db(-1.5),
            bands: vec![
                band(EqFilterKind::HighPass, 80.0, 0.0, 0.71),
                band(EqFilterKind::Peaking, 220.0, -2.0, 1.0),
                band(EqFilterKind::Peaking, 3_200.0, 2.8, 1.4),
                band(EqFilterKind::Notch, 6_800.0, 0.0, 4.0),
                band(EqFilterKind::HighShelf, 12_000.0, 1.0, 0.71),
            ],
        };
        let mut mic = strip(
            "mic",
            104,
            "Mic",
            Source,
            "rose",
            0.0,
            vec![
                slot(
                    "ns-1",
                    DspEffectParams::NoiseSuppression {
                        vad_threshold: 0.5,
                        mix: 1.0,
                    },
                ),
                slot(
                    "gate-1",
                    DspEffectParams::NoiseGate {
                        threshold_db: db(-42.0),
                        ratio: 6.0,
                        attack_ms: 2.0,
                        hold_ms: 40.0,
                        release_ms: 120.0,
                    },
                ),
                slot("eq-2", mic_eq),
                slot(
                    "comp-2",
                    DspEffectParams::Compressor {
                        threshold_db: db(-18.0),
                        ratio: 3.0,
                        knee_db: 6.0,
                        attack_ms: 10.0,
                        release_ms: 120.0,
                        makeup_db: db(2.0),
                    },
                ),
            ],
        );
        mic.mono = true;
        vec![
            strip(
                "desktop",
                101,
                "Desktop",
                Sink,
                "blue",
                0.0,
                vec![slot("eq-1", eq)],
            ),
            strip(
                "comms",
                102,
                "Comms",
                Sink,
                "violet",
                -1.5,
                vec![slot("comp-1", comp)],
            ),
            strip("music", 103, "Music", Sink, "emerald", -6.0, Vec::new()),
            mic,
        ]
    }

    fn node(
        id: u32,
        name: &str,
        label: &str,
        kind: NodeKind,
        channels: u16,
        gain: f32,
    ) -> NodeInfo {
        NodeInfo {
            id: NodeId(id),
            name: name.to_owned(),
            label: label.to_owned(),
            kind,
            klang_managed: false,
            gain_db: db(gain),
            muted: false,
            channels,
            dsp_chain: Vec::new(),
        }
    }

    pub(super) fn nodes() -> Vec<NodeInfo> {
        use NodeKind::{Sink, Source, StreamIn, StreamOut};
        let mut speakers = node(3, "alsa_output.pci-analog", "Speakers", Sink, 2, -4.0);
        speakers.muted = true;
        // Device FX: a headphone correction EQ on the hardware itself.
        let mut headphones = node(1, "alsa_output.usb-sennheiser", "Headphones", Sink, 2, 0.0);
        headphones.dsp_chain = vec![slot(
            "hp-eq",
            DspEffectParams::ParametricEq {
                preamp_db: db(-4.0),
                bands: vec![
                    band(EqFilterKind::LowShelf, 105.0, 4.0, 0.71),
                    band(EqFilterKind::Peaking, 3_500.0, -2.5, 2.0),
                    band(EqFilterKind::HighShelf, 9_000.0, -1.5, 0.71),
                ],
            },
        )];
        vec![
            headphones,
            speakers,
            node(2, "alsa_input.usb-shure-mv7", "Shure MV7", Source, 1, 0.0),
            node(4, "alsa_input.pci-line-in", "Line In", Source, 2, -6.0),
            node(10, "Firefox", "Firefox", StreamOut, 2, 0.0),
            node(12, "Steam", "Steam", StreamOut, 2, 0.0),
            node(11, "Discord", "Discord", StreamOut, 2, 0.0),
            node(13, "Spotify", "Spotify", StreamOut, 2, 0.0),
            node(16, "Chromium", "Chromium", StreamOut, 2, 0.0),
            node(14, "Discord.capture", "Discord (voice)", StreamIn, 1, 0.0),
            node(15, "OBS.capture", "OBS Studio", StreamIn, 2, 0.0),
        ]
    }

    /// Ports for every demo node: `id * 10 + n`, inputs first, then outputs.
    pub(super) fn ports(state: &UiState) -> Vec<PortInfo> {
        let mut out = Vec::new();
        let mut add = |node: NodeId, prefix: &str, direction: PortDirection, channels: u16| {
            let names: &[&str] = if channels == 1 {
                &["MONO"]
            } else {
                &["FL", "FR"]
            };
            let base = if direction == PortDirection::Input {
                0
            } else {
                4
            };
            for (offset, ch) in (0_u32..).zip(names) {
                out.push(PortInfo {
                    id: PortId(node.0 * 10 + base + offset),
                    node_id: node,
                    name: format!("{prefix}_{ch}"),
                    direction,
                    channel: Some((*ch).to_owned()),
                });
            }
        };
        for v in &state.virtual_nodes {
            let Some(id) = v.node_id else { continue };
            match v.kind {
                VirtualNodeKind::Sink => {
                    add(id, "playback", PortDirection::Input, v.channels);
                    add(id, "monitor", PortDirection::Output, v.channels);
                }
                VirtualNodeKind::Source => {
                    add(id, "input", PortDirection::Input, v.channels);
                    add(id, "capture", PortDirection::Output, v.channels);
                }
            }
        }
        for n in &state.nodes {
            match n.kind {
                NodeKind::Sink | NodeKind::VirtualSink => {
                    add(n.id, "playback", PortDirection::Input, n.channels);
                }
                NodeKind::Source | NodeKind::VirtualSource => {
                    add(n.id, "capture", PortDirection::Output, n.channels);
                }
                NodeKind::StreamOut => add(n.id, "output", PortDirection::Output, n.channels),
                NodeKind::StreamIn => add(n.id, "input", PortDirection::Input, n.channels),
            }
        }
        out
    }

    /// Channel-matched links between demo nodes (mono outputs fan out to every input).
    pub(super) fn links(ports: &[PortInfo]) -> Vec<LinkInfo> {
        let pairs: [(u32, u32); 13] = [
            (10, 101),
            (12, 101),
            (11, 102),
            (13, 103),
            (101, 1),
            (102, 1),
            (103, 1),
            (103, 3),
            (2, 104),
            (104, 14),
            (104, 15),
            (102, 15),
            (101, 15),
        ];
        let side = |node: u32, dir: PortDirection| -> Vec<&PortInfo> {
            ports
                .iter()
                .filter(|p| p.node_id.0 == node && p.direction == dir)
                .collect()
        };
        let mut links = Vec::new();
        let mut next_id = 1_000_u32;
        for (from, to) in pairs {
            let outs = side(from, PortDirection::Output);
            let ins = side(to, PortDirection::Input);
            for (i, input) in ins.iter().enumerate() {
                let output = if outs.len() == 1 {
                    outs.first()
                } else {
                    outs.get(i)
                };
                if let Some(output) = output {
                    links.push(LinkInfo {
                        id: LinkId(next_id),
                        output_node: output.node_id,
                        output_port: output.id,
                        input_node: input.node_id,
                        input_port: input.id,
                    });
                    next_id += 1;
                }
            }
        }
        links
    }

    pub(super) fn apps() -> Vec<AppStreamInfo> {
        let app = |id: u32, name: &str, bin: &str, target: Option<(u32, &str)>| AppStreamInfo {
            node_id: NodeId(id),
            app_name: name.to_owned(),
            binary: Some(bin.to_owned()),
            media_role: None,
            target_node_id: target.map(|t| NodeId(t.0)),
            target_virtual_id: target.map(|t| t.1.to_owned()),
        };
        vec![
            app(10, "Firefox", "firefox", Some((101, "desktop"))),
            app(12, "Steam", "steam", Some((101, "desktop"))),
            app(11, "Discord", "discord", Some((102, "comms"))),
            app(13, "Spotify", "spotify", Some((103, "music"))),
            app(16, "Chromium", "chromium", None),
        ]
    }

    pub(super) fn rules() -> Vec<RoutingRule> {
        use klang_protocol::RuleMatchField;
        vec![
            RoutingRule {
                id: "r1".to_owned(),
                match_field: RuleMatchField::AppName,
                pattern: "Discord".to_owned(),
                target: "comms".to_owned(),
            },
            RoutingRule {
                id: "r2".to_owned(),
                match_field: RuleMatchField::AppName,
                pattern: "Spotify".to_owned(),
                target: "music".to_owned(),
            },
        ]
    }

    pub(super) fn meters() -> HashMap<NodeId, MeterRecord> {
        let m = |id: u32, pl: f32, pr: f32, gr: f32| {
            (
                NodeId(id),
                MeterRecord {
                    node_id: NodeId(id),
                    peak_l_db: pl,
                    peak_r_db: pr,
                    rms_l_db: pl - 9.0,
                    rms_r_db: pr - 9.0,
                    gr_db: gr,
                },
            )
        };
        [
            m(101, -8.2, -9.4, 0.0),
            m(102, -14.0, -14.5, -3.2),
            m(103, -11.0, -11.6, 0.0),
            m(104, -10.5, -10.5, -1.5),
            m(1, -7.5, -8.0, 0.0),
            m(2, -12.0, -12.0, 0.0),
        ]
        .into_iter()
        .collect()
    }

    #[expect(clippy::too_many_lines, reason = "one flat fixture of six bindings")]
    pub(super) fn midi() -> MidiState {
        use klang_protocol::{
            MidiAction, MidiBinding, MidiButtonMode, MidiInputSummary, MidiMatcher, MidiPortInfo,
            MidiPresetInfo, MidiTakeover, MidiTaper,
        };
        let cc = |controller: u8| MidiMatcher::Cc {
            channel: 0,
            controller,
        };
        let binding =
            |id: &str, label: Option<&str>, device: Option<&str>, matcher, action| MidiBinding {
                id: id.to_owned(),
                label: label.map(str::to_owned),
                enabled: true,
                device: device.map(str::to_owned),
                matcher,
                action,
            };
        let sz = Some("SZ-MINICONTROL MIDI 1");
        let mut bindings = vec![
            binding(
                "midi-1",
                Some("Mic fader"),
                sz,
                cc(3),
                MidiAction::Gain {
                    target: "mic".to_owned(),
                    min_db: -60.0,
                    max_db: 6.0,
                    taper: MidiTaper::AudioDb,
                    takeover: MidiTakeover::Pickup,
                },
            ),
            binding(
                "midi-2",
                Some("Desktop fader"),
                sz,
                cc(4),
                MidiAction::Gain {
                    target: "desktop".to_owned(),
                    min_db: -60.0,
                    max_db: 0.0,
                    taper: MidiTaper::AudioDb,
                    takeover: MidiTakeover::Pickup,
                },
            ),
            binding(
                "midi-3",
                Some("Music balance"),
                sz,
                cc(14),
                MidiAction::Pan {
                    target: "music".to_owned(),
                    takeover: MidiTakeover::Immediate,
                },
            ),
            binding(
                "midi-4",
                Some("Push to talk"),
                None,
                MidiMatcher::Note {
                    channel: 9,
                    note: 36,
                },
                MidiAction::Mute {
                    target: "mic".to_owned(),
                    mode: MidiButtonMode::Momentary,
                },
            ),
            binding(
                "midi-5",
                None,
                sz,
                cc(23),
                MidiAction::DspBypass {
                    target: "alsa_output.usb-sennheiser".to_owned(),
                    slot_id: None,
                    mode: MidiButtonMode::Toggle,
                },
            ),
            binding(
                "midi-6",
                Some("Gaming scene"),
                None,
                MidiMatcher::ProgramChange { channel: 0 },
                MidiAction::LoadProfile {
                    name: "gaming".to_owned(),
                },
            ),
        ];
        if let Some(b) = bindings.last_mut() {
            b.enabled = false;
        }
        MidiState {
            available: true,
            idle_deadband: 2,
            ports: vec![
                MidiPortInfo {
                    id: "20:0".to_owned(),
                    name: "SZ-MINICONTROL MIDI 1".to_owned(),
                    enabled: true,
                },
                MidiPortInfo {
                    id: "24:0".to_owned(),
                    name: "Launchpad Mini MK3 MIDI 1".to_owned(),
                    enabled: false,
                },
            ],
            bindings,
            learning: None,
            last_input: Some(MidiInputSummary {
                port_id: "20:0".to_owned(),
                port_name: "SZ-MINICONTROL MIDI 1".to_owned(),
                matcher: cc(4),
                value: 96,
                summary: "CC 4 · ch 1 = 96".to_owned(),
                matched_binding_id: Some("midi-2".to_owned()),
            }),
            presets: vec![MidiPresetInfo {
                id: "sz-minicontrol".to_owned(),
                name: "SubZero MiniControl".to_owned(),
                description: "9 faders, 9 knobs, and 9 buttons".to_owned(),
            }],
        }
    }

    pub(super) fn fft_bins() -> Vec<f32> {
        (0_u16..96)
            .map(|i| {
                let x = f32::from(i) / 96.0;
                let tilt = -20.0 - 30.0 * x;
                let bump = 10.0 * (-((x - 0.28) * 7.0).powi(2)).exp();
                tilt + bump + 3.0 * (f32::from(i) * 1.7).sin()
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rename_commits_trimmed_changes_and_skips_empty_or_unchanged_names() {
        let mut state = UiState::demo_console();
        state.begin_rename("comms");
        assert_eq!(
            state.renaming.as_ref().map(|r| r.draft.as_str()),
            Some("Comms")
        );

        if let Some(r) = &mut state.renaming {
            "  Voice chat ".clone_into(&mut r.draft);
        }
        state.commit_rename();
        assert!(state.renaming.is_none());
        assert_eq!(
            state.drain_commands(),
            [UiCommand::RenameVirtual {
                id: "comms".to_owned(),
                label: "Voice chat".to_owned(),
            }]
        );
        assert!(
            state
                .virtual_nodes
                .iter()
                .any(|v| v.id == "comms" && v.label == "Voice chat")
        );

        for draft in ["   ", "Voice chat"] {
            state.begin_rename("comms");
            if let Some(r) = &mut state.renaming {
                draft.clone_into(&mut r.draft);
            }
            state.commit_rename();
            assert_eq!(state.drain_commands(), []);
        }

        state.begin_rename("comms");
        state.cancel_rename();
        assert!(state.renaming.is_none());
        assert_eq!(state.drain_commands(), []);
    }

    #[test]
    fn demo_links_are_channel_matched_and_reference_real_ports() {
        let state = UiState::demo_console();
        let port_ids: HashSet<PortId> = state.ports.iter().map(|p| p.id).collect();
        assert_ne!(state.links.len(), 0);
        for l in &state.links {
            assert!(port_ids.contains(&l.output_port), "{l:?}");
            assert!(port_ids.contains(&l.input_port), "{l:?}");
        }
        // Mono mic fans out to both channels of the virtual Mic source.
        assert_eq!(
            state
                .links
                .iter()
                .filter(|l| l.output_node == NodeId(2) && l.input_node == NodeId(104))
                .count(),
            2
        );
    }

    #[test]
    fn hardware_devices_get_short_labels_in_order() {
        let state = UiState::demo_console();
        let outs = state.hardware_outputs();
        assert_eq!(outs.len(), 2);
        assert_eq!(outs[0].short, "A1");
        assert_eq!(outs[1].node.label, "Speakers");
        assert_eq!(state.hardware_inputs()[0].short, "I1");
    }

    #[test]
    fn optimistic_updates_apply_gain_pan_and_effect_edits() {
        let mut state = UiState::demo_console();
        state.push_command(UiCommand::SetGain {
            target: "music".to_owned(),
            gain_db: -12.0,
        });
        state.push_command(UiCommand::SetPan {
            target: "music".to_owned(),
            pan: 0.5,
        });
        state.push_command(UiCommand::UpdateEffect {
            target: "comms".to_owned(),
            slot_id: "comp-1".to_owned(),
            effect: DspEffectParams::Limiter {
                ceiling_db: Decibels::ZERO,
                release_ms: 10.0,
            },
        });
        let music = state
            .virtual_nodes
            .iter()
            .find(|v| v.id == "music")
            .unwrap();
        assert!((music.gain_db.get() + 12.0).abs() < 1e-6);
        assert!((music.pan.get() - 0.5).abs() < 1e-6);
        let comms = state
            .virtual_nodes
            .iter()
            .find(|v| v.id == "comms")
            .unwrap();
        assert!(matches!(
            comms.dsp_chain[0].effect,
            DspEffectParams::Limiter { .. }
        ));
        assert_eq!(state.drain_commands().len(), 3);
    }

    #[test]
    fn device_fx_drawer_targets_the_device_and_returns_to_channels() {
        let mut state = UiState::demo_console();
        state.open_device_fx("alsa_output.usb-sennheiser");
        let target = state
            .fx_target()
            .map(|t| (t.id.to_owned(), t.dsp_chain.len()));
        assert_eq!(target, Some(("alsa_output.usb-sennheiser".to_owned(), 1)));
        assert_eq!(state.fft_node_id, Some(NodeId(1)));

        state.push_command(UiCommand::UpdateEffect {
            target: "alsa_output.usb-sennheiser".to_owned(),
            slot_id: "hp-eq".to_owned(),
            effect: DspEffectParams::Limiter {
                ceiling_db: Decibels::ZERO,
                release_ms: 50.0,
            },
        });
        let device = state.nodes.iter().find(|n| n.id == NodeId(1));
        assert!(device.is_some_and(|n| matches!(
            n.dsp_chain.first().map(|s| &s.effect),
            Some(DspEffectParams::Limiter { .. })
        )));

        // Selecting a channel moves the open drawer to that channel.
        state.select_virtual("desktop");
        assert_eq!(state.fx_device, None);
        assert_eq!(state.fx_target().map(|t| t.id), Some("desktop"));
        assert!(state.dsp_drawer_open);

        // A device that disappears closes its drawer.
        state.open_device_fx("alsa_output.usb-sennheiser");
        let snap = DaemonSnapshot {
            revision: state.revision,
            status: klang_protocol::AudioStatus {
                pipewire_connected: true,
                sample_rate: 48_000,
                quantum: 256,
                latency_ms: 5.3,
                xruns: 0,
                dsp_cpu_percent: 0.0,
                active_profile: None,
                revision: state.revision,
            },
            nodes: state
                .nodes
                .iter()
                .filter(|n| n.id != NodeId(1))
                .cloned()
                .collect(),
            links: Vec::new(),
            virtual_nodes: state.virtual_nodes.clone(),
            apps: Vec::new(),
            rules: Vec::new(),
            profiles: Vec::new(),
        };
        state.apply_snapshot(snap);
        assert_eq!(state.fx_device, None);
        assert!(!state.dsp_drawer_open);
    }

    #[test]
    fn midi_commands_update_state_optimistically() {
        let mut state = UiState::demo_console();
        state.push_command(UiCommand::SetMidiPortEnabled {
            port_id: "24:0".to_owned(),
            enabled: true,
        });
        assert!(state.midi.ports.iter().all(|p| p.enabled));

        let mut b = state.midi.bindings[0].clone();
        b.enabled = false;
        state.push_command(UiCommand::UpdateMidiBinding(b));
        assert!(!state.midi.bindings[0].enabled);

        state.push_command(UiCommand::StartMidiLearn {
            binding_id: Some("midi-2".to_owned()),
            action: None,
        });
        state.push_command(UiCommand::RemoveMidiBinding {
            id: "midi-2".to_owned(),
        });
        assert!(state.midi.learning.is_none());
        assert!(
            state
                .midi
                .bindings
                .iter()
                .all(|binding| binding.id != "midi-2")
        );

        state.push_command(UiCommand::SetMidiDeadband(40));
        assert_eq!(state.midi.idle_deadband, 16);
        assert_eq!(state.drain_commands().len(), 5);
    }

    #[test]
    fn midi_rename_commits_label_and_clears_empty_names() {
        let mut state = UiState::demo_console();
        state.begin_midi_rename("midi-1");
        assert!(state.editing_text());
        if let Some(r) = &mut state.midi_renaming {
            "  Mic ".clone_into(&mut r.draft);
        }
        state.commit_midi_rename();
        assert_eq!(state.midi.bindings[0].label.as_deref(), Some("Mic"));

        state.begin_midi_rename("midi-1");
        if let Some(r) = &mut state.midi_renaming {
            r.draft.clear();
        }
        state.commit_midi_rename();
        assert_eq!(state.midi.bindings[0].label, None);
        assert_eq!(state.drain_commands().len(), 2);
    }

    #[test]
    fn selecting_another_strip_resets_drawer_slot() {
        let mut state = UiState::demo_console();
        state.select_virtual_for_dsp("mic");
        state.selected_dsp_slot = 3;
        state.select_virtual("desktop");
        assert_eq!(state.selected_dsp_slot, 0);
        assert!(state.dsp_drawer_open);
        assert_eq!(state.fft_node_id, Some(NodeId(101)));
    }
}
