//! Pure protocol-backed UI state and outbound command queue for `klang-ui`.

use std::collections::{BTreeMap, HashMap};

use klang_protocol::{
    DaemonSnapshot, Decibels, DspEffectParams, DspSlot, EqBand, EqFilterKind, HistoryEntry, LinkId,
    LinkInfo, MeterRecord, NodeId, NodeInfo, NodeKind, Pan, PortId, ProfileSummary, Revision,
    RoutingRule, TelemetryFrame, VirtualNodeInfo, VirtualNodeKind,
};

use crate::theme::ThemeMode;

/// Primary navigation view in the Klang desktop window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ActiveView {
    /// Channel strip mixer console + optional docked DSP drawer.
    #[default]
    Mixer,
    /// PipeWire node and link patchbay.
    Patchbay,
    /// Profiles, appearance, daemon info, and undo history.
    Settings,
}

/// Channel strip layout density preset.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum StripDensity {
    /// Narrow strips for high channel counts.
    Compact,
    /// Balanced default strip width.
    #[default]
    Standard,
    /// Wide broadcast-style strips with larger meters.
    Broadcast,
}

impl StripDensity {
    /// Pixel width of a single mixer channel strip.
    pub const fn strip_width(self) -> f32 {
        match self {
            Self::Compact => 104.0,
            Self::Standard => 128.0,
            Self::Broadcast => 156.0,
        }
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
    /// Append a DSP effect to a virtual node.
    AddEffect {
        /// Target virtual ID.
        target: String,
        /// Effect parameters.
        effect: DspEffectParams,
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
    /// Create a PipeWire link between two nodes.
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
    /// Request live FFT telemetry for the selected node (or `None` to stop FFT).
    InspectFft(Option<NodeId>),
    /// Force a full state refresh from `klangd`.
    Refresh,
}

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
    /// Active PipeWire links.
    pub links: Vec<LinkInfo>,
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
    /// Currently selected virtual node ID for the docked DSP drawer.
    pub selected_virtual_id: Option<String>,
    /// Whether the docked DSP drawer is open.
    pub dsp_drawer_open: bool,
    /// Optional status/error toast banner.
    pub toast: Option<String>,
    /// Queued outbound commands awaiting dispatch to `klangd`.
    pub pending_commands: Vec<UiCommand>,
    next_virtual_seq: u32,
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
            links: Vec::new(),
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
            toast: None,
            pending_commands: Vec::new(),
            next_virtual_seq: 1,
        }
    }
}

impl UiState {
    /// Queues an outbound [`UiCommand`] to be dispatched to `klangd`.
    pub fn push_command(&mut self, cmd: UiCommand) {
        self.pending_commands.push(cmd);
    }

    /// Drains all queued outbound [`UiCommand`]s.
    pub fn drain_commands(&mut self) -> Vec<UiCommand> {
        std::mem::take(&mut self.pending_commands)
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
        self.rules = snap.rules;
        self.profiles = snap.profiles;

        let valid_ids: std::collections::HashSet<NodeId> = self
            .nodes
            .iter()
            .map(|n| n.id)
            .chain(self.virtual_nodes.iter().filter_map(|v| v.node_id))
            .collect();
        self.meters.retain(|id, _| valid_ids.contains(id));

        // Reconcile DSP drawer selection and FFT subscription against updated virtual nodes.
        if let Some(selected_id) = self.selected_virtual_id.clone() {
            if let Some(node) = self.virtual_nodes.iter().find(|n| n.id == selected_id) {
                if self.dsp_drawer_open && self.fft_node_id != node.node_id {
                    self.fft_node_id = node.node_id;
                    self.fft_bins.clear();
                    self.push_command(UiCommand::InspectFft(node.node_id));
                }
            } else {
                self.close_dsp_drawer();
            }
        }
    }

