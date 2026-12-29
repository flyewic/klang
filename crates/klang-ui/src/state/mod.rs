//! Pure protocol-backed UI state and outbound command queue for `klang-ui`.

mod groups;
mod layout;

pub use layout::LayoutPrefs;

use std::cell::{Ref, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use klang_protocol::{
    AddMidiBindingParams, AppStreamInfo, DaemonSnapshot, Decibels, DspEffectParams,
    DspPluginFormat, DspPluginInfo, DspPluginParamInfo, DspSlot, EqBand, EqFilterKind,
    GlobalSettings, HistoryEntry, LinkId, LinkInfo, MeterRecord, MidiAction, MidiBinding,
    MidiCaptureState, MidiControl, MidiControlAssignment, MidiLearnState, MidiState, MidiSurface,
    NodeId, NodeInfo, NodeKind, Pan, PortDirection, PortId, PortInfo, ProfileSummary, Revision,
    RoutingRule, RuleMatchField, TelemetryFrame, VirtualNodeInfo, VirtualNodeKind,
};

use crate::engine::EngineState;
use crate::floating::FloatingPane;
use crate::routing::{ChannelPickerState, InstalledApp, SettingsRuleDraft};
use crate::theme::{DEFAULT_THEME_ID, KlangTheme, ThemeCatalog};
use crate::transfer::{TransferCommand, TransferState};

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
    /// Native CLAP and LV2 plugin library, parameter inspector, and chain insertion.
    Plugins,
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

/// Presentation-only patchbay state: node positions, viewport pan, and port grouping.
#[derive(Debug, Clone)]
pub struct PatchbayState {
    /// Top-left canvas position per node, assigned by auto-layout and moved by dragging.
    pub positions: HashMap<NodeId, (f32, f32)>,
    /// Viewport pan offset in logical pixels (where world origin `(0, 0)` sits in the viewport).
    pub pan: (f32, f32),
    /// Zoom: 1.0 draws the graph at its natural size.
    pub zoom: f32,
    /// Port display mode.
    pub grouping: PortGrouping,
    /// Chain (`dsp.*` target) to pan into view on the next patchbay frame.
    pub reveal: Option<String>,
    /// Node groups, each drawn as one node on the graph.
    pub groups: Vec<NodeGroup>,
    /// Effect chains (`dsp.*` targets) drawn as one card instead of a node per effect.
    pub folded_chains: BTreeSet<String>,
    /// Nodes picked with Shift+click, to group.
    pub selection: Vec<NodeId>,
    /// Whether the effects panel floats over the graph instead of docking under it.
    pub fx_floating: bool,
    /// Where the floating effects panel sits and how large it is. Whether it floats is
    /// `fx_floating`; its close button closes the effects.
    pub fx_pane: FloatingPane,
}

impl Default for PatchbayState {
    fn default() -> Self {
        Self {
            positions: HashMap::new(),
            pan: (0.0, 0.0),
            zoom: 1.0,
            grouping: PortGrouping::default(),
            reveal: None,
            groups: Vec::new(),
            folded_chains: BTreeSet::new(),
            selection: Vec::new(),
            fx_floating: false,
            fx_pane: FloatingPane::new((72.0, 120.0), (760.0, 380.0), (520.0, 260.0)),
        }
    }
}

/// Nodes the patchbay draws as one card, opened in a floating panel to edit what is inside.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeGroup {
    /// Display name.
    pub name: String,
    /// PipeWire `node.name` of each member: stable across sessions, unlike node IDs.
    pub members: Vec<String>,
    /// Top-left of the group card on the graph, or `None` for auto-layout.
    pub pos: Option<(f32, f32)>,
    /// Its floating panel: open, where, and how large.
    pub pane: FloatingPane,
    /// Pan of the graph inside the panel.
    pub pan: (f32, f32),
    /// Zoom of the graph inside the panel.
    pub zoom: f32,
    /// Whether `pan` has been fitted to the members since the panel opened.
    pub framed: bool,
}

impl NodeGroup {
    /// A closed group of `members` named `name`.
    pub fn new(name: String, members: Vec<String>) -> Self {
        Self {
            name,
            members,
            pos: None,
            pane: FloatingPane::new((120.0, 120.0), (640.0, 420.0), (360.0, 240.0)),
            pan: (0.0, 0.0),
            zoom: 1.0,
            framed: false,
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
    /// Add a persistent auto-routing rule (`route.rules.add`).
    AddRule {
        /// Stream metadata field to match against.
        match_field: RuleMatchField,
        /// Case-insensitive glob or exact pattern.
        pattern: String,
        /// Target virtual or hardware node identifier.
        target: String,
    },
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
    /// Turn `klangd`'s auto-save on or off (`config.update`).
    SetAutoSave(bool),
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
    /// Create or replace a controller surface.
    SaveMidiSurface(MidiSurface),
    /// Delete a controller surface (its bindings are kept, detached).
    RemoveMidiSurface {
        /// Surface ID.
        id: String,
    },
    /// Capture one control by moving it, or discover every control when `control_id` is `None`.
    StartMidiCapture {
        /// Surface to learn into.
        surface_id: String,
        /// Control to learn (`None` = discover mode).
        control_id: Option<String>,
    },
    /// End the active surface capture session.
    CancelMidiCapture,
    /// Assign (or clear) actions on surface controls.
    AssignMidiControls(Vec<MidiControlAssignment>),
    /// Write a surface as a shareable TOML file.
    ExportMidiSurface {
        /// Surface ID.
        id: String,
        /// Destination file.
        path: std::path::PathBuf,
    },
    /// Import a surface from a TOML file.
    ImportMidiSurface {
        /// Source file.
        path: std::path::PathBuf,
    },
    /// Rescan the CLAP and LV2 search paths (`dsp.plugins.list`).
    ScanPlugins,
    /// Fetch a native plugin's parameter metadata (`dsp.plugins.params`).
    FetchPluginParams(PluginKey),
    /// Request live FFT telemetry for the selected node (or `None` to stop FFT).
    InspectFft(Option<NodeId>),
    /// Import or export a file (settings, profile, AutoEQ, EasyEffects).
    Transfer(TransferCommand),
    /// Force a full state refresh from `klangd`.
    Refresh,
    /// Restart `klangd` in place (`system.restart`); live state survives.
    RestartEngine,
}

/// Identifies one native plugin: its format plus its CLAP ID or LV2 URI.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PluginKey {
    /// CLAP or LV2.
    pub format: DspPluginFormat,
    /// CLAP plugin ID or LV2 URI.
    pub id: String,
}

impl PluginKey {
    /// The key of a discovered plugin.
    pub fn of(info: &DspPluginInfo) -> Self {
        Self {
            format: info.format,
            id: info.id.clone(),
        }
    }
}

/// Progress of a request to `klangd` whose answer the UI caches.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Fetch<T> {
    /// Not asked for yet.
    #[default]
    Idle,
    /// Asked for; no answer yet.
    Loading,
    /// Answered.
    Ready(T),
    /// The daemon answered with an error.
    Failed(String),
}

impl<T> Fetch<T> {
    /// The answer, once there is one.
    pub const fn ready(&self) -> Option<&T> {
        if let Self::Ready(v) = self {
            Some(v)
        } else {
            None
        }
    }
}

/// Which plugin formats the library list shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum FormatFilter {
    /// CLAP and LV2.
    #[default]
    All,
    /// Only CLAP plugins.
    Clap,
    /// Only LV2 plugins.
    Lv2,
}

impl FormatFilter {
    /// Whether `format` passes the filter.
    pub const fn admits(self, format: DspPluginFormat) -> bool {
        match self {
            Self::All => true,
            Self::Clap => matches!(format, DspPluginFormat::Clap),
            Self::Lv2 => matches!(format, DspPluginFormat::Lv2),
        }
    }
}

/// Lowercased search fields of one discovered plugin, precomputed when the scan lands.
#[derive(Debug, Clone, Default)]
struct PluginSearchKey {
    name: String,
    id: String,
    vendor: String,
}

impl PluginSearchKey {
    fn new(plugin: &DspPluginInfo) -> Self {
        Self {
            name: plugin.name.to_lowercase(),
            id: plugin.id.to_lowercase(),
            vendor: plugin
                .vendor
                .as_deref()
                .map_or_else(String::new, str::to_lowercase),
        }
    }

    fn matches(&self, needle: &str) -> bool {
        self.name.contains(needle) || self.id.contains(needle) || self.vendor.contains(needle)
    }
}

/// Cached plugin indices passing the current search query and format filter.
#[derive(Debug, Clone, Default)]
struct VisibleCache {
    valid: bool,
    generation: u64,
    raw_query: String,
    filter: FormatFilter,
    indices: Vec<usize>,
}

/// Native CLAP/LV2 plugins `klangd` discovered, their parameter metadata, and the Plugins
/// view's browsing state.
#[derive(Debug, Clone, Default)]
pub struct PluginLibrary {
    /// Discovered plugins, sorted by name.
    scan: Fetch<Vec<DspPluginInfo>>,
    /// Lowercased search keys, parallel to the ready scan list.
    search_keys: Vec<PluginSearchKey>,
    /// Filtered plugin indices for the last rendered query/filter.
    visible_cache: RefCell<VisibleCache>,
    /// Bumped whenever the scan changes, invalidating `visible_cache`.
    scan_generation: u64,
    /// Whether a scan is in flight (the previous list stays visible meanwhile).
    pub scanning: bool,
    /// Parameter metadata per plugin, fetched on demand.
    pub params: HashMap<PluginKey, Fetch<Vec<DspPluginParamInfo>>>,
    /// Plugin shown in the detail pane.
    pub selected: Option<PluginKey>,
    /// Search text over name, vendor, and ID.
    pub query: String,
    /// Format filter.
    pub filter: FormatFilter,
    /// Chain (`dsp.*` target) that "Add to chain" inserts into.
    pub insert_target: Option<String>,
    /// Whether the library search input currently has keyboard focus.
    pub search_focused: bool,
}

impl PluginLibrary {
    /// Current state of the plugin scan.
    pub fn scan(&self) -> &Fetch<Vec<DspPluginInfo>> {
        &self.scan
    }

    /// Replaces the scan result and refreshes the precomputed search keys.
    pub fn set_scan(&mut self, scan: Fetch<Vec<DspPluginInfo>>) {
        self.search_keys = scan.ready().map_or_else(Vec::new, |list| {
            list.iter().map(PluginSearchKey::new).collect()
        });
        self.scan = scan;
        self.scan_generation = self.scan_generation.wrapping_add(1);
        self.visible_cache.get_mut().valid = false;
    }

    /// Discovered plugins (empty until a scan has answered).
    pub fn plugins(&self) -> &[DspPluginInfo] {
        self.scan.ready().map_or(&[], Vec::as_slice)
    }

    /// The discovered plugin with `key`, if any.
    pub fn find(&self, format: DspPluginFormat, id: &str) -> Option<&DspPluginInfo> {
        self.plugins()
            .iter()
            .find(|p| p.format == format && p.id == id)
    }

    /// Recomputes the visible plugin index cache when the scan, query, or filter changed.
    fn refresh_visible(&self) {
        {
            let cache = self.visible_cache.borrow();
            if cache.valid
                && cache.generation == self.scan_generation
                && cache.raw_query == self.query
                && cache.filter == self.filter
            {
                return;
            }
        }
        let plugins = self.plugins();
        let needle = self.query.trim().to_lowercase();
        let empty = needle.is_empty();
        let mut cache = self.visible_cache.borrow_mut();
        cache.indices.clear();
        for (idx, plugin) in plugins.iter().enumerate() {
            let Some(key) = self.search_keys.get(idx) else {
                continue;
            };
            if self.filter.admits(plugin.format) && (empty || key.matches(&needle)) {
                cache.indices.push(idx);
            }
        }
        cache.valid = true;
        cache.generation = self.scan_generation;
        cache.raw_query.clone_from(&self.query);
        cache.filter = self.filter;
    }

    /// Plugins passing the format filter and the search text.
    pub fn visible(&self) -> impl Iterator<Item = &DspPluginInfo> + '_ {
        self.refresh_visible();
        VisiblePlugins {
            plugins: self.plugins(),
            cache: self.visible_cache.borrow(),
            next: 0,
        }
    }

    /// Display name of an external effect: the discovered plugin's name, else the tail of its ID.
    pub fn display_name(&self, format: DspPluginFormat, id: &str) -> String {
        self.find(format, id).map_or_else(
            || {
                id.rsplit(['/', '#', ':'])
                    .find(|s| !s.is_empty())
                    .unwrap_or(id)
                    .to_owned()
            },
            |p| p.name.clone(),
        )
    }
}

/// Iterator over plugins passing the library's current query and format filter.
struct VisiblePlugins<'a> {
    plugins: &'a [DspPluginInfo],
    cache: Ref<'a, VisibleCache>,
    next: usize,
}

impl<'a> Iterator for VisiblePlugins<'a> {
    type Item = &'a DspPluginInfo;

    fn next(&mut self) -> Option<Self::Item> {
        let idx = *self.cache.indices.get(self.next)?;
        self.next += 1;
        self.plugins.get(idx)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.cache.indices.len().saturating_sub(self.next);
        (remaining, Some(remaining))
    }
}

impl ExactSizeIterator for VisiblePlugins<'_> {}

/// One chain slot that hosts a given plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginUsage {
    /// `dsp.*` target: a virtual node ID or a device `node.name`.
    pub target: String,
    /// Channel or device label.
    pub label: String,
    /// Slot index in the chain.
    pub slot: usize,
    /// Number of slots in the chain.
    pub chain_len: usize,
    /// Whether the slot is bypassed.
    pub bypassed: bool,
}

/// Short display label of a plugin format.
pub(crate) const fn format_label(format: DspPluginFormat) -> &'static str {
    match format {
        DspPluginFormat::Clap => "CLAP",
        DspPluginFormat::Lv2 => "LV2",
    }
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

/// Minimum supported interface scale factor (`75%`).
pub const UI_SCALE_MIN: f32 = 0.75;
/// Maximum supported interface scale factor (`200%`).
pub const UI_SCALE_MAX: f32 = 2.0;
/// Default interface scale factor (`100%`).
pub const UI_SCALE_DEFAULT: f32 = 1.0;
/// Discrete interface scale presets offered in Settings and keyboard zoom stepping.
pub const UI_SCALE_PRESETS: [f32; 9] = [0.75, 0.85, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0];