    /// Closes the DSP drawer, clears selection, and stops any active FFT subscription.
    pub fn close_dsp_drawer(&mut self) {
        self.dsp_drawer_open = false;
        self.selected_virtual_id = None;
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

    /// Opens the DSP drawer for `virtual_id` and requests live FFT telemetry for its PipeWire node.
    pub fn select_virtual_for_dsp(&mut self, virtual_id: &str) {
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

    /// Builds a deterministic, realistic demo console for headless visual tests and offline preview.
    #[expect(clippy::too_many_lines, reason = "declarative demo fixture data")]
    pub fn demo_console() -> Self {
        let mut state = Self {
            connected: true,
            daemon_version: "0.2.0".to_owned(),
            sample_rate_hz: 48_000,
            quantum: 256,
            revision: Revision(14),
            active_profile: Some("streaming".to_owned()),
            profiles: vec![
                ProfileSummary {
                    name: "default".to_owned(),
                    active: false,
                },
                ProfileSummary {
                    name: "streaming".to_owned(),
                    active: true,
                },
                ProfileSummary {
                    name: "gaming".to_owned(),
                    active: false,
                },
            ],
            ..Self::default()
        };

        let zero = Decibels::ZERO;
        let minus_3 = Decibels::new(-3.0).unwrap_or(zero);
        let minus_6 = Decibels::new(-6.0).unwrap_or(zero);
        let plus_3 = Decibels::new(3.0).unwrap_or(zero);

        state.virtual_nodes = vec![
            VirtualNodeInfo {
                id: "desktop".to_owned(),
                node_id: Some(NodeId(101)),
                label: "Desktop".to_owned(),
                kind: VirtualNodeKind::Sink,
                channels: 2,
                color: Some("blue".to_owned()),
                gain_db: zero,
                pan: Pan::CENTER,
                muted: false,
                solo: false,
                mono: false,
                sends: BTreeMap::new(),
                dsp_chain: vec![DspSlot {
                    slot_id: "eq-1".to_owned(),
                    bypassed: false,
                    effect: DspEffectParams::ParametricEq {
                        preamp_db: minus_3,
                        bands: vec![
                            EqBand {
                                enabled: true,
                                kind: EqFilterKind::LowShelf,
                                freq_hz: 90.0,
                                gain_db: plus_3,
                                q: 0.71,
                            },
                            EqBand {
                                enabled: true,
                                kind: EqFilterKind::Peaking,
                                freq_hz: 2_800.0,
                                gain_db: minus_3,
                                q: 1.4,
                            },
                        ],
                    },
                }],
            },
            VirtualNodeInfo {
                id: "comms".to_owned(),
                node_id: Some(NodeId(102)),
                label: "Comms".to_owned(),
                kind: VirtualNodeKind::Sink,
                channels: 2,
                color: Some("violet".to_owned()),
                gain_db: minus_3,
                pan: Pan::CENTER,
                muted: false,
                solo: false,
                mono: false,
                sends: BTreeMap::new(),
                dsp_chain: vec![DspSlot {
                    slot_id: "comp-1".to_owned(),
                    bypassed: false,
                    effect: DspEffectParams::Compressor {
                        threshold_db: Decibels::new(-20.0).unwrap_or(zero),
                        ratio: 4.0,
                        knee_db: 6.0,
                        attack_ms: 8.0,
                        release_ms: 90.0,
                        makeup_db: plus_3,
                    },
                }],
            },
            VirtualNodeInfo {
                id: "music".to_owned(),
                node_id: Some(NodeId(103)),
                label: "Music".to_owned(),
                kind: VirtualNodeKind::Sink,
                channels: 2,
                color: Some("emerald".to_owned()),
                gain_db: minus_6,
                pan: Pan::CENTER,
                muted: false,
                solo: false,
                mono: false,
                sends: BTreeMap::new(),
                dsp_chain: Vec::new(),
            },
            VirtualNodeInfo {
                id: "mic".to_owned(),
                node_id: Some(NodeId(104)),
                label: "Mic".to_owned(),
                kind: VirtualNodeKind::Source,
                channels: 2,
                color: Some("rose".to_owned()),
                gain_db: zero,
                pan: Pan::CENTER,
                muted: false,
                solo: false,
                mono: true,
                sends: BTreeMap::new(),
                dsp_chain: vec![
                    DspSlot {
                        slot_id: "ns-1".to_owned(),
                        bypassed: false,
                        effect: DspEffectParams::NoiseSuppression {
                            vad_threshold: 0.5,
                            mix: 1.0,
                        },
                    },
                    DspSlot {
                        slot_id: "gate-1".to_owned(),
                        bypassed: false,
                        effect: DspEffectParams::NoiseGate {
                            threshold_db: Decibels::new(-42.0).unwrap_or(zero),
                            ratio: 6.0,
                            attack_ms: 2.0,
                            hold_ms: 40.0,
                            release_ms: 120.0,
                        },
                    },
                    DspSlot {
                        slot_id: "lim-1".to_owned(),
                        bypassed: false,
                        effect: DspEffectParams::Limiter {
                            ceiling_db: Decibels::new(-1.0).unwrap_or(zero),
                            release_ms: 50.0,
                        },
                    },
                ],
            },
        ];

        state.nodes = vec![
            NodeInfo {
                id: NodeId(1),
                name: "alsa_output.usb-headphones".to_owned(),
                label: "Headphones".to_owned(),
                kind: NodeKind::Sink,
                klang_managed: false,
                gain_db: zero,
                muted: false,
                channels: 2,
                dsp_chain: Vec::new(),
            },
            NodeInfo {
                id: NodeId(2),
                name: "alsa_input.usb-mic".to_owned(),
                label: "USB Mic".to_owned(),
                kind: NodeKind::Source,
                klang_managed: false,
                gain_db: zero,
                muted: false,
                channels: 1,
                dsp_chain: Vec::new(),
            },
            NodeInfo {
                id: NodeId(10),
                name: "Firefox".to_owned(),
                label: "Firefox".to_owned(),
                kind: NodeKind::StreamOut,
                klang_managed: false,
                gain_db: zero,
                muted: false,
                channels: 2,
                dsp_chain: Vec::new(),
            },
            NodeInfo {
                id: NodeId(11),
                name: "Discord".to_owned(),
                label: "Discord".to_owned(),
                kind: NodeKind::StreamOut,
                klang_managed: false,
                gain_db: zero,
                muted: false,
                channels: 2,
                dsp_chain: Vec::new(),
            },
        ];

        state.links = vec![
            LinkInfo {
                id: LinkId(1000),
                output_node: NodeId(101),
                output_port: PortId(1),
                input_node: NodeId(1),
                input_port: PortId(2),
            },
            LinkInfo {
                id: LinkId(1001),
                output_node: NodeId(102),
                output_port: PortId(3),
                input_node: NodeId(1),
                input_port: PortId(2),
            },
        ];

        state.meters.insert(
            NodeId(101),
            MeterRecord {
                node_id: NodeId(101),
                peak_l_db: -8.2,
                peak_r_db: -9.4,
                rms_l_db: -18.0,
                rms_r_db: -19.2,
                gr_db: 0.0,
            },
        );
        state.meters.insert(
            NodeId(102),
            MeterRecord {
                node_id: NodeId(102),
                peak_l_db: -14.0,
                peak_r_db: -14.5,
                rms_l_db: -22.0,
                rms_r_db: -22.5,
                gr_db: -3.2,
            },
        );
        state.meters.insert(
            NodeId(104),
            MeterRecord {
                node_id: NodeId(104),
                peak_l_db: -11.5,
                peak_r_db: -11.5,
                rms_l_db: -21.0,
                rms_r_db: -21.0,
                gr_db: -1.5,
            },
        );

        state.fft_node_id = Some(NodeId(101));
        state.fft_bins = (0..64)
            .map(|i| {
                #[expect(
                    clippy::as_conversions,
                    clippy::cast_precision_loss,
                    reason = "demo spectrum index <= 64"
                )]
                let x = (i as f32) / 64.0;
                -22.0 - 38.0 * (x - 0.35).abs()
            })
            .collect();

        state
    }
}