const UI_SCALE_EPSILON: f32 = 0.005;

/// Clamps an interface scale factor to [`UI_SCALE_MIN`]..=[`UI_SCALE_MAX`], falling back to
/// [`UI_SCALE_DEFAULT`] for non-finite values.
pub fn clamp_ui_scale(scale: f32) -> f32 {
    if scale.is_finite() {
        scale.clamp(UI_SCALE_MIN, UI_SCALE_MAX)
    } else {
        UI_SCALE_DEFAULT
    }
}

/// Converts an interface scale factor into a clamped whole percentage (`75..=200`).
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to 75..=200 before the cast"
)]
pub fn ui_scale_percent(scale: f32) -> u16 {
    (clamp_ui_scale(scale) * 100.0).round().clamp(75.0, 200.0) as u16
}

/// Local work the UI asks `klang-gui` to do (file I/O stays out of `klang-ui`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalRequest {
    /// Write the active theme and tray preference to `gui.toml`.
    SaveGuiState,
    /// Write the active interface scale to `gui.toml`.
    SaveUiScale,
    /// Reread theme files and call [`UiState::install_themes`].
    ReloadThemes,
    /// Open Klang's releases page ([`crate::RELEASES_URL`]) in the default browser.
    OpenReleasesPage,
}

/// Tray icon state, owned by `klang-gui` and shown in Settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayPrefs {
    /// The user wants a tray icon, and Klang to keep running in it when the window closes.
    pub enabled: bool,
    /// Why the desktop gave no tray icon, once creating one failed.
    pub unavailable: Option<String>,
    /// Whether this build runs a tray at all (`false` in headless scenes and tests).
    pub supported: bool,
}

impl Default for TrayPrefs {
    fn default() -> Self {
        Self {
            enabled: true,
            unavailable: None,
            supported: false,
        }
    }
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
    /// Global `klangd` settings (`config.get`); `None` until fetched, or when the daemon does not
    /// answer.
    pub settings: Option<GlobalSettings>,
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
    /// Built-in and external themes.
    pub themes: ThemeCatalog,
    /// Active theme.
    pub theme: std::sync::Arc<KlangTheme>,
    /// Whole-window interface scale factor (`0.75..=2.0`, `1.0` = 100%), layered on display DPI.
    pub ui_scale: f32,
    /// Local (non-daemon) work for `klang-gui`: persisting GUI state, rereading theme files.
    pub local_requests: Vec<LocalRequest>,
    /// User themes directory shown in Settings (set by `klang-gui`).
    pub theme_dir: Option<String>,
    /// Tray icon preference and availability.
    pub tray: TrayPrefs,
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
    toast_seq: u64,
    /// Fixed animation clock for deterministic recordings; `None` uses the frame clock.
    pub anim_time: Option<std::time::Duration>,
    /// Queued outbound commands awaiting dispatch to `klangd`.
    pub pending_commands: Vec<UiCommand>,
    /// Channel whose name is being edited inline, if any.
    pub renaming: Option<RenameDraft>,
    /// Live MIDI subsystem state (devices, bindings, learn session, last input).
    pub midi: MidiState,
    /// Discovered native plugins, their parameters, and the Plugins view's browsing state.
    pub plugins: PluginLibrary,
    /// MIDI binding whose label is being edited inline (`id` is the binding ID), if any.
    pub midi_renaming: Option<RenameDraft>,
    /// Settings, profile, AutoEQ, and EasyEffects import/export state.
    pub transfer: TransferState,
    /// MIDI view browsing state: tab, selected surface and control, walk-the-board.
    pub midi_ui: MidiUi,
    /// Engine build info, pending-restart notice, and restart progress.
    pub engine: EngineState,
    /// Installed desktop applications discovered from `.desktop` files (populated by `klang-gui`).
    pub installed_apps: Vec<InstalledApp>,
    /// Floating panel state for picking apps / rules on a channel strip.
    pub channel_picker: ChannelPickerState,
    /// Draft state for adding a custom rule in Settings -> Auto-routing rules.
    pub settings_rule: SettingsRuleDraft,
    next_virtual_seq: u32,
}

/// Controls of `surface` in walk order: strip by strip, top to bottom.
pub(crate) fn walk_order(surface: &MidiSurface) -> Vec<&MidiControl> {
    let mut controls: Vec<&MidiControl> = surface.controls.iter().collect();
    controls.sort_by_key(|c| (c.col, c.row));
    controls
}

/// The next unconfirmed control after `after` in walk order (wrapping around), if any.
pub(crate) fn next_unconfirmed(surface: &MidiSurface, after: &str) -> Option<String> {
    let order = walk_order(surface);
    let start = order
        .iter()
        .position(|c| c.id == after)
        .map_or(0, |i| i + 1);
    order
        .iter()
        .cycle()
        .skip(start)
        .take(order.len())
        .find(|c| !c.confirmed && c.id != after)
        .map(|c| c.id.clone())
}

/// The next control after `after` in walk order (wrapping around), learned or not.
pub(crate) fn next_in_walk_order(surface: &MidiSurface, after: &str) -> Option<String> {
    let order = walk_order(surface);
    let start = order
        .iter()
        .position(|c| c.id == after)
        .map_or(0, |i| i + 1);
    order
        .iter()
        .cycle()
        .skip(start)
        .take(order.len())
        .find(|c| c.id != after)
        .map(|c| c.id.clone())
}

/// Which pane the MIDI view shows on the right.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MidiTab {
    /// The controller drawing: learn and assign by clicking controls.
    #[default]
    Surface,
    /// The flat table of every binding.
    Mappings,
}

/// Rows offered by the "build my own" surface builder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceBuilder {
    /// Channel strips (columns).
    pub strips: u8,
    /// A knob on top of each strip.
    pub knobs: bool,
    /// Buttons per strip.
    pub buttons: u8,
    /// A fader at the bottom of each strip.
    pub faders: bool,
}

impl Default for SurfaceBuilder {
    fn default() -> Self {
        Self {
            strips: 8,
            knobs: true,
            buttons: 2,
            faders: true,
        }
    }
}

/// Browsing state of the MIDI view.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent MIDI view mode and focus flags"
)]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MidiUi {
    /// Active right-hand pane.
    pub tab: MidiTab,
    /// Selected surface ID.
    pub surface: Option<String>,
    /// Selected control ID on that surface.
    pub control: Option<String>,
    /// Shift layer whose assignments are shown and edited.
    pub layer: u8,
    /// Walk-the-board: after each capture, start capturing the next unconfirmed control.
    pub walking: bool,
    /// Whether the active walk re-visits already learned controls in order (re-walk).
    pub rewalking: bool,
    /// Whether the new-surface page is open (it also shows when no surface exists).
    pub creating: bool,
    /// Whether the interactive board layout editor is active on the current surface.
    pub editing_layout: bool,
    /// Whether the inline control-label text input in the layout editor currently has focus.
    pub label_focused: bool,
    /// "Build my own" form.
    pub builder: SurfaceBuilder,
    /// Last capture sequence number handled, so each capture advances the walk once.
    pub seen_capture: u64,
    /// Last live input handled for touch-to-find, as its display summary.
    pub seen_input: Option<String>,
}

/// An in-progress inline rename of a virtual channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameDraft {
    /// Logical slug ID of the channel being renamed.
    pub id: String,
    /// Text currently in the name field.
    pub draft: String,
}

impl Default for UiState {
    fn default() -> Self {
        let builtin_themes = ThemeCatalog::builtin();
        Self {
            connected: false,
            daemon_version: env!("CARGO_PKG_VERSION").to_owned(),
            sample_rate_hz: 48_000,
            quantum: 256,
            revision: Revision::default(),
            active_profile: None,
            profiles: Vec::new(),
            settings: None,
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
            theme: builtin_themes.default_theme(),
            themes: builtin_themes,
            ui_scale: UI_SCALE_DEFAULT,
            local_requests: Vec::new(),
            theme_dir: None,
            tray: TrayPrefs::default(),
            selected_virtual_id: None,
            dsp_drawer_open: false,
            fx_device: None,
            selected_dsp_slot: 0,
            selected_eq_band: 0,
            patchbay: PatchbayState::default(),
            toast: None,
            toast_seq: 0,
            anim_time: None,
            pending_commands: Vec::new(),
            renaming: None,
            midi: MidiState::default(),
            plugins: PluginLibrary::default(),
            midi_renaming: None,
            transfer: TransferState::default(),
            midi_ui: MidiUi::default(),
            engine: EngineState::default(),
            installed_apps: Vec::new(),
            channel_picker: ChannelPickerState::default(),
            settings_rule: SettingsRuleDraft::default(),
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

    /// Drains queued [`LocalRequest`]s.
    pub fn drain_local_requests(&mut self) -> Vec<LocalRequest> {
        std::mem::take(&mut self.local_requests)
    }

    /// ID of the active theme.
    pub fn theme_id(&self) -> &str {
        &self.theme.id
    }

    /// Activates theme `id` (aliases such as `dark` accepted). Returns `false` and keeps the
    /// current theme if no such theme is loaded.
    pub fn set_theme(&mut self, id: &str) -> bool {
        match self.themes.get(id) {
            Some(theme) => {
                self.theme = std::sync::Arc::clone(theme);
                true
            }
            None => false,
        }
    }

    /// Activates the theme the user picked and asks `klang-gui` to remember it.
    pub fn choose_theme(&mut self, id: &str) {
        if self.set_theme(id) {
            self.local_requests.push(LocalRequest::SaveGuiState);
        }
    }

    /// Flips the tray icon preference and asks `klang-gui` to remember it.
    pub fn toggle_tray(&mut self) {
        self.tray.enabled = !self.tray.enabled;
        self.local_requests.push(LocalRequest::SaveGuiState);
    }

    /// Sets the interface scale factor (clamped to [`UI_SCALE_MIN`]..=[`UI_SCALE_MAX`]) without
    /// persisting to `gui.toml`. Used for startup, `--ui-scale`, and headless scenes.
    pub fn set_ui_scale(&mut self, scale: f32) {
        self.ui_scale = clamp_ui_scale(scale);
    }

    /// Applies a user-chosen interface scale and asks `klang-gui` to remember it when changed.
    pub fn choose_ui_scale(&mut self, scale: f32) {
        let clamped = clamp_ui_scale(scale);
        if (self.ui_scale - clamped).abs() > 1e-4 {
            self.ui_scale = clamped;
            self.local_requests.push(LocalRequest::SaveUiScale);
        }
    }

    /// Steps the interface scale up to the next preset in [`UI_SCALE_PRESETS`].
    pub fn step_ui_scale_up(&mut self) {
        if let Some(&next) = UI_SCALE_PRESETS
            .iter()
            .find(|&&preset| preset > self.ui_scale + UI_SCALE_EPSILON)
        {
            self.choose_ui_scale(next);
        }
    }

    /// Steps the interface scale down to the previous preset in [`UI_SCALE_PRESETS`].
    pub fn step_ui_scale_down(&mut self) {
        if let Some(&prev) = UI_SCALE_PRESETS
            .iter()
            .rev()
            .find(|&&preset| preset < self.ui_scale - UI_SCALE_EPSILON)
        {
            self.choose_ui_scale(prev);
        }
    }

    /// Resets the interface scale to [`UI_SCALE_DEFAULT`] (`100%`).
    pub fn reset_ui_scale(&mut self) {
        self.choose_ui_scale(UI_SCALE_DEFAULT);
    }

    /// Whether stepping the interface scale down would change it.
    pub fn can_step_ui_scale_down(&self) -> bool {
        self.ui_scale > UI_SCALE_MIN + UI_SCALE_EPSILON
    }

    /// Whether stepping the interface scale up would change it.
    pub fn can_step_ui_scale_up(&self) -> bool {
        self.ui_scale < UI_SCALE_MAX - UI_SCALE_EPSILON
    }

    /// Whether the interface scale is currently at the default `100%`.
    pub fn is_default_ui_scale(&self) -> bool {
        (self.ui_scale - UI_SCALE_DEFAULT).abs() <= 1e-4
    }

    /// Replaces the loaded themes (startup or reload), keeping the active theme when it still
    /// exists and falling back to the default built-in, with a toast, when it does not.
    pub fn install_themes(&mut self, catalog: ThemeCatalog) {
        let id = self.theme.id.clone();
        self.themes = catalog;
        if !self.set_theme(&id) {
            self.theme = self.themes.default_theme();
            self.set_toast(format!(
                "Theme {id:?} is no longer available; using {}.",
                self.theme.name
            ));
        }
    }

    /// Activates `preferred` at startup, falling back to the default built-in with a toast
    /// when it is not available.
    pub fn apply_startup_theme(&mut self, preferred: Option<&str>) {
        let Some(id) = preferred else {
            self.theme = self.themes.default_theme();
            return;
        };
        if !self.set_theme(id) {
            self.theme = self.themes.default_theme();
            if id != DEFAULT_THEME_ID {
                self.set_toast(format!(
                    "Theme {id:?} could not be loaded; using {}. See Settings → Appearance.",
                    self.theme.name
                ));
            }
        }
    }

    /// Sets the active status/error toast banner and bumps its revision so re-emitting
    /// the same message re-opens a toast the user dismissed.
    pub fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some(msg.into());
        self.toast_seq = self.toast_seq.wrapping_add(1);
    }

    /// Clears the active status/error toast banner, if any.
    pub fn clear_toast(&mut self) {
        if self.toast.take().is_some() {
            self.toast_seq = self.toast_seq.wrapping_add(1);
        }
    }

    /// Monotonic counter bumped on every [`Self::set_toast`] or [`Self::clear_toast`] change.
    pub(crate) const fn toast_seq(&self) -> u64 {
        self.toast_seq
    }

    #[expect(
        clippy::too_many_lines,
        reason = "central optimistic UI command state updater covering all namespaces"
    )]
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
                self.midi.capture = None;
                self.midi_ui.walking = false;
                self.midi_ui.rewalking = false;
                self.midi.learning = Some(MidiLearnState {
                    binding_id: binding_id.clone(),
                    action: action.clone(),
                });
            }
            UiCommand::CancelMidiLearn => self.midi.learning = None,
            UiCommand::SaveMidiSurface(surface) => {
                match self.midi.surfaces.iter_mut().find(|s| s.id == surface.id) {
                    Some(slot) => slot.clone_from(surface),
                    None => self.midi.surfaces.push(surface.clone()),
                }
            }
            UiCommand::RemoveMidiSurface { id } => {
                self.midi.surfaces.retain(|s| s.id != *id);
                if self.midi_ui.surface.as_deref() == Some(id.as_str()) {
                    self.midi_ui.surface = None;
                    self.midi_ui.control = None;
                    self.midi_ui.walking = false;
                    self.midi_ui.rewalking = false;
                    self.midi_ui.editing_layout = false;
                    self.midi_ui.label_focused = false;
                }
            }
            UiCommand::StartMidiCapture {
                surface_id,
                control_id,
            } => {
                self.midi.learning = None;
                self.midi.capture = Some(MidiCaptureState {
                    surface_id: surface_id.clone(),
                    control_id: control_id.clone(),
                });
                if control_id.is_some() {
                    self.midi_ui.control.clone_from(control_id);
                }
            }
            UiCommand::CancelMidiCapture => {
                self.midi.capture = None;
                self.midi_ui.walking = false;
                self.midi_ui.rewalking = false;
            }
            UiCommand::SetMidiDeadband(ticks) => self.midi.idle_deadband = (*ticks).min(16),
            UiCommand::ScanPlugins => {
                self.plugins.scanning = true;
                if self.plugins.scan().ready().is_none() {
                    self.plugins.set_scan(Fetch::Loading);
                }
            }
            UiCommand::FetchPluginParams(key) => {
                self.plugins.params.insert(key.clone(), Fetch::Loading);
            }
            UiCommand::ToggleMute { .. }
            | UiCommand::AddMidiBinding(_)
            | UiCommand::LoadMidiPreset { .. }
            | UiCommand::AssignMidiControls(_)
            | UiCommand::ExportMidiSurface { .. }
            | UiCommand::ImportMidiSurface { .. }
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
            | UiCommand::AddRule { .. }
            | UiCommand::RemoveRule { .. }
            | UiCommand::LoadProfile { .. }
            | UiCommand::SaveProfile { .. }
            | UiCommand::Undo
            | UiCommand::Redo
            | UiCommand::InspectFft(_)
            | UiCommand::Refresh => {}
            UiCommand::RestartEngine => self.begin_engine_restart(),
            UiCommand::SetAutoSave(on) => {
                if let Some(settings) = &mut self.settings {
                    settings.auto_save = *on;
                }
            }
            UiCommand::Transfer(t) => {
                self.transfer.pending = Some(t.op());
                if matches!(t, TransferCommand::DiscoverEasyEffects { .. }) {
                    self.transfer.easyeffects = Fetch::Loading;
                }
            }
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
                if self.dsp_drawer_open {
                    self.sync_fft_subscription(Some(node_id));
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
                let (node_id, chain_len) = (node.node_id, node.dsp_chain.len());
                if self.dsp_drawer_open {
                    self.sync_fft_subscription(node_id);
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

    /// Applies a `dsp.plugins.list` answer. A failed rescan keeps the previous list.
    pub fn apply_plugin_scan(&mut self, result: Result<Vec<DspPluginInfo>, String>) {
        self.plugins.scanning = false;
        match result {
            Ok(mut list) => {
                list.sort_by(|a, b| {
                    a.name
                        .to_lowercase()
                        .cmp(&b.name.to_lowercase())
                        .then_with(|| a.id.cmp(&b.id))
                });
                let lib = &mut self.plugins;
                if lib
                    .selected
                    .as_ref()
                    .is_some_and(|k| !list.iter().any(|p| p.format == k.format && p.id == k.id))
                {
                    lib.selected = None;
                }
                if lib.selected.is_none() {
                    lib.selected = list.first().map(PluginKey::of);
                }
                // Parameters can change when a plugin is updated on disk.
                lib.params.clear();
                lib.set_scan(Fetch::Ready(list));
            }
            Err(err) => {
                if self.plugins.scan().ready().is_some() {
                    self.set_toast(format!("Plugin rescan failed: {err}"));
                } else {
                    self.plugins.set_scan(Fetch::Failed(err));
                }
            }
        }
    }

    /// Applies a `dsp.plugins.params` answer.
    pub fn apply_plugin_params(
        &mut self,
        key: PluginKey,
        result: Result<Vec<DspPluginParamInfo>, String>,
    ) {
        let fetch = match result {
            Ok(params) => Fetch::Ready(params),
            Err(err) => Fetch::Failed(err),
        };
        self.plugins.params.insert(key, fetch);
    }

    /// Asks `klangd` for a plugin's parameters unless they are cached or on their way.
    pub fn request_plugin_params(&mut self, format: DspPluginFormat, id: &str) {
        let key = PluginKey {
            format,
            id: id.to_owned(),
        };
        if !self.connected || self.plugins.params.contains_key(&key) {
            return;
        }
        self.push_command(UiCommand::FetchPluginParams(key));
    }

    /// Asks `klangd` for the plugin list once per connection.
    pub fn ensure_plugin_scan(&mut self) {
        if self.connected && matches!(self.plugins.scan(), Fetch::Idle) && !self.plugins.scanning {
            self.push_command(UiCommand::ScanPlugins);
        }
    }

    /// Loads parameter metadata for the plugin in the effects drawer's selected slot.
    pub fn ensure_fx_plugin_params(&mut self) {
        if !self.dsp_drawer_open {
            return;
        }
        let wanted = self.fx_target().and_then(|t| {
            let DspEffectParams::External {
                plugin_id, format, ..
            } = &t.dsp_chain.get(self.selected_dsp_slot)?.effect
            else {
                return None;
            };
            Some((*format, plugin_id.clone()))
        });
        if let Some((format, id)) = wanted {
            self.request_plugin_params(format, &id);
        }
    }

    /// Opens the Plugins view with "Add to chain" aimed at `target`.
    pub fn browse_plugins(&mut self, target: &str) {
        self.plugins.insert_target = Some(target.to_owned());
        self.view = ActiveView::Plugins;
    }

    /// Every chain slot, on channels and devices, that hosts the plugin `key`.
    pub fn plugin_usages(&self, key: &PluginKey) -> Vec<PluginUsage> {
        let channels = self
            .virtual_nodes
            .iter()
            .map(|v| (v.id.as_str(), v.label.as_str(), v.dsp_chain.as_slice()));
        let devices = self
            .nodes
            .iter()
            .filter(|n| !n.dsp_chain.is_empty())
            .map(|n| (n.name.as_str(), n.label.as_str(), n.dsp_chain.as_slice()));
        let mut out = Vec::new();
        for (target, label, chain) in channels.chain(devices) {
            for (slot, s) in chain.iter().enumerate() {
                if let DspEffectParams::External {
                    plugin_id, format, ..
                } = &s.effect
                    && *format == key.format
                    && *plugin_id == key.id
                {
                    out.push(PluginUsage {
                        target: target.to_owned(),
                        label: label.to_owned(),
                        slot,
                        chain_len: chain.len(),
                        bypassed: s.bypassed,
                    });
                }
            }
        }
        out
    }

    /// Clears per-connection plugin caches so the next connection rescans.
    pub fn reset_plugin_cache(&mut self) {
        self.plugins.set_scan(Fetch::Idle);
        self.plugins.scanning = false;
        self.plugins.params.clear();
    }

    /// Replaces the live MIDI state (fetched alongside snapshots and on `midi` events).
    pub fn apply_midi(&mut self, midi: MidiState) {
        if let Some(r) = &self.midi_renaming
            && !midi.bindings.iter().any(|b| b.id == r.id)
        {
            self.midi_renaming = None;
        }
        let layer_moved = midi.layer != self.midi.layer;
        let input_changed = midi.last_input.as_ref().map(|i| &i.summary)
            != self.midi.last_input.as_ref().map(|i| &i.summary);
        self.midi = midi;

        // Keep the selection on a surface that still exists.
        if self
            .midi_ui
            .surface
            .as_ref()
            .is_none_or(|id| !self.midi.surfaces.iter().any(|s| s.id == *id))
        {
            self.midi_ui.surface = self.midi.surfaces.first().map(|s| s.id.clone());
            self.midi_ui.control = None;
            self.midi_ui.editing_layout = false;
            self.midi_ui.label_focused = false;
        }
        // Holding shift on the device flips the drawing to the shift layer too.
        if layer_moved {
            self.midi_ui.layer = self.midi.layer;
        }
        self.advance_walk();
        if input_changed {
            self.touch_to_find();
        }
    }

    /// Walk-the-board: once a capture lands, starts capturing the next unconfirmed control.
    fn advance_walk(&mut self) {
        let Some(ev) = self.midi.last_capture.clone() else {
            return;
        };
        if ev.seq == self.midi_ui.seen_capture {
            return;
        }
        self.midi_ui.seen_capture = ev.seq;
        self.midi_ui.surface = Some(ev.surface_id.clone());
        self.midi_ui.control = Some(ev.control_id.clone());
        if !self.midi_ui.walking || self.midi.capture.is_some() {
            return;
        }
        let rewalking = self.midi_ui.rewalking;
        let next = self
            .midi
            .surfaces
            .iter()
            .find(|s| s.id == ev.surface_id)
            .and_then(|s| {
                if rewalking {
                    next_in_walk_order(s, &ev.control_id)
                } else {
                    next_unconfirmed(s, &ev.control_id)
                }
            });
        if let Some(control_id) = next {
            self.push_command(UiCommand::StartMidiCapture {
                surface_id: ev.surface_id,
                control_id: Some(control_id),
            });
        } else {
            self.midi_ui.walking = false;
            self.midi_ui.rewalking = false;
            if !rewalking {
                self.toast = Some("Every control is learned. Click one to assign it.".to_owned());
            }
        }
    }

    /// Touch-to-find: moving a learned control on the device selects it in the drawing.
    fn touch_to_find(&mut self) {
        if self.midi.capture.is_some() || self.midi.learning.is_some() {
            return;
        }
        let Some(input) = self.midi.last_input.as_ref() else {
            return;
        };
        if self.midi_ui.seen_input.as_ref() == Some(&input.summary) {
            return;
        }
        self.midi_ui.seen_input = Some(input.summary.clone());
        let hit = self.midi.surfaces.iter().find_map(|s| {
            let device_ok = s
                .device
                .as_deref()
                .is_none_or(|d| d.eq_ignore_ascii_case(&input.port_name));
            let c = s
                .controls
                .iter()
                .find(|c| c.confirmed && c.matcher == Some(input.matcher))?;
            device_ok.then(|| (s.id.clone(), c.id.clone()))
        });
        if let Some((surface, control)) = hit {
            if self.midi_ui.surface.as_deref() != Some(surface.as_str()) {
                self.midi_ui.editing_layout = false;
                self.midi_ui.label_focused = false;
            }
            self.midi_ui.surface = Some(surface);
            self.midi_ui.control = Some(control);
        }
    }

    /// The selected surface, if any.
    pub fn selected_surface(&self) -> Option<&MidiSurface> {
        let id = self.midi_ui.surface.as_deref()?;
        self.midi.surfaces.iter().find(|s| s.id == id)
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

    /// Whether a text field (channel, MIDI mapping name, or plugin search) currently owns the keyboard.
    pub fn editing_text(&self) -> bool {
        self.renaming.is_some()
            || self.midi_renaming.is_some()
            || self.plugins.search_focused
            || self.transfer.name_focused
            || self.transfer.profile_draft.is_some()
            || self.transfer.create_draft.is_some()
            || self.channel_picker.text_focused
            || self.settings_rule.text_focused
            || self.midi_ui.label_focused
    }

    /// Updates the active FFT subscription target when it changes, clearing stale bins.
    fn sync_fft_subscription(&mut self, node_id: Option<NodeId>) {
        if self.fft_node_id != node_id {
            self.fft_node_id = node_id;
            self.fft_bins.clear();
            self.push_command(UiCommand::InspectFft(node_id));
        }
    }

    /// Closes the effects drawer, keeps the strip selected, and stops any FFT subscription.
    pub fn close_dsp_drawer(&mut self) {
        self.dsp_drawer_open = false;
        self.fft_bins.clear();
        self.sync_fft_subscription(None);
    }

    /// Returns the currently selected [`VirtualNodeInfo`], if any.
    pub fn selected_virtual(&self) -> Option<&VirtualNodeInfo> {
        let id = self.selected_virtual_id.as_deref()?;
        self.virtual_nodes.iter().find(|n| n.id == id)
    }

    /// Display name of a target ID (virtual channel or hardware device), falling back to `target`.
    pub(crate) fn target_label<'a>(&'a self, target: &'a str) -> &'a str {
        if let Some(v) = self.virtual_nodes.iter().find(|v| v.id == target) {
            return &v.label;
        }
        if let Some(n) = self.nodes.iter().find(|n| n.name == target) {
            return &n.label;
        }
        target
    }

    /// The effect chain behind a `dsp.*` target: a virtual node ID or a device `node.name`.
    pub(crate) fn chain_slots(&self, target: &str) -> Option<&[DspSlot]> {
        if let Some(v) = self.virtual_nodes.iter().find(|v| v.id == target) {
            return Some(&v.dsp_chain);
        }
        self.nodes
            .iter()
            .find(|n| n.name == target)
            .map(|n| n.dsp_chain.as_slice())
    }

    /// Channels and hardware devices as `(target_id, display_label)` select options.
    pub(crate) fn channel_and_device_options(&self) -> Vec<(String, String)> {
        self.virtual_nodes
            .iter()
            .map(|v| (v.id.clone(), v.label.clone()))
            .chain(
                self.hardware_outputs()
                    .into_iter()
                    .chain(self.hardware_inputs())
                    .map(|d| {
                        (
                            d.node.name.clone(),
                            format!("{} · {}", d.short, d.node.label),
                        )
                    }),
            )
            .collect()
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
        self.sync_fft_subscription(node_id);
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
        self.sync_fft_subscription(node_id);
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
            settings: Some(GlobalSettings {
                default_profile: "streaming".to_owned(),
                max_gain_db: 12.0,
                undo_limit: 100,
                telemetry_fps: 60,
                remember_app_routes: true,
                auto_save: true,
            }),
            ..Self::default()
        };
        state.virtual_nodes = demo::virtual_nodes();
        state.installed_apps = vec![
            InstalledApp {
                name: "Discord".to_owned(),
                binary: "discord".to_owned(),
            },
            InstalledApp {
                name: "Firefox".to_owned(),
                binary: "firefox".to_owned(),
            },
            InstalledApp {
                name: "OBS Studio".to_owned(),
                binary: "obs".to_owned(),
            },
            InstalledApp {
                name: "Spotify".to_owned(),
                binary: "spotify".to_owned(),
            },
            InstalledApp {
                name: "Steam".to_owned(),
                binary: "steam".to_owned(),
            },
        ];
        state.nodes = demo::nodes();
        state.ports = demo::ports(&state);
        state.links = demo::links(&state.ports);
        state.apps = demo::apps();
        state.rules = demo::rules();
        state.meters = demo::meters();
        state.fft_node_id = Some(NodeId(101));
        state.fft_bins = demo::fft_bins();
        state.midi = demo::midi();
        state.plugins = demo::plugins();
        state
    }
}

/// Deterministic fixture data for [`UiState::demo_console`].
mod demo {
    use super::{
        AppStreamInfo, BTreeMap, Decibels, DspEffectParams, DspPluginFormat, DspPluginInfo,
        DspPluginParamInfo, DspSlot, EqBand, EqFilterKind, Fetch, HashMap, LinkId, LinkInfo,
        MeterRecord, MidiControl, MidiState, MidiSurface, NodeId, NodeInfo, NodeKind, Pan,
        PluginKey, PluginLibrary, PortDirection, PortId, PortInfo, RoutingRule, UiState,
        VirtualNodeInfo, VirtualNodeKind,
    };
    use klang_protocol::MidiInputMode;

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
            channel: klang_protocol::EqChannel::Both,
        }
    }

    const DRAGONFLY_ROOM: &str = "urn:dragonfly:room";

    /// A discovered plugin.
    fn plugin(
        format: DspPluginFormat,
        id: &str,
        name: &str,
        vendor: Option<&str>,
        version: &str,
        bundle: &str,
    ) -> DspPluginInfo {
        DspPluginInfo {
            id: id.to_owned(),
            name: name.to_owned(),
            format,
            bundle_path: bundle.to_owned(),
            vendor: vendor.map(str::to_owned),
            version: Some(version.to_owned()),
        }
    }

    /// A continuous parameter.
    fn param(
        id: &str,
        name: &str,
        range: (f32, f32),
        default: f32,
        unit: &str,
    ) -> DspPluginParamInfo {
        DspPluginParamInfo {
            id: id.to_owned(),
            name: name.to_owned(),
            min: range.0,
            max: range.1,
            default,
            current: default,
            is_toggle: false,
            is_stepped: false,
            unit: (!unit.is_empty()).then(|| unit.to_owned()),
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "demo plugin fixture list covering CLAP and LV2 scenes"
    )]
    pub(super) fn plugins() -> PluginLibrary {
        use DspPluginFormat::{Clap, Lv2};
        let mut list = vec![
            plugin(
                Lv2,
                DRAGONFLY_ROOM,
                "Dragonfly Room Reverb",
                Some("Michael Willis"),
                "3.2.10",
                "/usr/lib/lv2/DragonflyRoomReverb.lv2",
            ),
            plugin(
                Lv2,
                "urn:dragonfly:hall",
                "Dragonfly Hall Reverb",
                Some("Michael Willis"),
                "3.2.10",
                "/usr/lib/lv2/DragonflyHallReverb.lv2",
            ),
            plugin(
                Clap,
                "in.lsp-plug.compressor_stereo",
                "Compressor Stereo",
                Some("LSP Project"),
                "1.2.16",
                "/usr/lib/clap/lsp-plugins.clap",
            ),
            plugin(
                Clap,
                "in.lsp-plug.gate_stereo",
                "Gate Stereo",
                Some("LSP Project"),
                "1.2.16",
                "/usr/lib/clap/lsp-plugins.clap",
            ),
            plugin(
                Clap,
                "in.lsp-plug.para_equalizer_x16_stereo",
                "Parametric Equalizer x16 Stereo",
                Some("LSP Project"),
                "1.2.16",
                "/usr/lib/clap/lsp-plugins.clap",
            ),
            plugin(
                Lv2,
                "http://calf.sourceforge.net/plugins/Reverb",
                "Calf Reverb",
                Some("Calf Studio Gear"),
                "0.90.3",
                "/usr/lib/lv2/calf.lv2",
            ),
            plugin(
                Lv2,
                "http://calf.sourceforge.net/plugins/MultibandCompressor",
                "Calf Multiband Compressor",
                Some("Calf Studio Gear"),
                "0.90.3",
                "/usr/lib/lv2/calf.lv2",
            ),
            plugin(
                Lv2,
                "http://gareus.org/oss/lv2/dpl#stereo",
                "x42-dpl Digital Peak Limiter",
                Some("x42-plugins"),
                "0.9.2",
                "/usr/lib/lv2/dpl.lv2",
            ),
            plugin(
                Lv2,
                "urn:zamaudio:ZamComp",
                "ZamComp",
                Some("Damien Zammit"),
                "4.3",
                "/usr/lib/lv2/ZamComp.lv2",
            ),
            plugin(
                Clap,
                "org.surge-synth-team.surge-xt-fx",
                "Surge XT Effects",
                Some("Surge Synth Team"),
                "1.3.4",
                "/home/demo/.clap/Surge XT Effects.clap",
            ),
            plugin(
                Clap,
                "com.example.tape-sat",
                "Tape Saturator",
                None,
                "0.1.0",
                "/home/demo/.clap/tape-sat.clap",
            ),
        ];
        list.sort_by_key(|a| a.name.to_lowercase());
        let room = vec![
            param("dry_level", "Dry Level", (0.0, 100.0), 80.0, "%"),
            param("early_level", "Early Level", (0.0, 100.0), 10.0, "%"),
            param("late_level", "Late Level", (0.0, 100.0), 20.0, "%"),
            param("size", "Size", (8.0, 32.0), 12.0, "m"),
            param("width", "Width", (50.0, 150.0), 100.0, "%"),
            param("predelay", "Predelay", (0.0, 100.0), 4.0, "ms"),
            param("decay", "Decay", (0.1, 10.0), 0.6, "s"),
            param("diffuse", "Diffuse", (0.0, 100.0), 70.0, "%"),
            param("low_cut", "Low Cut", (0.0, 200.0), 4.0, "Hz"),
            param("high_cut", "High Cut", (1_000.0, 16_000.0), 7_400.0, "Hz"),
            DspPluginParamInfo {
                is_toggle: true,
                ..param("freeze", "Freeze", (0.0, 1.0), 0.0, "")
            },
            DspPluginParamInfo {
                is_stepped: true,
                ..param("algorithm", "Early Algorithm", (0.0, 4.0), 1.0, "")
            },
        ];
        let mut library = PluginLibrary {
            selected: Some(PluginKey {
                format: Lv2,
                id: DRAGONFLY_ROOM.to_owned(),
            }),
            params: HashMap::from([(
                PluginKey {
                    format: Lv2,
                    id: DRAGONFLY_ROOM.to_owned(),
                },
                Fetch::Ready(room),
            )]),
            ..PluginLibrary::default()
        };
        library.set_scan(Fetch::Ready(list));
        library
    }

    fn slot(id: &str, effect: DspEffectParams) -> DspSlot {
        DspSlot {
            slot_id: id.to_owned(),
            bypassed: false,
            effect,
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "demo virtual node fixture list covering mixer and patchbay scenes"
    )]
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
            strip(
                "music",
                103,
                "Music",
                Sink,
                "emerald",
                -6.0,
                vec![slot(
                    "room-1",
                    DspEffectParams::External {
                        plugin_id: DRAGONFLY_ROOM.to_owned(),
                        format: DspPluginFormat::Lv2,
                        parameters: BTreeMap::from([
                            ("dry_level".to_owned(), 70.0),
                            ("decay".to_owned(), 1.4),
                        ]),
                        state_blob_b64: None,
                    },
                )],
            ),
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
            direction: klang_protocol::StreamDirection::StreamOut,
            media_name: None,
            binary: Some(bin.to_owned()),
            media_role: None,
            gain_db: 0.0,
            muted: false,
            pid: None,
            icon_name: None,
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
                control: None,
                layer: 0,
                input: MidiInputMode::Absolute,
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
        let surface = demo_surface();
        let at = |control: &str| {
            Some(klang_protocol::MidiControlRef {
                surface: surface.id.clone(),
                control: control.to_owned(),
            })
        };
        // The first faders, knob, and button of the table belong to the surface.
        for (binding_id, control) in [
            ("midi-1", "fader-1"),
            ("midi-2", "fader-2"),
            ("midi-3", "knob-1"),
            ("midi-5", "button-1"),
        ] {
            if let Some(b) = bindings.iter_mut().find(|b| b.id == binding_id) {
                b.control = at(control);
            }
        }
        let gain = |target: &str| MidiAction::Gain {
            target: target.to_owned(),
            min_db: -60.0,
            max_db: 6.0,
            taper: MidiTaper::AudioDb,
            takeover: MidiTakeover::Pickup,
        };
        let attached = |id: &str, control: &str, layer: u8, matcher, action| MidiBinding {
            control: at(control),
            layer,
            ..binding(id, None, sz, matcher, action)
        };
        bindings.extend([
            attached("midi-7", "fader-3", 0, cc(5), gain("comms")),
            attached("midi-8", "fader-4", 0, cc(6), gain("music")),
            attached(
                "midi-9",
                "button-2",
                0,
                cc(24),
                MidiAction::Mute {
                    target: "mic".to_owned(),
                    mode: MidiButtonMode::Toggle,
                },
            ),
            attached(
                "midi-10",
                "button-3",
                0,
                cc(25),
                MidiAction::Solo {
                    target: "music".to_owned(),
                    mode: MidiButtonMode::Toggle,
                },
            ),
            attached(
                "midi-11",
                "knob-2",
                0,
                cc(15),
                MidiAction::Pan {
                    target: "desktop".to_owned(),
                    takeover: MidiTakeover::Pickup,
                },
            ),
            attached("midi-12", "fader-1", 1, cc(3), gain("music")),
        ]);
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
            surfaces: vec![surface],
            surface_templates: Vec::new(),
            capture: None,
            last_capture: None,
            layer: 0,
        }
    }

    /// Exact SubZero MiniControl layout (left deck with CC 67 / Knob CC 10 / CC 64, horizontal
    /// A/B crossfader, bottom buttons 1 & 2; right 9 strips knob/fader/button; bottom transport
    /// bar Loop..Record), mostly learned for headless scenes.
    #[expect(
        clippy::too_many_lines,
        reason = "full 39-control SubZero MiniControl fixture"
    )]
    pub(super) fn demo_surface() -> MidiSurface {
        use klang_protocol::{MidiControlKind, MidiFeedback, MidiMatcher, MidiRelativeEncoding};
        let ctl = |id: String, kind, col: u8, row: u8, controller: Option<u8>| MidiControl {
            id,
            label: None,
            kind,
            col,
            row,
            row_span: 1,
            col_span: 1,
            matcher: controller.map(|controller| MidiMatcher::Cc {
                channel: 0,
                controller,
            }),
            confirmed: true,
            input: MidiInputMode::Absolute,
            feedback: None,
        };
        let mut left_btn_1 = ctl(
            "left-btn-1".to_owned(),
            MidiControlKind::Button,
            0,
            0,
            Some(67),
        );
        left_btn_1.label = Some("L1".to_owned());
        left_btn_1.feedback = Some(MidiFeedback::default());
        let mut master_knob = ctl(
            "master-knob".to_owned(),
            MidiControlKind::Knob,
            1,
            0,
            Some(10),
        );
        master_knob.label = Some("Master".to_owned());
        let mut left_btn_2 = ctl(
            "left-btn-2".to_owned(),
            MidiControlKind::Button,
            2,
            0,
            Some(64),
        );
        left_btn_2.label = Some("L2".to_owned());
        left_btn_2.feedback = Some(MidiFeedback::default());
        let mut crossfader = ctl(
            "crossfader".to_owned(),
            MidiControlKind::Fader,
            0,
            1,
            Some(12),
        );
        crossfader.col_span = 3;
        crossfader.label = Some("A / B".to_owned());
        let mut bank_btn_1 = ctl(
            "bank-btn-1".to_owned(),
            MidiControlKind::Button,
            1,
            3,
            Some(1),
        );
        bank_btn_1.label = Some("1".to_owned());
        let mut bank_btn_2 = ctl(
            "bank-btn-2".to_owned(),
            MidiControlKind::Button,
            2,
            3,
            Some(2),
        );
        bank_btn_2.label = Some("2".to_owned());

        let mut controls = vec![
            left_btn_1,
            master_knob,
            left_btn_2,
            crossfader,
            bank_btn_1,
            bank_btn_2,
        ];
        for i in 0..9_u8 {
            let (n, col) = (i + 1, i + 3);
            let mut knob = ctl(
                format!("knob-{n}"),
                MidiControlKind::Knob,
                col,
                0,
                Some(14 + i),
            );
            let fader = ctl(
                format!("fader-{n}"),
                MidiControlKind::Fader,
                col,
                1,
                (i < 8).then_some(3 + i),
            );
            let mut button = ctl(
                format!("button-{n}"),
                MidiControlKind::Button,
                col,
                2,
                Some(23 + i),
            );
            button.feedback = Some(MidiFeedback::default());
            if i == 2 {
                knob.kind = MidiControlKind::Encoder;
                knob.input = MidiInputMode::Relative {
                    encoding: MidiRelativeEncoding::TwosComplement,
                };
            }
            if i == 5 {
                knob.confirmed = false;
            }
            controls.extend([knob, fader, button]);
        }
        let transport = [
            ("loop", "⟳", 6, 3, 49),
            ("rewind", "◀◀", 7, 3, 47),
            ("forward", "▶▶", 8, 3, 48),
            ("stop", "■", 9, 3, 46),
            ("play", "▶", 10, 3, 45),
            ("record", "●", 11, 3, 44),
        ];
        for (id, label, col, row, num) in transport {
            let mut c = ctl(id.to_owned(), MidiControlKind::Button, col, row, Some(num));
            c.label = Some(label.to_owned());
            c.feedback = Some(MidiFeedback::default());
            controls.push(c);
        }
        MidiSurface {
            id: "sz-minicontrol".to_owned(),
            name: "SubZero MiniControl".to_owned(),
            port_match: Some("SZ-MINICONTROL*".to_owned()),
            device: Some("SZ-MINICONTROL MIDI 1".to_owned()),
            shift: Some("left-btn-1".to_owned()),
            controls,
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
mod tests;
