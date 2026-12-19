//! Patchbay view: a free-form PipeWire node graph in the style of Helvum and qpwgraph, where
//! effect chains are edited as nodes.
//!
//! Every node is a card with its input ports down the left edge and output ports down the right
//! edge (one per channel, or one per direction when ports are bundled). Wires are bezier curves
//! from output to input port, coloured by the source node.
//!
//! Each effect on a channel or device is its own small node, wired in series on the side where
//! `klangd`'s insert processes the audio: after a virtual sink or input device, before a virtual
//! source or output device. The graph is a view of the daemon's ordered `dsp.*` chain, so the
//! chain stays serial and effect nodes are never linked anywhere else.
//!
//! - Drag a node's header to move it (positions are remembered; "Arrange" resets them). Click a
//!   channel or device to open its effects panel under the graph.
//! - Drag the empty background, middle-drag anywhere, or scroll (Shift+wheel for horizontal) to
//!   pan around the graph like a map.
//! - Click an effect node to edit it, drag it along its chain to reorder, click its dot to
//!   bypass it. With a chain open, `+` chips between its nodes insert an effect at that point.
//! - Drag from a port onto a port or body of a node of the opposite direction to link the two
//!   nodes, channels matched automatically (klangd does not link individual port pairs yet).
//! - Click a wire to select it, then press Delete (or its Unlink button) to disconnect.

use std::collections::{HashMap, HashSet};

use cpui::accesskit::Role;
use cpui::{
    Color, Font, FontWeight, IconName, Key, Painter, Path, Rect, Shortcut, Sizing, StrokeStyle,
    Theme, Ui,
};
use klang_protocol::{
    DspEffectParams, DspSlot, LinkId, NodeId, NodeKind, PortDirection, PortId, VirtualNodeKind,
};

use crate::dsp_drawer::{add_effect_items, effect_title, render_dsp_drawer};
use crate::floating::{PaneGeometry, floating_fill_pane};
use crate::mixer::{MixerAction, apply_actions};
use crate::state::{PluginLibrary, PortGrouping, UiCommand, UiState, format_label};
use crate::theme::SignalPalette;
use crate::widgets::{fit_text, idx_f32};

const NODE_W: f32 = 196.0;
/// Width of an effect node.
const FX_W: f32 = 104.0;
/// Gap between an owner and its first effect node, and between chained effect nodes.
const FX_GAP: f32 = 22.0;
const FX_STEP: f32 = FX_W + FX_GAP;
/// Maximum effect nodes per horizontal row before a chain wraps vertically.
const FX_PER_ROW: usize = 2;
/// Vertical gap between wrapped rows of the same effect chain.
const FX_ROW_GAP: f32 = 16.0;
const HEADER_H: f32 = 30.0;
/// Width of the button at the right end of a node header.
const HEADER_BUTTON: f32 = 30.0;
const ROW_H: f32 = 20.0;
const BODY_PAD: f32 = 6.0;
/// How far port dots overhang the card edge.
const OVERHANG: f32 = 6.0;
const PORT_R: f32 = 4.5;
const PORT_HIT: f32 = 9.0;
/// Inset of a port label from the card edge its dot sits on.
const PORT_LABEL_X: f32 = 10.0;
const COL_GAP: f32 = 110.0;
/// Clear space kept for wires in a column gap that also holds effect chains.
const CHAIN_WIRE_ROOM: f32 = 56.0;
const ROW_GAP: f32 = 24.0;
const PAD: f32 = 36.0;
/// Spacing of the infinite dot grid backdrop.
const GRID_STEP: f32 = 24.0;
/// Minimum strip of the graph bounding box kept inside the viewport when panning.
const KEEP_VISIBLE: f32 = 120.0;
/// Pointer travel that turns a press into a drag.
const DRAG_SLOP: f32 = 4.0;

/// Column a node is auto-placed in, following signal flow left to right.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Column {
    Sources,
    Klang,
    Sinks,
}

const fn col_index(column: Column) -> usize {
    match column {
        Column::Sources => 0,
        Column::Klang => 1,
        Column::Sinks => 2,
    }
}

/// Side of its owner an effect chain is drawn on, following the audio through the insert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChainSide {
    Before,
    After,
}

const fn chain_side(kind: NodeKind) -> Option<ChainSide> {
    match kind {
        NodeKind::VirtualSink | NodeKind::Source => Some(ChainSide::After),
        NodeKind::VirtualSource | NodeKind::Sink => Some(ChainSide::Before),
        NodeKind::StreamOut | NodeKind::StreamIn => None,
    }
}

#[derive(Debug, Clone)]
struct GraphPort {
    /// PipeWire ports behind this dot (several when bundled; empty when synthesized).
    ids: Vec<PortId>,
    label: String,
    /// An internal hop of an effect chain, never linkable.
    chain: bool,
}

impl GraphPort {
    fn hop() -> Vec<Self> {
        vec![Self {
            ids: Vec::new(),
            label: String::new(),
            chain: true,
        }]
    }
}

/// A channel or device whose effect chain can be edited.
#[derive(Debug, Clone)]
struct ChainOwner {
    /// `dsp.*` target: virtual node ID or device `node.name`.
    target: String,
    side: ChainSide,
    /// Effect nodes drawn: one when folded.
    len: usize,
    /// Effects in the chain.
    slots: usize,
    /// Whether the chain is drawn as one card.
    folded: bool,
    /// Tallest node height across the owner and its effect nodes (captured before `add_chain`
    /// moves the owner's real ports onto the outer effect node).
    row_height: f32,
}

/// One effect slot, drawn as its own node.
#[derive(Debug, Clone)]
struct FxNode {
    target: String,
    /// Index in the daemon's chain.
    slot: usize,
    /// Position along the drawn chain (differs from `slot` while a drag previews a reorder).
    pos: usize,
    slot_id: String,
    detail: String,
    bypassed: bool,
    /// Effects this card stands for: more than one when its chain is folded.
    count: usize,
}

#[derive(Debug, Clone)]
struct GraphNode {
    /// PipeWire node; an effect node carries its owner's ID.
    id: NodeId,
    title: String,
    kind_label: &'static str,
    color: Color,
    column: Column,
    order: u8,
    ins: Vec<GraphPort>,
    outs: Vec<GraphPort>,
    x: f32,
    y: f32,
    w: f32,
    chain: Option<ChainOwner>,
    fx: Option<FxNode>,
    /// Index into `state.patchbay.groups` when this card stands for a whole group.
    group: Option<usize>,
}

/// Which part of the graph a canvas draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Scope {
    /// The patchbay itself, with each group collapsed into one card.
    Main,
    /// The members of one group, in that group's floating panel.
    Group(usize),
}

/// Pan and zoom of the canvas drawing `scope`.
fn scope_view(state: &UiState, scope: Scope) -> View {
    match scope {
        Scope::Main => View {
            pan: state.patchbay.pan,
            zoom: state.patchbay.zoom,
        },
        Scope::Group(g) => state
            .patchbay
            .groups
            .get(g)
            .map_or(View::default(), |g| View {
                pan: g.pan,
                zoom: g.zoom,
            }),
    }
}

fn set_scope_zoom(state: &mut UiState, scope: Scope, zoom: f32) {
    match scope {
        Scope::Main => state.patchbay.zoom = zoom,
        Scope::Group(g) => {
            if let Some(group) = state.patchbay.groups.get_mut(g) {
                group.zoom = zoom;
            }
        }
    }
}

/// How graph coordinates map to the canvas: `screen = graph × zoom + pan`, relative to the
/// canvas viewport's top-left.
#[derive(Debug, Clone, Copy, PartialEq)]
struct View {
    pan: (f32, f32),
    zoom: f32,
}

impl Default for View {
    fn default() -> Self {
        Self {
            pan: (0.0, 0.0),
            zoom: 1.0,
        }
    }
}

impl View {
    /// Canvas x of graph x `gx`.
    fn x(self, gx: f32) -> f32 {
        gx * self.zoom + self.pan.0
    }

    /// Canvas y of graph y `gy`.
    fn y(self, gy: f32) -> f32 {
        gy * self.zoom + self.pan.1
    }

    /// Canvas point of graph point `p`.
    fn point(self, (gx, gy): (f32, f32)) -> (f32, f32) {
        (self.x(gx), self.y(gy))
    }

    /// Graph point under canvas point `p`.
    fn to_graph(self, (sx, sy): (f32, f32)) -> (f32, f32) {
        ((sx - self.pan.0) / self.zoom, (sy - self.pan.1) / self.zoom)
    }

    /// `bounds` scaled to canvas size, still with pan left out (as `clamp_pan` wants).
    fn scaled(self, bounds: Option<Rect>) -> Option<Rect> {
        bounds.map(|b| {
            Rect::new(
                b.x * self.zoom,
                b.y * self.zoom,
                b.w * self.zoom,
                b.h * self.zoom,
            )
        })
    }
}

/// Smallest and largest patchbay zoom.
const ZOOM_RANGE: (f32, f32) = (0.4, 2.0);

/// A painter that draws in graph units at the canvas zoom.
struct Zoomed<'a, 'p> {
    p: &'a mut Painter<'p>,
    z: f32,
}

impl<'a, 'p> Zoomed<'a, 'p> {
    fn new(p: &'a mut Painter<'p>, z: f32) -> Self {
        Self { p, z }
    }

    fn r(&self, r: Rect) -> Rect {
        Rect::new(r.x * self.z, r.y * self.z, r.w * self.z, r.h * self.z)
    }

    fn font(&self, mut font: Font) -> Font {
        font.size *= self.z;
        font
    }

    fn rect(&mut self, r: Rect, color: Color) {
        let r = self.r(r);
        self.p.rect(r, color);
    }

    fn rounded(&mut self, r: Rect, radius: f32, color: Color) {
        let r = self.r(r);
        self.p.rounded(r, radius * self.z, color);
    }

    fn text(&mut self, font: Font, (x, y): (f32, f32), text: impl std::fmt::Display, color: Color) {
        let font = self.font(font);
        self.p.text(font, (x * self.z, y * self.z), text, color);
    }

    /// Width of `text` in graph units.
    fn measure(&self, font: Font, text: &str) -> f32 {
        self.p.measure(self.font(font), text) / self.z
    }
}

fn set_scope_pan(state: &mut UiState, scope: Scope, pan: (f32, f32)) {
    match scope {
        Scope::Main => state.patchbay.pan = pan,
        Scope::Group(g) => {
            if let Some(group) = state.patchbay.groups.get_mut(g) {
                group.pan = pan;
            }
        }
    }
}

/// A stand-in node ID for group card `g`, outside the range PipeWire hands out.
fn group_node_id(g: usize) -> NodeId {
    NodeId(u32::MAX - u32::try_from(g).unwrap_or(u32::MAX / 2))
}

impl GraphNode {
    fn rows(&self) -> usize {
        self.ins.len().max(self.outs.len()).max(1)
    }

    fn height(&self) -> f32 {
        HEADER_H + idx_f32(self.rows()) * ROW_H + 2.0 * BODY_PAD
    }

    fn port_pos(&self, dir: PortDirection, idx: usize) -> (f32, f32) {
        let y = self.y + HEADER_H + BODY_PAD + (idx_f32(idx) + 0.5) * ROW_H;
        match dir {
            PortDirection::Input => (self.x, y),
            PortDirection::Output => (self.x + self.w, y),
        }
    }

    fn ports(&self, dir: PortDirection) -> &[GraphPort] {
        match dir {
            PortDirection::Input => &self.ins,
            PortDirection::Output => &self.outs,
        }
    }

    fn has_real_ports(&self, dir: PortDirection) -> bool {
        self.ports(dir).iter().any(|p| !p.chain)
    }

    fn contains(&self, (x, y): (f32, f32)) -> bool {
        x >= self.x && x <= self.x + self.w && y >= self.y && y <= self.y + self.height()
    }

    fn in_header(&self, (x, y): (f32, f32)) -> bool {
        x >= self.x && x <= self.x + self.w && y >= self.y && y <= self.y + HEADER_H
    }

    /// Whether the header ends in a button: fold or unfold the chain, or open the group.
    fn has_header_button(&self) -> bool {
        self.group.is_some()
            || self.fx.as_ref().is_some_and(|fx| fx.count > 1)
            || self.chain.as_ref().is_some_and(|c| c.slots > 1)
    }

    /// The `dsp.*` chain this node owns or, for an effect node, belongs to.
    fn chain_target(&self) -> Option<&str> {
        self.chain
            .as_ref()
            .map(|c| c.target.as_str())
            .or_else(|| self.fx.as_ref().map(|fx| fx.target.as_str()))
    }

    /// Hit area of the header button.
    fn in_header_button(&self, (x, y): (f32, f32)) -> bool {
        x >= self.x + self.w - HEADER_BUTTON
            && x <= self.x + self.w
            && y >= self.y
            && y <= self.y + HEADER_H
    }

    /// Hit area of an effect node's bypass dot.
    fn in_bypass_dot(&self, (x, y): (f32, f32)) -> bool {
        x >= self.x && x <= self.x + 24.0 && y >= self.y && y <= self.y + HEADER_H
    }
}

/// A port addressed by node index, direction, and port index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PortRef {
    node: usize,
    dir: PortDirection,
    port: usize,
}

#[derive(Debug, Clone)]
struct Wire {
    from: PortRef,
    to: PortRef,
    links: Vec<LinkId>,
    color: Color,
    /// A hop inside an effect chain (not a PipeWire link).
    chain: bool,
}

#[derive(Debug, Clone)]
struct Graph {
    nodes: Vec<GraphNode>,
    wires: Vec<Wire>,
    /// World-space bounding box of all nodes (including port overhangs), or `None` when empty.
    bounds: Option<Rect>,
    /// Auto-layout left edge of each column.
    col_x: [f32; 3],
    /// What part of the graph this is.
    scope: Scope,
}

const fn kind_color(signal: &SignalPalette, kind: NodeKind) -> Color {
    match kind {
        NodeKind::Sink | NodeKind::VirtualSink => signal.node_sink,
        NodeKind::Source | NodeKind::VirtualSource => signal.node_source,
        NodeKind::StreamOut => signal.node_stream_out,
        NodeKind::StreamIn => signal.node_stream_in,
    }
}

const fn kind_meta(kind: NodeKind) -> (&'static str, Column, u8) {
    match kind {
        NodeKind::StreamOut => ("App", Column::Sources, 0),
        NodeKind::Source => ("Input device", Column::Sources, 1),
        NodeKind::VirtualSink => ("Virtual sink", Column::Klang, 0),
        NodeKind::VirtualSource => ("Virtual source", Column::Klang, 1),
        NodeKind::Sink => ("Output device", Column::Sinks, 0),
        NodeKind::StreamIn => ("Recording", Column::Sinks, 1),
    }
}

fn channel_label(channel: Option<&str>, name: &str) -> String {
    channel.map_or_else(
        || name.rsplit('_').next().unwrap_or(name).to_owned(),
        str::to_owned,
    )
}

/// Short summary shown in an effect node's body.
fn effect_detail(effect: &DspEffectParams) -> String {
    match effect {
        DspEffectParams::ParametricEq { bands, .. } => format!("{} bands", bands.len()),
        DspEffectParams::NoiseSuppression { mix, .. } => format!("{:.0}% mix", mix * 100.0),
        DspEffectParams::NoiseGate { threshold_db, .. } => {
            format!("{:.0} dB", threshold_db.get())
        }
        DspEffectParams::Compressor {
            threshold_db,
            ratio,
            ..
        }
        | DspEffectParams::MultibandCompressor {
            threshold_db,
            ratio,
            ..
        } => format!("{:.0} dB · {ratio:.1}:1", threshold_db.get()),
        DspEffectParams::Limiter { ceiling_db, .. } => format!("{:+.1} dB", ceiling_db.get()),
        DspEffectParams::DeEsser { freq_hz, .. } => format!("{:.1} kHz", freq_hz / 1_000.0),
        DspEffectParams::Crossfeed { fcut_hz, feed_db } => {
            format!("{fcut_hz:.0} Hz · {feed_db:.1} dB")
        }
        DspEffectParams::StereoTools { width, .. } => format!("{:.0}%", width * 100.0),
        DspEffectParams::SignalGenerator { level_db, .. } => format!("{:+.0} dB", level_db.get()),
        DspEffectParams::Loudness { target_lufs, .. } => format!("{target_lufs:.0} LUFS"),
        DspEffectParams::Convolver { mix, .. } => format!("{:.0}%", mix * 100.0),
        DspEffectParams::SidechainDucker { reduction_db, .. } => {
            format!("{:+.0} dB", reduction_db.get())
        }
        DspEffectParams::Crossover { crossover_hz, .. } => format!("{crossover_hz:.0} Hz"),
        DspEffectParams::External {
            format, parameters, ..
        } => match parameters.len() {
            0 => format_label(*format).to_owned(),
            n => format!("{n} set"),
        },
    }
}

/// Synthesized channel names when `klangd` reported no ports for a node.
fn synth_ports(channels: u16) -> Vec<GraphPort> {
    let names: &[&str] = match channels {
        0 => &[],
        1 => &["MONO"],
        2 => &["FL", "FR"],
        _ => &["FL", "FR", "FC", "LFE", "RL", "RR", "SL", "SR"],
    };
    names
        .iter()
        .take(usize::from(channels))
        .map(|n| GraphPort {
            ids: Vec::new(),
            label: (*n).to_owned(),
            chain: false,
        })
        .collect()
}

fn bundle(ports: Vec<GraphPort>, label: &str) -> Vec<GraphPort> {
    if ports.is_empty() {
        return ports;
    }
    let n = ports.len();
    vec![GraphPort {
        ids: ports.into_iter().flat_map(|p| p.ids).collect(),
        label: if n == 1 {
            format!("{label} · mono")
        } else {
            format!("{label} · {n} ch")
        },
        chain: false,
    }]
}

/// Top-left of the effect node at `pos` in a chain of `len` beside an owner at `(ox, oy)`.
///
/// Chains longer than `FX_PER_ROW` wrap onto additional rows below the owner so they grow
/// vertically instead of pushing the next column far off-screen.
fn chain_pos(
    ox: f32,
    oy: f32,
    ow: f32,
    row_step: f32,
    side: ChainSide,
    len: usize,
    pos: usize,
) -> (f32, f32) {
    let row = pos / FX_PER_ROW;
    let col = pos % FX_PER_ROW;
    let y = oy + idx_f32(row) * row_step;
    let x = match side {
        ChainSide::After => ox + ow + FX_GAP + idx_f32(col) * FX_STEP,
        ChainSide::Before => {
            let row_start = row * FX_PER_ROW;
            let row_len = len.saturating_sub(row_start).clamp(1, FX_PER_ROW);
            ox - idx_f32(row_len.saturating_sub(col)) * FX_STEP
        }
    };
    (x, y)
}

/// Vertical step between wrapped rows of an owner's effect chain.
fn chain_row_step(owner_h: f32) -> f32 {
    owner_h + FX_ROW_GAP
}

/// Total vertical height occupied by an owner node and its wrapped effect chain.
fn chain_span_height(owner_h: f32, chain_len: usize) -> f32 {
    let rows = chain_len.div_ceil(FX_PER_ROW).max(1);
    idx_f32(rows.saturating_sub(1)) * chain_row_step(owner_h) + owner_h
}

/// Keeps the nodes `scope` draws. On the main graph, each group's members (with their effect
/// nodes) give way to one group card; returns which card stands in for each member node, so
/// wires to a member are drawn to its group's edge.
fn collapse_groups(
    state: &UiState,
    nodes: &mut Vec<GraphNode>,
    scope: Scope,
) -> HashMap<NodeId, usize> {
    let grouped = state.grouped_nodes();
    let mut alias = HashMap::new();
    match scope {
        Scope::Group(g) => nodes.retain(|n| grouped.get(&n.id) == Some(&g)),
        Scope::Main => {
            let mut cards: Vec<(usize, GraphNode)> = Vec::new();
            for n in nodes.iter().filter(|n| n.fx.is_none()) {
                let Some(&g) = grouped.get(&n.id) else {
                    continue;
                };
                if let Some((_, card)) = cards.iter_mut().find(|(cg, _)| *cg == g) {
                    card.column = card.column.min(n.column);
                    continue;
                }
                let name = state
                    .patchbay
                    .groups
                    .get(g)
                    .map_or_else(String::new, |grp| grp.name.clone());
                let edge = |label: &str| GraphPort {
                    ids: Vec::new(),
                    label: label.to_owned(),
                    chain: true,
                };
                cards.push((
                    g,
                    GraphNode {
                        id: group_node_id(g),
                        title: name,
                        // The header's right end holds the expand button instead.
                        kind_label: "",
                        color: n.color,
                        column: n.column,
                        order: u8::MAX,
                        ins: vec![edge("in")],
                        outs: vec![edge("out")],
                        x: 0.0,
                        y: 0.0,
                        w: NODE_W,
                        chain: None,
                        fx: None,
                        group: Some(g),
                    },
                ));
            }
            nodes.retain(|n| !grouped.contains_key(&n.id));
            for (g, card) in cards {
                let ci = nodes.len();
                nodes.push(card);
                for (&id, &member_group) in &grouped {
                    if member_group == g {
                        alias.insert(id, ci);
                    }
                }
            }
        }
    }
    alias
}

impl Graph {
    fn build(state: &UiState, drag: Option<&FxDrag>, scope: Scope) -> Self {
        let grouping = state.patchbay.grouping;
        let mut nodes: Vec<GraphNode> = Vec::new();

        // Klang virtual nodes carry the strip colour and label even when also in `nodes`.
        let virtual_ids: HashSet<NodeId> = state
            .virtual_nodes
            .iter()
            .filter_map(|v| v.node_id)
            .collect();
        let mut seen: HashSet<NodeId> = HashSet::new();
        let mut push = |id: NodeId,
                        title: &str,
                        kind: NodeKind,
                        color: Color,
                        channels: u16,
                        chain: (&str, usize)| {
            if !seen.insert(id) {
                return;
            }
            let (kind_label, column, order) = kind_meta(kind);
            let (ins, outs) = node_ports(state, id, kind, channels, grouping);
            let row_height =
                HEADER_H + idx_f32(ins.len().max(outs.len()).max(1)) * ROW_H + 2.0 * BODY_PAD;
            let (target, slots) = chain;
            let folded = slots > 1 && state.patchbay.folded_chains.contains(target);
            let owner = chain_side(kind).map(|side| ChainOwner {
                target: target.to_owned(),
                side,
                len: if folded { 1 } else { slots },
                slots,
                folded,
                row_height,
            });
            nodes.push(GraphNode {
                id,
                title: title.to_owned(),
                kind_label,
                color,
                column,
                order,
                ins,
                outs,
                x: 0.0,
                y: 0.0,
                w: NODE_W,
                chain: owner,
                fx: None,
                group: None,
            });
        };

        for v in &state.virtual_nodes {
            if let Some(id) = v.node_id {
                let kind = match v.kind {
                    VirtualNodeKind::Sink => NodeKind::VirtualSink,
                    VirtualNodeKind::Source => NodeKind::VirtualSource,
                };
                let color = state.theme.signal.strip_accent(v.color.as_deref());
                push(
                    id,
                    &v.label,
                    kind,
                    color,
                    v.channels,
                    (&v.id, v.dsp_chain.len()),
                );
            }
        }
        for n in &state.nodes {
            if virtual_ids.contains(&n.id) {
                continue;
            }
            let chain = (n.name.as_str(), n.dsp_chain.len());
            push(
                n.id,
                &n.label,
                n.kind,
                kind_color(&state.theme.signal, n.kind),
                n.channels,
                chain,
            );
        }

        for oi in 0..nodes.len() {
            let target = nodes
                .get(oi)
                .and_then(|n| n.chain.as_ref())
                .map(|c| c.target.as_str());
            if let Some(slots) = target.and_then(|t| state.chain_slots(t)) {
                add_chain(&mut nodes, oi, slots, &state.plugins, drag);
            }
        }
        let alias = collapse_groups(state, &mut nodes, scope);
        let (bounds, col_x) = layout(&mut nodes, state, drag);
        let mut wires = build_wires(state, &nodes, &alias);
        wires.extend(chain_wires(&nodes));
        Self {
            nodes,
            wires,
            bounds,
            col_x,
            scope,
        }
    }

    fn port_at(&self, p: (f32, f32)) -> Option<PortRef> {
        for (ni, node) in self.nodes.iter().enumerate().rev() {
            for dir in [PortDirection::Input, PortDirection::Output] {
                for (pi, port) in node.ports(dir).iter().enumerate() {
                    if port.chain {
                        continue;
                    }
                    let (px, py) = node.port_pos(dir, pi);
                    if (p.0 - px).abs() <= PORT_HIT && (p.1 - py).abs() <= PORT_HIT * 0.9 {
                        return Some(PortRef {
                            node: ni,
                            dir,
                            port: pi,
                        });
                    }
                }
            }
        }
        None
    }

    fn node_at(&self, p: (f32, f32)) -> Option<usize> {
        self.nodes.iter().rposition(|n| n.contains(p))
    }

    fn wire_points(&self, w: &Wire) -> Option<[(f32, f32); 4]> {
        let a = self
            .nodes
            .get(w.from.node)?
            .port_pos(w.from.dir, w.from.port);
        let b = self.nodes.get(w.to.node)?.port_pos(w.to.dir, w.to.port);
        if w.chain && b.0 < a.0 {
            let my = f32::midpoint(a.1, b.1);
            Some([a, (a.0 + 24.0, my), (b.0 - 24.0, my), b])
        } else {
            Some(bezier(a, b))
        }
    }

    /// The selectable (PipeWire link) wire nearest `p`; chain hops are not selectable.
    fn wire_at(&self, p: (f32, f32)) -> Option<usize> {
        self.wires
            .iter()
            .enumerate()
            .filter(|(_, w)| !w.chain)
            .filter_map(|(i, w)| {
                let d = bezier_distance(self.wire_points(w)?, p);
                (d < 6.0).then_some((i, d))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i)
    }

    /// The command linking `a` and `b` (in either order), if they form a valid connection.
    fn connect(&self, a: PortRef, b: PortRef) -> Option<UiCommand> {
        if a.node == b.node || a.dir == b.dir {
            return None;
        }
        let (out, inp) = if a.dir == PortDirection::Output {
            (a, b)
        } else {
            (b, a)
        };
        // The PipeWire backend links channel-matched ports only (explicit port pairs are
        // rejected by klangd), so a port-to-port drag connects the two nodes.
        let out_node = self.nodes.get(out.node)?;
        let in_node = self.nodes.get(inp.node)?;
        let out_port = out_node.outs.get(out.port)?;
        let in_port = in_node.ins.get(inp.port)?;
        // Effect nodes stand for their owner: never link a chain to itself or to a hop.
        if out_port.chain || in_port.chain || out_node.id == in_node.id {
            return None;
        }
        Some(UiCommand::LinkNodes {
            output_node: out_node.id,
            input_node: in_node.id,
        })
    }

    /// Links an armed port to a whole node (drop on the card body), channels matched by `klangd`.
    fn connect_node(&self, a: PortRef, node: usize) -> Option<UiCommand> {
        let src = self.nodes.get(a.node)?;
        let dst = self.nodes.get(node)?;
        if a.node == node || src.id == dst.id || src.ports(a.dir).get(a.port)?.chain {
            return None;
        }
        match a.dir {
            PortDirection::Output if dst.has_real_ports(PortDirection::Input) => {
                Some(UiCommand::LinkNodes {
                    output_node: src.id,
                    input_node: dst.id,
                })
            }
            PortDirection::Input if dst.has_real_ports(PortDirection::Output) => {
                Some(UiCommand::LinkNodes {
                    output_node: dst.id,
                    input_node: src.id,
                })
            }
            PortDirection::Output | PortDirection::Input => None,
        }
    }

    /// The chain owner node whose chain is `target`.
    fn owner_of(&self, target: &str) -> Option<usize> {
        self.nodes
            .iter()
            .position(|n| n.chain.as_ref().is_some_and(|c| c.target == target))
    }

    /// Slot IDs of `owner`'s chain in daemon order.
    fn chain_slot_ids(&self, owner: NodeId) -> Vec<String> {
        let mut slots: Vec<(usize, &str)> = self
            .nodes
            .iter()
            .filter(|n| n.id == owner)
            .filter_map(|n| n.fx.as_ref().map(|f| (f.slot, f.slot_id.as_str())))
            .collect();
        slots.sort_unstable();
        slots.into_iter().map(|(_, id)| id.to_owned()).collect()
    }

    /// Chain position whose resting place is nearest a dragged effect node's top-left `(x, y)`.
    fn nearest_chain_pos(&self, owner: NodeId, (x, y): (f32, f32)) -> usize {
        let Some((n, c)) = self
            .nodes
            .iter()
            .find_map(|n| n.chain.as_ref().filter(|_| n.id == owner).map(|c| (n, c)))
        else {
            return 0;
        };
        let step = chain_row_step(c.row_height);
        (0..c.len)
            .min_by(|&a, &b| {
                let (ax, ay) = chain_pos(n.x, n.y, n.w, step, c.side, c.len, a);
                let (bx, by) = chain_pos(n.x, n.y, n.w, step, c.side, c.len, b);
                let da = (ax - x).hypot(ay - y);
                let db = (bx - x).hypot(by - y);
                da.total_cmp(&db)
            })
            .unwrap_or(0)
    }

    /// Bounding box of `target`'s owner node and its entire effect chain, for panning into view.
    fn reveal_bounds(&self, target: &str) -> Option<Rect> {
        let oi = self.owner_of(target)?;
        let owner = self.nodes.get(oi)?;
        let mut min_x = owner.x - OVERHANG;
        let mut min_y = owner.y;
        let mut max_x = owner.x + owner.w + OVERHANG;
        let mut max_y = owner.y + owner.height();
        for n in &self.nodes {
            if n.id == owner.id && n.fx.is_some() {
                min_x = min_x.min(n.x - OVERHANG);
                min_y = min_y.min(n.y);
                max_x = max_x.max(n.x + n.w + OVERHANG);
                max_y = max_y.max(n.y + n.height());
            }
        }
        Some(Rect::new(min_x, min_y, max_x - min_x, max_y - min_y))
    }

    /// Insertion index and centre of each `+` chip along the chain of node `oi`.
    fn insert_points(&self, oi: usize) -> Vec<(usize, (f32, f32))> {
        let Some(owner) = self.nodes.get(oi) else {
            return Vec::new();
        };
        let Some(c) = owner.chain.as_ref().filter(|c| !c.folded) else {
            return Vec::new();
        };
        let step = chain_row_step(c.row_height);
        if c.len == 0 {
            let x = match c.side {
                ChainSide::After => owner.x + owner.w + FX_GAP / 2.0,
                ChainSide::Before => owner.x - FX_GAP / 2.0,
            };
            return vec![(0, (x, owner.y + HEADER_H / 2.0))];
        }
        let mut pts = Vec::with_capacity(c.len + 1);
        for j in 0..c.len {
            let (fx, fy) = chain_pos(owner.x, owner.y, owner.w, step, c.side, c.len, j);
            pts.push((j, (fx - FX_GAP / 2.0, fy + HEADER_H / 2.0)));
        }
        let (last_x, last_y) = chain_pos(
            owner.x,
            owner.y,
            owner.w,
            step,
            c.side,
            c.len,
            c.len.saturating_sub(1),
        );
        pts.push((
            c.len,
            (last_x + FX_W + FX_GAP / 2.0, last_y + HEADER_H / 2.0),
        ));
        pts
    }
}

/// A node's port dots: PipeWire ports by direction, synthesized when none are known yet.
fn node_ports(
    state: &UiState,
    id: NodeId,
    kind: NodeKind,
    channels: u16,
    grouping: PortGrouping,
) -> (Vec<GraphPort>, Vec<GraphPort>) {
    let mut ins = Vec::new();
    let mut outs = Vec::new();
    for p in state.ports.iter().filter(|p| p.node_id == id) {
        let gp = GraphPort {
            ids: vec![p.id],
            label: channel_label(p.channel.as_deref(), &p.name),
            chain: false,
        };
        match p.direction {
            PortDirection::Input => ins.push(gp),
            PortDirection::Output => outs.push(gp),
        }
    }
    if ins.is_empty() && outs.is_empty() {
        let has_in = !matches!(kind, NodeKind::Source | NodeKind::StreamOut);
        let has_out = !matches!(kind, NodeKind::Sink | NodeKind::StreamIn);
        if has_in {
            ins = synth_ports(channels);
        }
        if has_out {
            outs = synth_ports(channels);
        }
    }
    if grouping == PortGrouping::Bundled {
        ins = bundle(ins, "in");
        outs = bundle(outs, "out");
    }
    (ins, outs)
}

/// Appends one effect node per slot of `nodes[oi]`'s chain, and moves the owner's ports on the
/// chain side to the chain's outer end so links to the owner are drawn from the last effect.
/// Name an effect node shows: a plugin's discovered name, or the built-in effect's.
fn slot_title(effect: &DspEffectParams, plugins: &PluginLibrary) -> String {
    match effect {
        DspEffectParams::External {
            plugin_id, format, ..
        } => plugins.display_name(*format, plugin_id),
        other @ (DspEffectParams::ParametricEq { .. }
        | DspEffectParams::NoiseSuppression { .. }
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
        | DspEffectParams::Crossover { .. }) => effect_title(other).to_owned(),
    }
}

/// An effect card is narrow and its side already says the direction, so a bundled
/// `out · 2 ch` reads `2 ch` there, leaving room for the effect's detail.
fn drop_direction(ports: &mut [GraphPort]) {
    for port in ports {
        if let Some((_, rest)) = port.label.split_once(" · ") {
            port.label = rest.to_owned();
        }
    }
}

fn add_chain(
    nodes: &mut Vec<GraphNode>,
    oi: usize,
    slots: &[DspSlot],
    plugins: &PluginLibrary,
    drag: Option<&FxDrag>,
) {
    let len = slots.len();
    let Some(owner) = nodes.get_mut(oi) else {
        return;
    };
    let Some(chain) = owner.chain.clone() else {
        return;
    };
    if len == 0 {
        return;
    }
    let mut outer = Some(match chain.side {
        ChainSide::After => std::mem::replace(&mut owner.outs, GraphPort::hop()),
        ChainSide::Before => std::mem::replace(&mut owner.ins, GraphPort::hop()),
    });
    if let Some(ports) = outer.as_mut() {
        drop_direction(ports);
    }
    let (id, color, column, order) = (owner.id, owner.color, owner.column, owner.order);
    if chain.folded {
        let real = outer.take().unwrap_or_else(GraphPort::hop);
        let (ins, outs) = match chain.side {
            ChainSide::After => (GraphPort::hop(), real),
            ChainSide::Before => (real, GraphPort::hop()),
        };
        let names: Vec<String> = slots
            .iter()
            .map(|s| slot_title(&s.effect, plugins))
            .collect();
        nodes.push(GraphNode {
            id,
            title: format!("{len} FX"),
            kind_label: "",
            color,
            column,
            order,
            ins,
            outs,
            x: 0.0,
            y: 0.0,
            w: FX_W,
            chain: None,
            fx: Some(FxNode {
                target: chain.target,
                slot: 0,
                pos: 0,
                slot_id: slots
                    .first()
                    .map_or_else(String::new, |s| s.slot_id.clone()),
                detail: names.join(" › "),
                bypassed: slots.iter().all(|s| s.bypassed),
                count: len,
            }),
            group: None,
        });
        return;
    }
    let mut drawn: Vec<usize> = (0..len).collect();
    if let Some(d) = drag.filter(|d| d.owner == id && d.from < len) {
        let moved = drawn.remove(d.from);
        drawn.insert(d.to.min(drawn.len()), moved);
    }
    for (pos, slot_idx) in drawn.into_iter().enumerate() {
        let Some(slot) = slots.get(slot_idx) else {
            continue;
        };
        let is_outer = match chain.side {
            ChainSide::After => pos.saturating_add(1) == len,
            ChainSide::Before => pos == 0,
        };
        let real = if is_outer { outer.take() } else { None };
        let (ins, outs) = match chain.side {
            ChainSide::After => (GraphPort::hop(), real.unwrap_or_else(GraphPort::hop)),
            ChainSide::Before => (real.unwrap_or_else(GraphPort::hop), GraphPort::hop()),
        };
        nodes.push(GraphNode {
            id,
            title: slot_title(&slot.effect, plugins),
            kind_label: "",
            color,
            column,
            order,
            ins,
            outs,
            x: 0.0,
            y: 0.0,
            w: FX_W,
            chain: None,
            fx: Some(FxNode {
                target: chain.target.clone(),
                slot: slot_idx,
                pos,
                slot_id: slot.slot_id.clone(),
                detail: effect_detail(&slot.effect),
                bypassed: slot.bypassed,
                count: 1,
            }),
            group: None,
        });
    }
}

/// Auto-layout left edge of each column, widening gaps that hold effect chains.
fn column_x(nodes: &[GraphNode]) -> [f32; 3] {
    let mut after = [0_usize; 3];
    let mut before = [0_usize; 3];
    for n in nodes {
        let Some(c) = &n.chain else { continue };
        let side = match c.side {
            ChainSide::After => &mut after,
            ChainSide::Before => &mut before,
        };
        if let Some(m) = side.get_mut(col_index(n.column)) {
            *m = (*m).max(c.len.min(FX_PER_ROW));
        }
    }
    let gap = |left: usize, right: usize| {
        let chained = left.saturating_add(right);
        if chained == 0 {
            COL_GAP
        } else {
            (idx_f32(chained) * FX_STEP + CHAIN_WIRE_ROOM).max(COL_GAP)
        }
    };
    let [a0, a1, _] = after;
    let [b0, b1, b2] = before;
    let x0 = PAD + idx_f32(b0) * FX_STEP;
    let x1 = x0 + NODE_W + gap(a0, b1);
    let x2 = x1 + NODE_W + gap(a1, b2);
    [x0, x1, x2]
}

/// Assigns positions: remembered ones first, auto-layout columns for the rest, effect nodes
/// beside their owners.
fn layout(
    nodes: &mut [GraphNode],
    state: &UiState,
    drag: Option<&FxDrag>,
) -> (Option<Rect>, [f32; 3]) {
    let col_x = column_x(nodes);
    let mut order: Vec<usize> = (0..nodes.len())
        .filter(|&i| nodes.get(i).is_some_and(|n| n.fx.is_none()))
        .collect();
    order.sort_by_key(|&i| nodes.get(i).map(|n| (n.column, n.order)));
    let mut col_y = [PAD + 8.0; 3];
    for i in order {
        let Some(n) = nodes.get_mut(i) else { continue };
        let col = col_index(n.column);
        let auto_x = col_x.get(col).copied().unwrap_or(PAD);
        let slot = col_y.get_mut(col);
        let auto_y = slot.as_deref().copied().unwrap_or(PAD);
        if let Some(y) = slot {
            let (row_h, chain_len) = n
                .chain
                .as_ref()
                .map_or((n.height(), 0), |c| (c.row_height, c.len));
            *y += chain_span_height(row_h, chain_len) + ROW_GAP;
        }
        let remembered = match n.group {
            Some(g) => state.patchbay.groups.get(g).and_then(|grp| grp.pos),
            None => state.patchbay.positions.get(&n.id).copied(),
        };
        let (x, y) = remembered.unwrap_or((auto_x, auto_y));
        n.x = x;
        n.y = y;
    }
    place_effects(nodes, drag);
    (graph_bounds(nodes), col_x)
}

/// World-space bounding box of all nodes (including port overhangs).
fn graph_bounds(nodes: &[GraphNode]) -> Option<Rect> {
    let first = nodes.first()?;
    let mut min_x = first.x - OVERHANG;
    let mut min_y = first.y;
    let mut max_x = first.x + first.w + OVERHANG;
    let mut max_y = first.y + first.height();
    for n in nodes.iter().skip(1) {
        min_x = min_x.min(n.x - OVERHANG);
        min_y = min_y.min(n.y);
        max_x = max_x.max(n.x + n.w + OVERHANG);
        max_y = max_y.max(n.y + n.height());
    }
    Some(Rect::new(min_x, min_y, max_x - min_x, max_y - min_y))
}

/// Clamps `pan` so at least a strip of `bounds` stays reachable inside `viewport`.
fn clamp_pan(pan: (f32, f32), bounds: Option<Rect>, viewport: Rect) -> (f32, f32) {
    let Some(b) = bounds else {
        return (0.0, 0.0);
    };
    if viewport.w <= 0.0 || viewport.h <= 0.0 {
        return pan;
    }
    let keep_x = KEEP_VISIBLE.min(b.w).min(viewport.w * 0.5);
    let keep_y = KEEP_VISIBLE.min(b.h).min(viewport.h * 0.5);
    let max_x = viewport.w - keep_x - b.x;
    let min_x = (keep_x - (b.x + b.w)).min(max_x);
    let max_y = viewport.h - keep_y - b.y;
    let min_y = (keep_y - (b.y + b.h)).min(max_y);
    (pan.0.clamp(min_x, max_x), pan.1.clamp(min_y, max_y))
}

/// Adjusts `pan` so `target` sits inside `viewport` with `PAD` margin (or centered if wider/taller).
fn pan_to_reveal(pan: (f32, f32), target: Rect, viewport: Rect) -> (f32, f32) {
    let adjust_axis = |p: f32, start: f32, len: f32, view: f32| -> f32 {
        if view <= 0.0 {
            return p;
        }
        if len + 2.0 * PAD > view {
            return view * 0.5 - (start + len * 0.5);
        }
        let mut out = p;
        if start + len + out > view - PAD {
            out = view - PAD - (start + len);
        }
        if start + out < PAD {
            out = PAD - start;
        }
        out
    };
    (
        adjust_axis(pan.0, target.x, target.w, viewport.w),
        adjust_axis(pan.1, target.y, target.h, viewport.h),
    )
}

fn rect_contains(r: Rect, (x, y): (f32, f32)) -> bool {
    x >= r.x && x <= r.x + r.w && y >= r.y && y <= r.y + r.h
}

/// Lines effect nodes up beside their owner in wrapped rows; a dragged one follows the pointer.
fn place_effects(nodes: &mut [GraphNode], drag: Option<&FxDrag>) {
    let owners: HashMap<NodeId, (f32, f32, f32, f32, ChainSide, usize)> = nodes
        .iter()
        .filter_map(|n| {
            let c = n.chain.as_ref()?;
            Some((
                n.id,
                (n.x, n.y, n.w, chain_row_step(c.row_height), c.side, c.len),
            ))
        })
        .collect();
    for n in &mut *nodes {
        let Some(fx) = &n.fx else { continue };
        let Some(&(ox, oy, ow, row_step, side, len)) = owners.get(&n.id) else {
            continue;
        };
        (n.x, n.y) = chain_pos(ox, oy, ow, row_step, side, len, fx.pos);
        if let Some(d) = drag.filter(|d| d.moved && d.owner == n.id && d.from == fx.slot) {
            (n.x, n.y) = d.pos;
        }
    }
}

/// PipeWire links as wires. `alias` maps a grouped node to the group card that stands in for
/// it; links between two members of one group are inside the card and not drawn.
fn build_wires(state: &UiState, nodes: &[GraphNode], alias: &HashMap<NodeId, usize>) -> Vec<Wire> {
    // Node that draws a PipeWire node's real ports per direction (the owner, or the outer
    // effect node of its chain).
    let mut holder: HashMap<(NodeId, PortDirection), usize> = HashMap::new();
    for (&id, &card) in alias {
        holder.insert((id, PortDirection::Input), card);
        holder.insert((id, PortDirection::Output), card);
    }
    let mut port_idx: HashMap<PortId, (usize, PortDirection, usize)> = HashMap::new();
    for (ni, n) in nodes.iter().enumerate() {
        for dir in [PortDirection::Input, PortDirection::Output] {
            if n.has_real_ports(dir) {
                holder.entry((n.id, dir)).or_insert(ni);
            }
            for (pi, p) in n.ports(dir).iter().enumerate() {
                for id in &p.ids {
                    port_idx.insert(*id, (ni, dir, pi));
                }
            }
        }
    }
    let resolve = |node: NodeId, port: PortId, dir: PortDirection| -> Option<PortRef> {
        if let Some(&(ni, d, pi)) = port_idx.get(&port)
            && d == dir
        {
            return Some(PortRef {
                node: ni,
                dir,
                port: pi,
            });
        }
        let ni = *holder.get(&(node, dir))?;
        Some(PortRef {
            node: ni,
            dir,
            port: 0,
        })
    };

    let mut wires: Vec<Wire> = Vec::new();
    for link in &state.links {
        let (Some(from), Some(to)) = (
            resolve(link.output_node, link.output_port, PortDirection::Output),
            resolve(link.input_node, link.input_port, PortDirection::Input),
        ) else {
            continue;
        };
        if from.node == to.node && alias.contains_key(&link.output_node) {
            continue;
        }
        if let Some(existing) = wires.iter_mut().find(|w| w.from == from && w.to == to) {
            existing.links.push(link.id);
            continue;
        }
        let color = nodes
            .get(from.node)
            .map_or(state.theme.signal.node_stream_out, |n| n.color);
        wires.push(Wire {
            from,
            to,
            links: vec![link.id],
            color,
            chain: false,
        });
    }
    wires
}

/// The serial hops of every effect chain, owner included.
fn chain_wires(nodes: &[GraphNode]) -> Vec<Wire> {
    let mut wires = Vec::new();
    for (oi, owner) in nodes.iter().enumerate() {
        let Some(chain) = &owner.chain else { continue };
        let mut fx: Vec<(usize, usize)> = nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| n.id == owner.id)
            .filter_map(|(i, n)| n.fx.as_ref().map(|f| (f.pos, i)))
            .collect();
        if fx.is_empty() {
            continue;
        }
        fx.sort_unstable();
        let mut seq: Vec<usize> = fx.into_iter().map(|(_, i)| i).collect();
        match chain.side {
            ChainSide::After => seq.insert(0, oi),
            ChainSide::Before => seq.push(oi),
        }
        for pair in seq.windows(2) {
            let &[a, b] = pair else { continue };
            wires.push(Wire {
                from: PortRef {
                    node: a,
                    dir: PortDirection::Output,
                    port: 0,
                },
                to: PortRef {
                    node: b,
                    dir: PortDirection::Input,
                    port: 0,
                },
                links: Vec::new(),
                color: owner.color,
                chain: true,
            });
        }
    }
    wires
}

/// Control points of a left-to-right wire from `a` to `b` (loops around for backward links).
fn bezier(a: (f32, f32), b: (f32, f32)) -> [(f32, f32); 4] {
    let dx = ((b.0 - a.0) * 0.5).abs().max(60.0);
    [a, (a.0 + dx, a.1), (b.0 - dx, b.1), b]
}

fn bezier_at(p: [(f32, f32); 4], t: f32) -> (f32, f32) {
    let u = 1.0 - t;
    let (w0, w1, w2, w3) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
    (
        w0 * p[0].0 + w1 * p[1].0 + w2 * p[2].0 + w3 * p[3].0,
        w0 * p[0].1 + w1 * p[1].1 + w2 * p[2].1 + w3 * p[3].1,
    )
}

fn bezier_distance(p: [(f32, f32); 4], q: (f32, f32)) -> f32 {
    (0..=40_u8)
        .map(|i| {
            let (x, y) = bezier_at(p, f32::from(i) / 40.0);
            (x - q.0).hypot(y - q.1)
        })
        .fold(f32::INFINITY, f32::min)
}

fn wire_path(p: [(f32, f32); 4]) -> Path {
    let mut path = Path::new();
    path.move_to(p[0].0, p[0].1)
        .cubic_to(p[1].0, p[1].1, p[2].0, p[2].1, p[3].0, p[3].1);
    path
}

/// An effect node held by the pointer: a click opens it, a drag along the chain reorders.
#[derive(Debug, Clone)]
struct FxDrag {
    /// PipeWire node owning the chain.
    owner: NodeId,
    target: String,
    /// Daemon chain index of the held effect.
    from: usize,
    /// Chain position it would drop at.
    to: usize,
    grab_offset: (f32, f32),
    start: (f32, f32),
    /// Current top-left of the held node.
    pos: (f32, f32),
    moved: bool,
    /// Chain slot IDs in daemon order when the press started.
    slot_ids: Vec<String>,
}

/// Which mouse button initiated a canvas pan drag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PanButton {
    Primary,
    Middle,
}

/// Active or pending canvas pan drag.
#[derive(Debug, Clone, Copy)]
struct PanDrag {
    button: PanButton,
    /// Window-space pointer when the press started.
    start_pointer: (f32, f32),
    /// Camera pan when the press started.
    start_pan: (f32, f32),
    /// True once pointer travel passed `DRAG_SLOP` (always true for middle-click).
    moved: bool,
}

/// Per-view pointer interaction kept across frames.
#[derive(Debug, Clone, Default)]
struct Interaction {
    /// Port a connection drag started from.
    armed: Option<PortRef>,
    /// Node being moved and the grab offset inside it.
    moving: Option<(NodeId, f32, f32)>,
    /// Node header pressed and where, until the pointer travels far enough to move it.
    press: Option<(usize, (f32, f32))>,
    /// Effect node held by the pointer.
    fx_drag: Option<FxDrag>,
    /// Active or pending canvas pan drag.
    panning: Option<PanDrag>,
    /// Links behind the selected wire.
    selected: Vec<LinkId>,
    /// Window-space viewport rectangle of the canvas from the previous frame.
    viewport: Option<Rect>,
    /// Whether the DSP drawer was open when `viewport` was measured.
    viewport_drawer_open: bool,
    /// Group card double-clicked this frame, to open its panel.
    open_group: Option<usize>,
    /// Edges the dragged node snapped to, drawn as guide lines.
    guides: Vec<Guide>,
}

/// A line through the graph a dragged node lined up with, in graph units.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Guide {
    Vertical(f32),
    Horizontal(f32),
}

/// How close (in screen pixels) a dragged node's edge must come to another's to line up.
const SNAP_DIST: f32 = 8.0;

/// Where a node dragged to `at` lands: lined up with another node's edge when one is within
/// [`SNAP_DIST`], otherwise on the dot grid. Returns the spot and the edges it lined up with.
fn snap_node(graph: &Graph, moving: usize, at: (f32, f32), zoom: f32) -> ((f32, f32), Vec<Guide>) {
    let Some(node) = graph.nodes.get(moving) else {
        return (at, Vec::new());
    };
    let (w, h) = (node.w, node.height());
    let reach = SNAP_DIST / zoom;
    let others = graph
        .nodes
        .iter()
        .enumerate()
        .filter(|&(i, n)| i != moving && n.fx.is_none());
    // Best (distance, snapped coordinate, guide line) per axis.
    let mut best_x: Option<(f32, f32, f32)> = None;
    let mut best_y: Option<(f32, f32, f32)> = None;
    let offer = |best: &mut Option<(f32, f32, f32)>, mine: f32, theirs: f32, shift: f32| {
        let d = (mine - theirs).abs();
        if d <= reach && best.is_none_or(|(bd, _, _)| d < bd) {
            *best = Some((d, theirs - shift, theirs));
        }
    };
    for (_, o) in others {
        let (ow, oh) = (o.w, o.height());
        // Left to left, right to right, and centres; tops, bottoms, and middles.
        offer(&mut best_x, at.0, o.x, 0.0);
        offer(&mut best_x, at.0 + w, o.x + ow, w);
        offer(&mut best_x, at.0 + w / 2.0, o.x + ow / 2.0, w / 2.0);
        offer(&mut best_y, at.1, o.y, 0.0);
        offer(&mut best_y, at.1 + h, o.y + oh, h);
        offer(&mut best_y, at.1 + h / 2.0, o.y + oh / 2.0, h / 2.0);
    }
    let grid = |v: f32| (v / GRID_STEP).round() * GRID_STEP;
    let mut guides = Vec::new();
    let x = best_x.map_or_else(
        || grid(at.0),
        |(_, x, line)| {
            guides.push(Guide::Vertical(line));
            x
        },
    );
    let y = best_y.map_or_else(
        || grid(at.1),
        |(_, y, line)| {
            guides.push(Guide::Horizontal(line));
            y
        },
    );
    ((x, y), guides)
}

/// One mouse button's state for a single frame.
#[derive(Debug, Clone, Copy)]
struct ButtonState {
    pressed: bool,
    released: bool,
    down: bool,
}

/// Primary and middle mouse button states for a single frame.
#[derive(Debug, Clone, Copy)]
struct PointerButtons {
    primary: ButtonState,
    middle: ButtonState,
}

/// Window rects of the floating panels drawn last frame in draw order (`Some(g)` for group `g`,
/// `None` for the floating effects panel), which canvases drawn under them ignore.
#[derive(Debug, Clone, Default)]
struct Overlays(Vec<(Option<usize>, Rect)>);

impl Overlays {
    fn cover_for(&self, scope: Scope, p: (f32, f32)) -> bool {
        let start = match scope {
            Scope::Main => 0,
            Scope::Group(g) => self
                .0
                .iter()
                .position(|(owner, _)| *owner == Some(g))
                .map_or(self.0.len(), |i| i + 1),
        };
        self.0
            .get(start..)
            .is_some_and(|above| above.iter().any(|&(_, r)| rect_contains(r, p)))
    }
}

/// Renders the Patchbay node graph, the effects panel docked under it or floating over it, and
/// an open panel per expanded group.
pub(crate) fn view_patchbay(state: &mut UiState, ui: &mut Ui<'_>) {
    let theme = ui.theme();
    let mut actions = Vec::new();
    let overlays = ui.local_mut("patchbay-overlays", Overlays::default, |o| o.clone());
    let drawer = state.dsp_drawer_open && state.fx_target().is_some();
    let docked = drawer && !state.patchbay.fx_floating;

    let (graph, mut it, hover) = prepare_scope(state, Scope::Main, &overlays, ui, &mut actions);
    ui.column().fill().bg(theme.background).children(|ui| {
        render_toolbar(state, &graph, &theme, &it, &mut actions, ui);
        ui.separator();
        render_canvas(state, &graph, &theme, hover, &mut it, &mut actions, ui);
        if docked && let Some(target) = state.fx_target() {
            ui.separator();
            render_dsp_drawer(state, &target, &theme, &mut actions, ui);
        }
    });

    // Floating panels are declared last so they draw over the graph.
    let mut drawn = Overlays::default();
    let mut ungroup = None;
    let mut esc = EscapeKey::Available;
    for g in 0..state.patchbay.groups.len() {
        if state
            .patchbay
            .groups
            .get(g)
            .is_some_and(|grp| grp.pane.is_open())
        {
            let (did_ungroup, group_esc) =
                render_group_panel(state, g, &theme, &overlays, &mut drawn, &mut actions, ui);
            if group_esc == EscapeKey::Consumed {
                esc = EscapeKey::Consumed;
            }
            if did_ungroup {
                ungroup = Some(g);
            }
        }
    }
    if drawer && !docked {
        render_floating_fx(state, &theme, &mut drawn, &mut actions, ui);
    }

    if let Some(g) = it.open_group.take()
        && let Some(group) = state.patchbay.groups.get_mut(g)
    {
        group.pane.open(());
        group.framed = false;
    }
    if ui.shortcut_pressed(Shortcut::command('g')) {
        state.group_selection();
    }
    finish_scope(state, Scope::Main, it, esc, &mut actions, ui);
    if let Some(g) = ungroup {
        state.ungroup(g);
    }
    ui.local_mut("patchbay-overlays", Overlays::default, |o| *o = drawn);
    apply_actions(state, actions);
}

/// Handles this frame's pointer on the canvas of `scope` and returns its graph, interaction
/// state, and the hovered graph point.
fn prepare_scope(
    state: &mut UiState,
    scope: Scope,
    overlays: &Overlays,
    ui: &mut Ui<'_>,
    actions: &mut Vec<MixerAction>,
) -> (Graph, Interaction, Option<(f32, f32)>) {
    let mut it = ui.local_mut(("patchbay", scope), Interaction::default, |i| i.clone());
    let before = Graph::build(state, it.fx_drag.as_ref(), scope);
    if it.armed.is_some_and(|a| a.node >= before.nodes.len()) {
        it.armed = None;
    }
    // The graph under a floating panel drawn above it does not see the pointer.
    let window_pointer = ui
        .input()
        .pointer
        .filter(|&p| !overlays.cover_for(scope, p));

    let dragging_before = it.moving.is_some() || it.fx_drag.is_some();
    let input = ui.input();
    let pointer_active = input.down || input.pressed || input.released;
    handle_pointer(state, &before, window_pointer, &mut it, actions, ui);
    let dragging_after = it.moving.is_some() || it.fx_drag.is_some();
    // Rebuild only when pointer interaction could have moved a node or effect this frame.
    let graph = if dragging_before || dragging_after || pointer_active {
        Graph::build(state, it.fx_drag.as_ref(), scope)
    } else {
        before
    };
    let drawer_docked = scope == Scope::Main
        && state.dsp_drawer_open
        && state.fx_target().is_some()
        && !state.patchbay.fx_floating;
    let viewport_fresh = it.viewport_drawer_open == drawer_docked;
    let reveal = scope == Scope::Main && state.patchbay.reveal.is_some();
    if let Some(vp) = it.viewport.filter(|vp| vp.w > 0.0 && vp.h > 0.0) {
        if viewport_fresh {
            let view = scope_view(state, scope);
            let mut pan = view.pan;
            // A group panel starts with its members' top-left corner in view, wherever they
            // sit on the main graph.
            if let Scope::Group(g) = scope
                && let Some(group) = state.patchbay.groups.get_mut(g)
                && !group.framed
                && let Some(b) = graph.bounds
            {
                group.framed = true;
                pan = (PAD - b.x * view.zoom, PAD - b.y * view.zoom);
            }
            if reveal
                && let Some(target) = state.patchbay.reveal.take()
                && let Some(rect) = graph.reveal_bounds(&target)
            {
                pan = pan_to_reveal(pan, view.scaled(Some(rect)).unwrap_or(rect), vp);
            }
            set_scope_pan(state, scope, clamp_pan(pan, view.scaled(graph.bounds), vp));
        } else if reveal {
            ui.request_repaint();
        }
    } else if reveal {
        ui.request_repaint();
    }
    // The panel is measured on its first frame, framed on the next.
    if let Scope::Group(g) = scope
        && state.patchbay.groups.get(g).is_some_and(|grp| !grp.framed)
    {
        ui.request_repaint();
    }
    it.viewport_drawer_open = drawer_docked;

    let view = scope_view(state, scope);
    let hover = it
        .viewport
        .zip(window_pointer)
        .filter(|&(vp, p)| rect_contains(vp, p))
        .map(|(vp, (x, y))| view.to_graph((x - vp.x, y - vp.y)));
    (graph, it, hover)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EscapeKey {
    Available,
    Consumed,
}

/// Keys for the canvas of `scope`, then keeps its interaction state for the next frame.
/// Returns [`EscapeKey::Consumed`] if `Escape` was handled by this scope.
fn finish_scope(
    state: &UiState,
    scope: Scope,
    mut it: Interaction,
    esc: EscapeKey,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) -> EscapeKey {
    if (ui.key_pressed(Key::Delete) || ui.key_pressed(Key::Backspace)) && !it.selected.is_empty() {
        let unlinks = it.selected.drain(..).map(UiCommand::UnlinkLink);
        actions.extend(unlinks.map(MixerAction::Command));
    }
    let mut handled = esc;
    if ui.key_pressed(Key::Escape) && handled == EscapeKey::Available {
        if it.armed.is_some() || !it.selected.is_empty() {
            it.armed = None;
            it.selected.clear();
            handled = EscapeKey::Consumed;
        } else if scope == Scope::Main && state.dsp_drawer_open {
            actions.push(MixerAction::CloseEffects);
            handled = EscapeKey::Consumed;
        }
    }
    ui.local_mut(("patchbay", scope), Interaction::default, |i| *i = it);
    handled
}

/// Window rect of a floating pane drawn with `geom`, which the graph under it ignores.
fn pane_rect(geom: PaneGeometry) -> Rect {
    Rect::new(geom.at.0, geom.at.1, geom.size.0, geom.size.1)
}

/// The floating panel of group `g`, with its members drawn as a graph of their own. Returns
/// `(ungroup_pressed, escape_state)`.
fn render_group_panel(
    state: &mut UiState,
    g: usize,
    theme: &Theme,
    overlays: &Overlays,
    drawn: &mut Overlays,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) -> (bool, EscapeKey) {
    let Some(group) = state.patchbay.groups.get(g) else {
        return (false, EscapeKey::Available);
    };
    let (geom, name, members) = (
        group.pane.snapshot(),
        group.name.clone(),
        group.members.len(),
    );
    let scope = Scope::Group(g);
    let (graph, mut it, hover) = prepare_scope(state, scope, overlays, ui, actions);
    let present = graph.nodes.iter().filter(|n| n.fx.is_none()).count();
    let mut ungroup = false;
    let outcome = floating_fill_pane(ui, ("patchbay-group", g), &name, geom, |ui| {
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            let missing = members.saturating_sub(present);
            let summary = if missing == 0 {
                format!("{present} nodes")
            } else {
                format!("{present} nodes · {missing} not present")
            };
            ui.text(summary)
                .text_size(11)
                .text_color(theme.muted_foreground);
            ui.spacer();
            ungroup = ui
                .button("Ungroup")
                .icon(IconName::Layers)
                .ghost()
                .small()
                .tooltip("Put these nodes back on the graph")
                .clicked();
        });
        render_canvas(state, &graph, theme, hover, &mut it, actions, ui);
    });
    drawn.0.push((Some(g), pane_rect(outcome.geom)));
    let esc = finish_scope(state, scope, it, EscapeKey::Available, actions, ui);
    if let Some(stored) = state.patchbay.groups.get_mut(g) {
        stored.pane.apply(outcome);
    }
    (ungroup, esc)
}

/// The effects panel popped out of the dock, floating over the graph. Its close button closes
/// the effects; the dock button in its toolbar puts it back under the graph.
fn render_floating_fx(
    state: &mut UiState,
    theme: &Theme,
    drawn: &mut Overlays,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    let Some(target) = state.fx_target() else {
        return;
    };
    let title = format!("Effects · {}", target.label);
    let geom = state.patchbay.fx_pane.snapshot();
    let outcome = floating_fill_pane(ui, "patchbay-fx", &title, geom, |ui| {
        render_dsp_drawer(state, &target, theme, actions, ui);
    });
    drawn.0.push((None, pane_rect(outcome.geom)));
    if outcome.closed {
        actions.push(MixerAction::CloseEffects);
    }
    state.patchbay.fx_pane.apply(outcome);
}

fn render_canvas(
    state: &UiState,
    graph: &Graph,
    theme: &Theme,
    pointer: Option<(f32, f32)>,
    it: &mut Interaction,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    let view = scope_view(state, graph.scope);
    let hovered_wire = pointer.and_then(|p| graph.wire_at(p));
    let ((), resp) = ui
        .column()
        .w_fill()
        .h_fill()
        .overflow_hidden()
        .children_with_response(|ui| {
            ui.row().w_fill().h_fill().overflow_hidden().children(|ui| {
                ui.stack().w_fill().h_fill().children(|ui| {
                    render_wires(graph, theme, view, pointer, hovered_wire, it, ui);
                    render_column_labels(graph, theme, view, ui);
                    for idx in 0..graph.nodes.len() {
                        ui.key(("pb-node", idx), |ui| {
                            if graph.nodes.get(idx).is_some_and(|n| n.fx.is_some()) {
                                render_fx_node(state, graph, idx, theme, pointer, it, ui);
                            } else if render_node(state, graph, idx, theme, pointer, it, ui) {
                                it.open_group = graph.nodes.get(idx).and_then(|n| n.group);
                            }
                            if let Some(node) = graph.nodes.get(idx)
                                && render_header_button(node, view, ui)
                            {
                                if let Some(g) = node.group {
                                    it.open_group = Some(g);
                                } else if let Some(target) = node.chain_target() {
                                    actions.push(MixerAction::ToggleChainFold(target.to_owned()));
                                }
                            }
                        });
                    }
                    render_insert_chips(state, graph, view, it, actions, ui);
                    if render_unlink_button(graph, view, it, ui) {
                        let unlinks = it.selected.drain(..).map(UiCommand::UnlinkLink);
                        actions.extend(unlinks.map(MixerAction::Command));
                    }
                });
            });
        });
    it.viewport = Some(resp.rect());
}

/// This frame's scroll wheel over the canvas.
#[derive(Debug, Clone, Copy)]
struct Wheel {
    dx: f32,
    dy: f32,
    /// Shift held: a vertical wheel pans sideways.
    shift: bool,
    /// Ctrl held: the wheel zooms.
    zoom: bool,
}

impl Wheel {
    fn moved(self) -> bool {
        self.dx != 0.0 || self.dy != 0.0
    }
}

/// Pans the canvas with the wheel, or zooms it around canvas point `cursor` with Ctrl held.
fn scroll_view(state: &mut UiState, graph: &Graph, vp: Rect, cursor: (f32, f32), wheel: Wheel) {
    let view = scope_view(state, graph.scope);
    let next = if wheel.zoom {
        // Wheel down (positive) zooms out, as in maps and other node editors, and the graph
        // point under the pointer stays where it is.
        let zoom = (view.zoom * (-wheel.dy * 0.004).exp()).clamp(ZOOM_RANGE.0, ZOOM_RANGE.1);
        let anchor = view.to_graph(cursor);
        View {
            pan: (cursor.0 - anchor.0 * zoom, cursor.1 - anchor.1 * zoom),
            zoom,
        }
    } else {
        let (dx, dy) = if wheel.shift && wheel.dx == 0.0 {
            (wheel.dy, 0.0)
        } else {
            (wheel.dx, wheel.dy)
        };
        View {
            pan: (view.pan.0 - dx, view.pan.1 - dy),
            zoom: view.zoom,
        }
    };
    set_scope_zoom(state, graph.scope, next.zoom);
    set_scope_pan(
        state,
        graph.scope,
        clamp_pan(next.pan, next.scaled(graph.bounds), vp),
    );
}

fn handle_pointer(
    state: &mut UiState,
    graph: &Graph,
    window_pointer: Option<(f32, f32)>,
    it: &mut Interaction,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    let input = ui.input();
    let buttons = PointerButtons {
        primary: ButtonState {
            pressed: input.pressed,
            released: input.released,
            down: input.down,
        },
        middle: ButtonState {
            pressed: input.middle_pressed,
            released: input.middle_released,
            down: input.middle_down,
        },
    };
    let wheel = Wheel {
        dx: input.scroll_x,
        dy: input.scroll,
        shift: input.shift,
        zoom: input.command,
    };
    let Some((vp, win_p)) = it.viewport.zip(window_pointer) else {
        if buttons.primary.released {
            it.armed = None;
            it.moving = None;
            it.guides.clear();
            it.press = None;
            it.fx_drag = None;
        }
        if buttons.primary.released || buttons.middle.released {
            it.panning = None;
        }
        return;
    };
    let in_viewport = rect_contains(vp, win_p);
    if in_viewport && wheel.moved() {
        scroll_view(state, graph, vp, (win_p.0 - vp.x, win_p.1 - vp.y), wheel);
        ui.request_repaint();
    }

    let view = scope_view(state, graph.scope);
    let pan = view.pan;
    let p = view.to_graph((win_p.0 - vp.x, win_p.1 - vp.y));
    // Shift+click picks a node for grouping instead of moving it or opening its effects.
    let pick = (graph.scope == Scope::Main && ui.input().shift)
        .then(|| graph.node_at(p))
        .flatten()
        .and_then(|ni| graph.nodes.get(ni))
        .filter(|n| n.fx.is_none() && n.group.is_none())
        .map(|n| n.id);

    if buttons.middle.pressed
        && in_viewport
        && it.armed.is_none()
        && it.moving.is_none()
        && it.fx_drag.is_none()
    {
        it.panning = Some(PanDrag {
            button: PanButton::Middle,
            start_pointer: win_p,
            start_pan: pan,
            moved: true,
        });
    } else if buttons.primary.pressed
        && in_viewport
        && let Some(id) = pick
    {
        state.toggle_node_selected(id);
    } else if buttons.primary.pressed && in_viewport && it.panning.is_none() {
        on_press(graph, p, win_p, pan, view.zoom, it, actions);
    }

    drag_pan(state, graph, vp, win_p, it, buttons, ui);
    drag_node(state, graph, p, it, buttons.primary, ui);
    drag_effect(state, graph, p, it, buttons.primary, actions, ui);

    if let Some(from) = it.armed {
        ui.set_cursor(cpui::CursorIcon::Crosshair);
        if buttons.primary.released {
            let cmd = graph
                .port_at(p)
                .and_then(|to| graph.connect(from, to))
                .or_else(|| graph.node_at(p).and_then(|n| graph.connect_node(from, n)));
            actions.extend(cmd.map(MixerAction::Command));
            it.armed = None;
        }
        ui.request_repaint();
    } else if in_viewport
        && it.moving.is_none()
        && it.fx_drag.is_none()
        && it.panning.is_none()
        && graph.port_at(p).is_none()
        && graph.node_at(p).is_none()
        && graph.wire_at(p).is_none()
    {
        ui.set_cursor(cpui::CursorIcon::Grab);
    }
}

fn on_press(
    graph: &Graph,
    p: (f32, f32),
    win_p: (f32, f32),
    pan: (f32, f32),
    zoom: f32,
    it: &mut Interaction,
    actions: &mut Vec<MixerAction>,
) {
    if let Some(port) = graph.port_at(p) {
        it.armed = Some(port);
        return;
    }
    if let Some(ni) = graph.node_at(p) {
        let Some(n) = graph.nodes.get(ni) else {
            return;
        };
        // The header button (fold, or open a group) handles its own click (hidden below 0.75 zoom).
        if zoom >= 0.75 && n.has_header_button() && n.in_header_button(p) {
            return;
        }
        if let Some(fx) = n.fx.as_ref().filter(|fx| fx.count > 1) {
            // A folded chain opens on its first effect; its effects are reordered unfolded.
            actions.push(MixerAction::OpenChain(fx.target.clone()));
        } else if let Some(fx) = &n.fx {
            if n.in_bypass_dot(p) {
                actions.push(MixerAction::Command(UiCommand::ToggleEffectBypass {
                    target: fx.target.clone(),
                    slot_id: fx.slot_id.clone(),
                }));
            } else {
                it.fx_drag = Some(FxDrag {
                    owner: n.id,
                    target: fx.target.clone(),
                    from: fx.slot,
                    to: fx.pos,
                    grab_offset: (p.0 - n.x, p.1 - n.y),
                    start: p,
                    pos: (n.x, n.y),
                    moved: false,
                    slot_ids: graph.chain_slot_ids(n.id),
                });
            }
        } else if n.in_header(p) {
            it.moving = Some((n.id, p.0 - n.x, p.1 - n.y));
            it.press = Some((ni, p));
        }
        return;
    }
    if let Some(wi) = graph.wire_at(p) {
        it.selected = graph
            .wires
            .get(wi)
            .map_or_else(Vec::new, |w| w.links.clone());
    } else {
        it.selected.clear();
        it.panning = Some(PanDrag {
            button: PanButton::Primary,
            start_pointer: win_p,
            start_pan: pan,
            moved: false,
        });
    }
}

/// Pans the viewport while a background or middle-button drag is held.
fn drag_pan(
    state: &mut UiState,
    graph: &Graph,
    viewport: Rect,
    win_p: (f32, f32),
    it: &mut Interaction,
    buttons: PointerButtons,
    ui: &mut Ui<'_>,
) {
    let Some(mut pan) = it.panning else {
        return;
    };
    let btn = match pan.button {
        PanButton::Primary => buttons.primary,
        PanButton::Middle => buttons.middle,
    };
    if btn.down {
        let dx = win_p.0 - pan.start_pointer.0;
        let dy = win_p.1 - pan.start_pointer.1;
        if !pan.moved && dx.hypot(dy) > DRAG_SLOP {
            pan.moved = true;
        }
        if pan.moved {
            set_scope_pan(
                state,
                graph.scope,
                clamp_pan(
                    (pan.start_pan.0 + dx, pan.start_pan.1 + dy),
                    scope_view(state, graph.scope).scaled(graph.bounds),
                    viewport,
                ),
            );
            ui.set_cursor(cpui::CursorIcon::Grabbing);
            ui.request_repaint();
        }
    }
    it.panning = if btn.down && !btn.released {
        Some(pan)
    } else {
        None
    };
}

/// Moves a node by its header once the pointer travels; a click opens its effects instead.
fn drag_node(
    state: &mut UiState,
    graph: &Graph,
    p: (f32, f32),
    it: &mut Interaction,
    buttons: ButtonState,
    ui: &mut Ui<'_>,
) {
    let Some((id, gx, gy)) = it.moving else {
        return;
    };
    let travelled = it
        .press
        .is_none_or(|(_, at)| (p.0 - at.0).hypot(p.1 - at.1) > DRAG_SLOP);
    if buttons.down && travelled {
        it.press = None;
        let free = (p.0 - gx, p.1 - gy);
        let index = graph
            .nodes
            .iter()
            .position(|n| n.id == id && n.fx.is_none());
        // Shift drags freely; otherwise the node lines up with others or lands on the grid.
        let (at, guides) = match index {
            Some(i) if !ui.input().shift => {
                snap_node(graph, i, free, scope_view(state, graph.scope).zoom)
            }
            _ => (free, Vec::new()),
        };
        it.guides = guides;
        let group = index.and_then(|i| graph.nodes.get(i)).and_then(|n| n.group);
        match group.and_then(|g| state.patchbay.groups.get_mut(g)) {
            Some(grp) => grp.pos = Some(at),
            None => {
                state.patchbay.positions.insert(id, at);
            }
        }
        ui.set_cursor(cpui::CursorIcon::Grabbing);
    }
    if buttons.released || !buttons.down {
        if let Some((ni, _)) = it.press.take()
            && let Some(chain) = graph.nodes.get(ni).and_then(|n| n.chain.as_ref())
        {
            state.open_chain(&chain.target);
        }
        it.moving = None;
        it.guides.clear();
    }
}

/// Reorders a held effect node along its chain, or opens it on a click.
fn drag_effect(
    state: &mut UiState,
    graph: &Graph,
    p: (f32, f32),
    it: &mut Interaction,
    buttons: ButtonState,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    let Some(mut d) = it.fx_drag.take() else {
        return;
    };
    if buttons.down {
        if !d.moved && (p.0 - d.start.0).hypot(p.1 - d.start.1) > DRAG_SLOP {
            d.moved = true;
        }
        if d.moved {
            d.pos = (p.0 - d.grab_offset.0, p.1 - d.grab_offset.1);
            d.to = graph.nearest_chain_pos(d.owner, d.pos);
            ui.set_cursor(cpui::CursorIcon::Grabbing);
            ui.request_repaint();
        }
    }
    if buttons.down && !buttons.released {
        it.fx_drag = Some(d);
        return;
    }
    if d.moved && d.to != d.from && d.from < d.slot_ids.len() {
        let mut slot_ids = d.slot_ids;
        let held = slot_ids.remove(d.from);
        slot_ids.insert(d.to.min(slot_ids.len()), held);
        actions.push(MixerAction::Command(UiCommand::ReorderEffects {
            target: d.target.clone(),
            slot_ids,
        }));
        state.open_fx(&d.target, d.to);
    } else {
        state.open_fx(&d.target, d.from);
    }
}

fn render_toolbar(
    state: &mut UiState,
    graph: &Graph,
    theme: &Theme,
    it: &Interaction,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    ui.row()
        .w_fill()
        .h(40)
        .px(16)
        .items_center()
        .gap(10)
        .bg(theme.surface)
        .overflow_hidden()
        .children(|ui| {
            ui.text("Patchbay").font_semibold();
            let links: usize = graph.wires.iter().map(|w| w.links.len()).sum();
            let nodes = graph.nodes.iter().filter(|n| n.fx.is_none()).count();
            let effects = graph.nodes.len().saturating_sub(nodes);
            ui.text(format!("{nodes} nodes · {effects} effects · {links} links"))
                .text_size(11)
                .truncate()
                .text_color(theme.muted_foreground);
            ui.row().w(8).children(|_| {});
            let mut grouping = state.patchbay.grouping;
            if ui
                .segmented(&mut grouping)
                .aria_label("Port grouping")
                .small()
                .children(|g| {
                    g.item(PortGrouping::Channels, "Channels");
                    g.item(PortGrouping::Bundled, "Bundled");
                })
            {
                state.patchbay.grouping = grouping;
            }
            if ui
                .button("Group")
                .icon(IconName::Layers)
                .ghost()
                .small()
                .disabled(!state.can_group_selection())
                .tooltip("Group the Shift-clicked nodes into one card · Ctrl+G")
                .clicked()
            {
                state.group_selection();
            }
            if ui
                .button("Arrange")
                .icon(IconName::Layers)
                .ghost()
                .small()
                .tooltip("Reset node positions and pan to the automatic layout")
                .clicked()
            {
                state.patchbay.positions.clear();
                for grp in &mut state.patchbay.groups {
                    grp.pos = None;
                }
                state.patchbay.pan = (0.0, 0.0);
                state.patchbay.zoom = 1.0;
            }
            if ui
                .button("Center")
                .icon(IconName::Locate)
                .ghost()
                .small()
                .icon_only()
                .tooltip("Reset pan and zoom")
                .clicked()
            {
                state.patchbay.pan = (0.0, 0.0);
                state.patchbay.zoom = 1.0;
            }
            if ui
                .button("Refresh")
                .icon(IconName::Refresh)
                .ghost()
                .small()
                .icon_only()
                .tooltip("Refresh graph from klangd")
                .clicked()
            {
                actions.push(MixerAction::Command(UiCommand::Refresh));
            }
            ui.spacer();
            let (hint, color) = toolbar_hint(graph, it, &state.patchbay.selection, theme);
            ui.text(&hint)
                .text_size(11)
                .truncate()
                .text_color(color)
                .tooltip(&hint);
        });
}

fn toolbar_hint(
    graph: &Graph,
    it: &Interaction,
    picked: &[NodeId],
    theme: &Theme,
) -> (String, Color) {
    if let Some(a) = it.armed {
        let name = graph.nodes.get(a.node).map_or("", |n| n.title.as_str());
        (
            format!("Linking from {name}: release on a port or node · Esc cancels"),
            theme.accent,
        )
    } else if it.fx_drag.as_ref().is_some_and(|d| d.moved) {
        (
            "Release to reorder the effect chain".to_owned(),
            theme.accent,
        )
    } else if !it.selected.is_empty() {
        (
            "Press Delete or click Unlink to disconnect · Esc deselects".to_owned(),
            theme.accent,
        )
    } else if it.moving.is_some() && it.press.is_none() {
        (
            "Snaps to the grid and lines up with other nodes · hold Shift to place freely"
                .to_owned(),
            theme.accent,
        )
    } else if !picked.is_empty() {
        (
            format!(
                "{} picked · Shift-click more, then Group (Ctrl+G)",
                picked.len()
            ),
            theme.accent,
        )
    } else {
        (
            "Drag background or middle-drag to pan · Ctrl+scroll to zoom · click a channel or device for effects · drag port to port to link · Shift-click to pick nodes to group"
                .to_owned(),
            theme.muted_foreground,
        )
    }
}

/// A small "Unlink" pill at the midpoint of the selected wire; returns `true` when clicked.
fn render_unlink_button(graph: &Graph, view: View, it: &Interaction, ui: &mut Ui<'_>) -> bool {
    if it.selected.is_empty() {
        return false;
    }
    let Some(mid) = graph
        .wires
        .iter()
        .find(|w| w.links == it.selected)
        .and_then(|w| graph.wire_points(w))
        .map(|pts| bezier_at(pts, 0.5))
    else {
        return false;
    };
    let mut clicked = false;
    ui.row()
        .offset(view.x(mid.0) - 32.0, view.y(mid.1) - 11.0)
        .children(|ui| {
            clicked = ui
                .button("Unlink")
                .danger()
                .small()
                .aria_label("Disconnect selected link")
                .clicked();
        });
    clicked
}

/// `+` chips along the open chain, each inserting an effect at its position.
fn render_insert_chips(
    state: &UiState,
    graph: &Graph,
    view: View,
    it: &Interaction,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    if it.fx_drag.as_ref().is_some_and(|d| d.moved) || it.moving.is_some() {
        return;
    }
    let Some(target) = state.fx_target().filter(|_| state.dsp_drawer_open) else {
        return;
    };
    let Some(oi) = graph.owner_of(target.id) else {
        return;
    };
    for (index, (cx, cy)) in graph.insert_points(oi) {
        ui.key(("fx-insert", index), |ui| {
            ui.row()
                .offset(view.x(cx) - 12.0, view.y(cy) - 12.0)
                .children(|ui| {
                    let trigger = ui
                        .button("Insert effect")
                        .icon(IconName::Plus)
                        .small()
                        .icon_only()
                        .tooltip("Insert an effect here")
                        .response();
                    ui.dropdown_menu(&trigger).children(|ui| {
                        add_effect_items(state, target.id, Some(index), actions, ui);
                    });
                });
        });
    }
}

fn render_column_labels(graph: &Graph, theme: &Theme, view: View, ui: &mut Ui<'_>) {
    for (col, label) in [
        (Column::Sources, "SOURCES"),
        (Column::Klang, "KLANG"),
        (Column::Sinks, "DESTINATIONS"),
    ] {
        // Label each column at the left edge of its auto-layout slot.
        let x = graph.col_x.get(col_index(col)).copied().unwrap_or(PAD);
        if graph
            .nodes
            .iter()
            .any(|n| n.column == col && n.fx.is_none())
        {
            ui.row().offset(view.x(x), view.y(14.0)).children(|ui| {
                ui.text(label)
                    .text_size(10)
                    .font_semibold()
                    .text_color(theme.muted_foreground.alpha(0.6));
            });
        }
    }
}

fn shift_bezier(pts: [(f32, f32); 4], view: View) -> [(f32, f32); 4] {
    pts.map(|p| view.point(p))
}

fn render_wires(
    graph: &Graph,
    theme: &Theme,
    view: View,
    pointer: Option<(f32, f32)>,
    hovered: Option<usize>,
    it: &Interaction,
    ui: &mut Ui<'_>,
) {
    let preview = it.armed.zip(pointer).and_then(|(a, p)| {
        let node = graph.nodes.get(a.node)?;
        let start = node.port_pos(a.dir, a.port);
        let pts = match a.dir {
            PortDirection::Output => bezier(start, p),
            PortDirection::Input => bezier(p, start),
        };
        Some((shift_bezier(pts, view), node.color))
    });
    let grid = theme.muted_foreground.alpha(0.22);
    let guide = theme.accent.alpha(0.6);
    let zoom = view.zoom;
    let total: usize = graph.wires.iter().map(|w| w.links.len()).sum();
    ui.canvas(Sizing::FILL, Sizing::FILL)
        .track_pointer()
        .aria_role(Role::Group)
        .aria_label("Patchbay graph")
        .aria_value(format!("{} nodes, {total} links", graph.nodes.len()))
        .paint(|p| {
            let (w, h) = p.size();
            // Infinite dot grid that pans and zooms with the graph, and that dragged nodes snap
            // to. Every other dot is dropped when zoomed far out, so it never turns to noise.
            let step = if GRID_STEP * zoom < 12.0 {
                2.0 * GRID_STEP * zoom
            } else {
                GRID_STEP * zoom
            };
            let start_x = view.pan.0.rem_euclid(step);
            let start_y = view.pan.1.rem_euclid(step);
            let mut y = start_y;
            while y < h {
                let mut x = start_x;
                while x < w {
                    p.rect(Rect::new(x - 1.0, y - 1.0, 2.0, 2.0), grid);
                    x += step;
                }
                y += step;
            }
            // Alignment guides while a node is dragged onto another's edge.
            for g in &it.guides {
                match *g {
                    Guide::Vertical(gx) => p.rect(Rect::new(view.x(gx) - 0.5, 0.0, 1.0, h), guide),
                    Guide::Horizontal(gy) => {
                        p.rect(Rect::new(0.0, view.y(gy) - 0.5, w, 1.0), guide);
                    }
                }
            }
            for (i, wire) in graph.wires.iter().enumerate() {
                let Some(pts) = graph.wire_points(wire) else {
                    continue;
                };
                let selected = !wire.chain && !it.selected.is_empty() && it.selected == wire.links;
                let (width, color) = if wire.chain {
                    (3.0, wire.color)
                } else if selected {
                    (3.0, theme.foreground)
                } else if hovered == Some(i) {
                    (3.0, wire.color.mix(theme.foreground, 0.3))
                } else {
                    (2.0, wire.color.alpha(0.8))
                };
                p.stroke_path(
                    &wire_path(shift_bezier(pts, view)),
                    StrokeStyle::new((width * zoom).max(1.0)),
                    color,
                );
            }
            if let Some((pts, color)) = preview {
                p.stroke_path(
                    &wire_path(pts),
                    StrokeStyle::new((2.0 * zoom).max(1.0)),
                    color.alpha(0.7),
                );
            }
        });
}

/// What port dots need besides the node itself.
struct PortPaint {
    connected: HashSet<(PortDirection, usize)>,
    hovered: Option<PortRef>,
    hole: Color,
    label: Color,
}

impl PortPaint {
    fn new(graph: &Graph, idx: usize, pointer: Option<(f32, f32)>, theme: &Theme) -> Self {
        let connected = graph
            .wires
            .iter()
            .flat_map(|w| {
                [
                    (w.from.node, w.from.dir, w.from.port),
                    (w.to.node, w.to.dir, w.to.port),
                ]
            })
            .filter(|(n, _, _)| *n == idx)
            .map(|(_, d, p)| (d, p))
            .collect();
        Self {
            connected,
            hovered: pointer
                .and_then(|p| graph.port_at(p))
                .filter(|p| p.node == idx),
            hole: theme.surface,
            label: theme.muted_foreground,
        }
    }

    /// Paints `node`'s port dots and labels, with the card's left edge at `x0`.
    fn paint(&self, p: &mut Zoomed<'_, '_>, node: &GraphNode, x0: f32) {
        let font = Font::mono(10.0);
        for dir in [PortDirection::Input, PortDirection::Output] {
            for (pi, port) in node.ports(dir).iter().enumerate() {
                let cy = HEADER_H + BODY_PAD + (idx_f32(pi) + 0.5) * ROW_H;
                let cx = match dir {
                    PortDirection::Input => x0,
                    PortDirection::Output => x0 + node.w,
                };
                if port.chain {
                    // Chain hops are always connected and never linkable.
                    p.rounded(Rect::new(cx - 3.0, cy - 3.0, 6.0, 6.0), 3.0, node.color);
                    continue;
                }
                let tx = match dir {
                    PortDirection::Input => x0 + PORT_LABEL_X,
                    PortDirection::Output => {
                        x0 + node.w - PORT_LABEL_X - p.measure(font, &port.label)
                    }
                };
                p.text(font, (tx, cy - 7.0), &port.label, self.label);
                let hot = self
                    .hovered
                    .is_some_and(|hp| hp.dir == dir && hp.port == pi);
                let linked = self.connected.contains(&(dir, pi));
                let r = if hot { PORT_R + 1.5 } else { PORT_R };
                p.rounded(Rect::new(cx - r, cy - r, 2.0 * r, 2.0 * r), r, node.color);
                if !linked && !hot {
                    let ir = r - 1.75;
                    p.rounded(
                        Rect::new(cx - ir, cy - ir, 2.0 * ir, 2.0 * ir),
                        ir,
                        self.hole,
                    );
                }
            }
        }
    }
}

fn render_node(
    state: &UiState,
    graph: &Graph,
    idx: usize,
    theme: &Theme,
    pointer: Option<(f32, f32)>,
    it: &Interaction,
    ui: &mut Ui<'_>,
) -> bool {
    let view = scope_view(state, graph.scope);
    let z = view.zoom;
    let Some(node) = graph.nodes.get(idx) else {
        return false;
    };
    let ports = PortPaint::new(graph, idx, pointer, theme);
    let picked = node.group.is_none() && state.patchbay.selection.contains(&node.id);
    let drop_target = it.armed.is_some_and(|a| {
        a.node != idx
            && pointer.is_some_and(|p| node.contains(p) || ports.hovered.is_some())
            && graph.connect_node(a, idx).is_some()
    });
    // Highlight the channel or device whose effects are open.
    let selected = state.dsp_drawer_open
        && node.chain.is_some()
        && state.fx_target().and_then(|t| t.node_id) == Some(node.id);
    let moving = it.moving.is_some_and(|(id, _, _)| id == node.id) && it.press.is_none();
    let h = node.height();
    let card = theme.surface;
    let border = if drop_target || moving || picked {
        theme.accent
    } else if selected {
        theme.accent.alpha(0.5)
    } else {
        theme.border_strong
    };
    let (fg, muted, sep) = (theme.foreground, theme.muted_foreground, theme.border);
    let members = node
        .group
        .and_then(|g| state.patchbay.groups.get(g))
        .map(|g| g.members.len());
    let description = match members {
        Some(n) => format!("Group of {n} nodes, double-click to open"),
        None => format!(
            "{}, {} in, {} out",
            node.kind_label,
            node.ins.len(),
            node.outs.len()
        ),
    };

    let mut opened = false;
    ui.row()
        .offset(view.x(node.x - OVERHANG), view.y(node.y))
        .children(|ui| {
            let resp = ui
                .canvas((node.w + 2.0 * OVERHANG) * z, h * z)
                .aria_role(Role::Group)
                .aria_label(&node.title)
                .aria_value(description)
                .paint(|p| {
                    let p = &mut Zoomed::new(p, z);
                    let x0 = OVERHANG;
                    let w = node.w;
                    p.rounded(Rect::new(x0, 0.0, w, h), 7.0, border);
                    p.rounded(Rect::new(x0 + 1.0, 1.0, w - 2.0, h - 2.0), 6.0, card);
                    // Header: colour stripe, title, kind.
                    p.rounded(
                        Rect::new(x0 + 1.0, 1.0, 3.0, HEADER_H - 2.0),
                        1.5,
                        node.color,
                    );
                    let title_font = Font::ui(12.0).weight(FontWeight::SEMIBOLD);
                    let kind_font = Font::ui(10.0);
                    let kind_w = p.measure(kind_font, node.kind_label);
                    let button = if node.has_header_button() {
                        HEADER_BUTTON - 6.0
                    } else {
                        0.0
                    };
                    let title = fit_text(&node.title, w - kind_w - button - 30.0, |t| {
                        p.measure(title_font, t)
                    });
                    p.text(title_font, (x0 + 12.0, 7.0), title, fg);
                    p.text(
                        kind_font,
                        (x0 + w - kind_w - button - 10.0, 9.0),
                        node.kind_label,
                        muted.alpha(0.8),
                    );
                    p.rect(Rect::new(x0 + 1.0, HEADER_H, w - 2.0, 1.0), sep);
                    if let Some(n) = members {
                        p.text(
                            kind_font,
                            (x0 + 12.0, HEADER_H + BODY_PAD + 4.0),
                            format!("{n} nodes · double-click to open"),
                            muted,
                        );
                    }
                    ports.paint(p, node, x0);
                });
            opened = node.group.is_some() && resp.double_clicked();
        });
    opened
}

/// The button at the right end of a node header, if it has one: open a group, or fold or
/// unfold an effect chain. Returns `true` when clicked.
fn render_header_button(node: &GraphNode, view: View, ui: &mut Ui<'_>) -> bool {
    // Zoomed far out the header is too small to hold a button.
    if !node.has_header_button() || view.zoom < 0.75 {
        return false;
    }
    let (label, icon) = if node.group.is_some() {
        (format!("Open {}", node.title), IconName::Expand)
    } else if node.fx.is_some() {
        ("Show each effect".to_owned(), IconName::ExpandAll)
    } else if node.chain.as_ref().is_some_and(|c| c.folded) {
        (
            format!("Show {} effects one by one", node.title),
            IconName::ExpandAll,
        )
    } else {
        (
            format!("Fold {} effects into one card", node.title),
            IconName::CollapseAll,
        )
    };
    let mut clicked = false;
    ui.row()
        .offset(
            view.x(node.x + node.w - HEADER_BUTTON),
            view.y(node.y) + 4.0 * view.zoom,
        )
        .children(|ui| {
            clicked = ui
                .button(&label)
                .icon(icon)
                .ghost()
                .small()
                .icon_only()
                .tooltip(&label)
                .clicked();
        });
    clicked
}

fn render_fx_node(
    state: &UiState,
    graph: &Graph,
    idx: usize,
    theme: &Theme,
    pointer: Option<(f32, f32)>,
    it: &Interaction,
    ui: &mut Ui<'_>,
) {
    let view = scope_view(state, graph.scope);
    let z = view.zoom;
    let Some(node) = graph.nodes.get(idx) else {
        return;
    };
    let Some(fx) = &node.fx else {
        return;
    };
    let ports = PortPaint::new(graph, idx, pointer, theme);
    let open = state.dsp_drawer_open
        && (fx.count > 1 || state.selected_dsp_slot == fx.slot)
        && state.fx_target().is_some_and(|t| t.id == fx.target);
    let held = it
        .fx_drag
        .as_ref()
        .is_some_and(|d| d.moved && d.owner == node.id && d.from == fx.slot);
    let hovered = pointer.is_some_and(|p| node.contains(p));
    let h = node.height();
    let border = if held || open {
        theme.accent
    } else if hovered {
        theme.border_strong.mix(theme.foreground, 0.25)
    } else {
        theme.border_strong
    };
    let card = theme.surface.mix(node.color, 0.1);
    let dot = if fx.bypassed {
        theme.border_strong
    } else {
        theme.success
    };
    let title_color = if fx.bypassed {
        theme.muted_foreground
    } else {
        theme.foreground
    };
    let (muted, sep) = (theme.muted_foreground, theme.border);

    ui.row()
        .offset(view.x(node.x - OVERHANG), view.y(node.y))
        .children(|ui| {
            let resp = ui
                .canvas((node.w + 2.0 * OVERHANG) * z, h * z)
                .aria_role(Role::Button)
                .aria_label(if fx.count > 1 {
                    format!("{} effects", fx.count)
                } else {
                    format!("{} effect", node.title)
                })
                .aria_value(if fx.bypassed { "bypassed" } else { "active" })
                .paint(|p| {
                    let p = &mut Zoomed::new(p, z);
                    let x0 = OVERHANG;
                    let w = node.w;
                    p.rounded(Rect::new(x0, 0.0, w, h), 7.0, border);
                    p.rounded(Rect::new(x0 + 1.0, 1.0, w - 2.0, h - 2.0), 6.0, card);
                    p.rounded(
                        Rect::new(x0 + 10.0, HEADER_H / 2.0 - 3.5, 7.0, 7.0),
                        3.5,
                        dot,
                    );
                    let title_font = Font::ui(11.5).weight(FontWeight::SEMIBOLD);
                    let button = if node.has_header_button() {
                        HEADER_BUTTON - 6.0
                    } else {
                        0.0
                    };
                    let title =
                        fit_text(&node.title, w - 34.0 - button, |t| p.measure(title_font, t));
                    p.text(title_font, (x0 + 24.0, 8.0), title, title_color);
                    p.rect(Rect::new(x0 + 1.0, HEADER_H, w - 2.0, 1.0), sep);
                    let detail_font = Font::ui(10.0);
                    // The detail sits centred on the first port row, so it keeps clear of the
                    // widest port label on either side (bundled labels like "2 ch" run long).
                    let label_font = Font::mono(10.0);
                    let edge = |dir: PortDirection| {
                        node.ports(dir)
                            .iter()
                            .filter(|port| !port.chain)
                            .map(|port| PORT_LABEL_X + p.measure(label_font, &port.label) + 6.0)
                            .fold(10.0, f32::max)
                    };
                    let (left, right) = (edge(PortDirection::Input), edge(PortDirection::Output));
                    let room = w - left - right;
                    if room >= 24.0 {
                        let detail = fit_text(&fx.detail, room, |t| p.measure(detail_font, t));
                        let dw = p.measure(detail_font, &detail);
                        let dy = HEADER_H + BODY_PAD + ROW_H / 2.0 - 7.0;
                        // Centred in the space the port labels leave free.
                        p.text(
                            detail_font,
                            (x0 + left + (room - dw) / 2.0, dy),
                            &detail,
                            muted,
                        );
                    }
                    ports.paint(p, node, x0);
                });
            // A folded card is too narrow for its chain, so hovering names every effect.
            if fx.count > 1 {
                ui.tooltip(&resp, &fx.detail);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idx(graph: &Graph, id: u32) -> usize {
        graph
            .nodes
            .iter()
            .position(|n| n.id == NodeId(id) && n.fx.is_none())
            .unwrap()
    }

    #[test]
    fn graph_has_port_level_wires_for_every_demo_link() {
        let state = UiState::demo_console();
        let graph = Graph::build(&state, None, Scope::Main);
        let wired: usize = graph.wires.iter().map(|w| w.links.len()).sum();
        assert_eq!(wired, state.links.len());
        // Per-channel mode: each stereo link pair is two separate wires.
        assert!(
            graph
                .wires
                .iter()
                .filter(|w| !w.chain)
                .all(|w| w.links.len() == 1)
        );
    }

    #[test]
    fn bundled_mode_collapses_parallel_channel_links() {
        let mut state = UiState::demo_console();
        state.patchbay.grouping = PortGrouping::Bundled;
        let graph = Graph::build(&state, None, Scope::Main);
        let wired: usize = graph.wires.iter().map(|w| w.links.len()).sum();
        assert_eq!(wired, state.links.len());
        assert!(graph.wires.iter().filter(|w| !w.chain).count() < state.links.len());
        assert!(
            graph
                .nodes
                .iter()
                .all(|n| n.ins.len() <= 1 && n.outs.len() <= 1)
        );
    }

    #[test]
    fn auto_layout_follows_signal_flow_and_respects_moved_nodes() {
        let mut state = UiState::demo_console();
        let graph = Graph::build(&state, None, Scope::Main);
        let x_of = |g: &Graph, id: u32| g.nodes[idx(g, id)].x;
        assert!(x_of(&graph, 10) < x_of(&graph, 101));
        assert!(x_of(&graph, 101) < x_of(&graph, 1));
        state.patchbay.positions.insert(NodeId(1), (5.0, 7.0));
        let moved = Graph::build(&state, None, Scope::Main);
        assert!((x_of(&moved, 1) - 5.0).abs() < 1e-6);
    }

    #[test]
    fn connect_requires_opposite_directions_on_different_nodes() {
        let state = UiState::demo_console();
        let graph = Graph::build(&state, None, Scope::Main);
        let chromium_out = PortRef {
            node: idx(&graph, 16),
            dir: PortDirection::Output,
            port: 0,
        };
        let music_in = PortRef {
            node: idx(&graph, 103),
            dir: PortDirection::Input,
            port: 0,
        };
        assert!(matches!(
            graph.connect(chromium_out, music_in),
            Some(UiCommand::LinkNodes { .. })
        ));
        assert!(matches!(
            graph.connect(music_in, chromium_out),
            Some(UiCommand::LinkNodes { .. })
        ));
        assert!(graph.connect(chromium_out, chromium_out).is_none());
        assert!(matches!(
            graph.connect_node(chromium_out, idx(&graph, 103)),
            Some(UiCommand::LinkNodes { .. })
        ));
    }

    #[test]
    fn wire_hit_testing_finds_wires_near_the_curve() {
        let state = UiState::demo_console();
        let graph = Graph::build(&state, None, Scope::Main);
        let wire = &graph.wires[0];
        let mid = bezier_at(graph.wire_points(wire).unwrap(), 0.5);
        assert!(graph.wire_at((mid.0, mid.1 + 2.0)).is_some());
        assert_eq!(graph.wire_at((-500.0, -500.0)), None);
    }

    #[test]
    fn effects_are_serial_nodes_on_the_insert_side_of_their_owner() {
        let state = UiState::demo_console();
        let graph = Graph::build(&state, None, Scope::Main);
        let fx_of = |id: u32| -> Vec<&GraphNode> {
            let mut fx: Vec<&GraphNode> = graph
                .nodes
                .iter()
                .filter(|n| n.id == NodeId(id) && n.fx.is_some())
                .collect();
            fx.sort_by_key(|n| n.fx.as_ref().unwrap().pos);
            fx
        };
        let total: usize = state
            .virtual_nodes
            .iter()
            .map(|v| v.dsp_chain.len())
            .sum::<usize>()
            + state.nodes.iter().map(|n| n.dsp_chain.len()).sum::<usize>();
        assert_eq!(graph.nodes.iter().filter(|n| n.fx.is_some()).count(), total);
        assert_eq!(graph.wires.iter().filter(|w| w.chain).count(), total);

        // Virtual sink: effects after it, and its outgoing links leave from the last effect.
        let desktop = &graph.nodes[idx(&graph, 101)];
        let desktop_fx = fx_of(101);
        assert!(desktop_fx.iter().all(|n| n.x > desktop.x + desktop.w));
        assert!(desktop.outs.iter().all(|p| p.chain));
        let last = desktop_fx.last().unwrap();
        assert!(last.has_real_ports(PortDirection::Output));

        // Virtual source (Mic) and output device (Headphones): effects before them.
        let mic = &graph.nodes[idx(&graph, 104)];
        assert!(fx_of(104).iter().all(|n| n.x + n.w < mic.x));
        assert_eq!(fx_of(104).len(), 4);
        let headphones = &graph.nodes[idx(&graph, 1)];
        assert!(fx_of(1).iter().all(|n| n.x + n.w < headphones.x));

        // A chain hop can't be linked, nor can an effect be linked to its own owner.
        let hop = PortRef {
            node: idx(&graph, 101),
            dir: PortDirection::Output,
            port: 0,
        };
        let music_in = PortRef {
            node: idx(&graph, 103),
            dir: PortDirection::Input,
            port: 0,
        };
        assert!(graph.connect(hop, music_in).is_none());
        assert!(
            graph
                .port_at(desktop.port_pos(PortDirection::Output, 0))
                .is_none()
        );
    }

    #[test]
    fn dragging_an_effect_previews_the_new_order_and_insert_chips_span_the_chain() {
        let state = UiState::demo_console();
        let rest = Graph::build(&state, None, Scope::Main);
        let mic = idx(&rest, 104);
        let drag = FxDrag {
            owner: NodeId(104),
            target: "mic".to_owned(),
            from: 0,
            to: 2,
            grab_offset: (0.0, 0.0),
            start: (0.0, 0.0),
            pos: (0.0, 0.0),
            moved: false,
            slot_ids: rest.chain_slot_ids(NodeId(104)),
        };
        assert_eq!(drag.slot_ids.len(), 4);
        let preview = Graph::build(&state, Some(&drag), Scope::Main);
        let first = preview
            .nodes
            .iter()
            .find_map(|n| n.fx.as_ref().filter(|f| n.id == NodeId(104) && f.slot == 0))
            .unwrap();
        assert_eq!(first.pos, 2);

        let chips = rest.insert_points(mic);
        assert_eq!(chips.len(), 5);
        // Wrapped rows advance in reading order: top row left-to-right, then bottom row.
        assert!(
            chips
                .windows(2)
                .all(|w| (w[0].1.1, w[0].1.0) < (w[1].1.1, w[1].1.0))
        );
        assert_eq!(rest.owner_of("mic"), Some(mic));
        let step = chain_row_step(rest.nodes[mic].chain.as_ref().unwrap().row_height);
        let third = chain_pos(
            rest.nodes[mic].x,
            rest.nodes[mic].y,
            NODE_W,
            step,
            ChainSide::Before,
            4,
            2,
        );
        assert_eq!(
            rest.nearest_chain_pos(NodeId(104), (third.0 + 10.0, third.1 + 5.0)),
            2
        );
    }

    #[test]
    fn long_effect_chains_wrap_vertically_without_overlapping_column_neighbors() {
        let state = UiState::demo_console();
        let graph = Graph::build(&state, None, Scope::Main);
        let mic = &graph.nodes[idx(&graph, 104)];
        let mut mic_fx: Vec<&GraphNode> = graph
            .nodes
            .iter()
            .filter(|n| n.id == NodeId(104) && n.fx.is_some())
            .collect();
        mic_fx.sort_by_key(|n| n.fx.as_ref().unwrap().pos);
        assert_eq!(mic_fx.len(), 4);

        // 4 effects wrap into 2 rows of FX_PER_ROW (2), keeping column width bounded.
        assert!((mic_fx[0].y - mic.y).abs() < 1e-3);
        assert!((mic_fx[1].y - mic.y).abs() < 1e-3);
        assert!(mic_fx[2].y > mic.y + mic.height());
        assert!((mic_fx[2].y - mic_fx[3].y).abs() < 1e-3);

        // Column gap stays bounded by FX_PER_ROW instead of growing with total chain length.
        let [x0, x1, _] = graph.col_x;
        let max_gap = idx_f32(FX_PER_ROW * 2) * FX_STEP + CHAIN_WIRE_ROOM;
        assert!(x1 - (x0 + NODE_W) <= max_gap + 1e-3);

        // No two nodes in the same column overlap vertically (including wrapped effects).
        for (i, a) in graph.nodes.iter().enumerate() {
            for b in graph.nodes.iter().skip(i + 1) {
                let overlap_x = a.x < b.x + b.w && b.x < a.x + a.w;
                let overlap_y = a.y < b.y + b.height() && b.y < a.y + a.height();
                assert!(
                    !(overlap_x && overlap_y),
                    "nodes {:?} and {:?} overlap",
                    a.title,
                    b.title
                );
            }
        }
    }

    #[test]
    fn dragged_nodes_line_up_with_neighbours_or_land_on_the_grid() {
        let state = UiState::demo_console();
        let graph = Graph::build(&state, None, Scope::Main);
        let (desktop, comms) = (idx(&graph, 101), idx(&graph, 102));
        let other = &graph.nodes[comms];

        // A few pixels off another node's left edge lines up with it, with a guide.
        let near = (other.x + 5.0, other.y + 300.0 + 7.0);
        let ((x, y), guides) = snap_node(&graph, desktop, near, 1.0);
        assert!((x - other.x).abs() < 1e-3);
        assert!(guides.contains(&Guide::Vertical(other.x)));
        assert!(
            guides.iter().all(|g| matches!(g, Guide::Vertical(_))) || (y % GRID_STEP).abs() < 1e-3
        );

        // Nowhere near anything, it lands on the dot grid.
        let ((gx, gy), free) = snap_node(&graph, desktop, (5_013.0, 4_990.0), 1.0);
        assert_eq!(free, []);
        assert!((gx % GRID_STEP).abs() < 1e-3 && (gy % GRID_STEP).abs() < 1e-3);

        // Zoomed out, the same screen distance reaches further in graph units.
        let off = (other.x + 14.0, 9_000.0);
        assert!((snap_node(&graph, desktop, off, 1.0).0.0 - other.x).abs() > 1.0);
        assert!((snap_node(&graph, desktop, off, 0.5).0.0 - other.x).abs() < 1e-3);
    }

    #[test]
    fn view_maps_graph_points_to_canvas_and_back() {
        let view = View {
            pan: (40.0, -12.0),
            zoom: 0.5,
        };
        assert_eq!(view.point((100.0, 60.0)), (90.0, 18.0));
        assert_eq!(view.to_graph((90.0, 18.0)), (100.0, 60.0));
    }

    #[test]
    fn clamp_pan_keeps_graph_reachable_in_narrow_viewport() {
        let state = UiState::demo_console();
        let graph = Graph::build(&state, None, Scope::Main);
        let bounds = graph.bounds.unwrap();
        let narrow = Rect::new(48.0, 80.0, 480.0, 320.0);

        // Panning left enough to bring the rightmost node into view is allowed.
        let reveal_right = narrow.w - PAD - (bounds.x + bounds.w);
        assert!(reveal_right < 0.0, "demo graph should exceed narrow width");
        let clamped_right = clamp_pan((reveal_right, 0.0), graph.bounds, narrow);
        assert!((clamped_right.0 - reveal_right).abs() < 1e-3);

        // Extreme pan values clamp so the graph never vanishes off-screen.
        let far_left = clamp_pan((-100_000.0, -100_000.0), graph.bounds, narrow);
        assert!(bounds.x + bounds.w + far_left.0 >= KEEP_VISIBLE - 1e-3);
        assert!(bounds.y + bounds.h + far_left.1 >= KEEP_VISIBLE - 1e-3);

        let far_right = clamp_pan((100_000.0, 100_000.0), graph.bounds, narrow);
        assert!(bounds.x + far_right.0 <= narrow.w - KEEP_VISIBLE + 1e-3);
        assert!(bounds.y + far_right.1 <= narrow.h - KEEP_VISIBLE + 1e-3);

        // Empty graph and tiny viewports never invert bounds or panic.
        assert_eq!(clamp_pan((40.0, -20.0), None, narrow), (0.0, 0.0));
        let tiny = Rect::new(0.0, 0.0, 40.0, 40.0);
        let tiny_pan = clamp_pan((-500.0, 500.0), graph.bounds, tiny);
        assert!(tiny_pan.0.is_finite() && tiny_pan.1.is_finite());
    }

    #[test]
    fn pan_to_reveal_brings_offscreen_chain_into_narrow_viewport() {
        let state = UiState::demo_console();
        let graph = Graph::build(&state, None, Scope::Main);
        let narrow = Rect::new(0.0, 0.0, 500.0, 400.0);
        // Right-column output device with effects before it sits past x = 500.
        let headphones = &graph.nodes[idx(&graph, 1)];
        let target_id = headphones.chain.as_ref().unwrap().target.as_str();
        let target = graph.reveal_bounds(target_id).unwrap();
        assert!(target.x + target.w > narrow.w);

        let panned = pan_to_reveal((0.0, 0.0), target, narrow);
        assert!(panned.0 < 0.0);
        assert!(target.x + panned.0 >= PAD - 1e-3 || target.w + 2.0 * PAD > narrow.w);
    }

    #[test]
    fn wrapped_device_chains_respect_outer_effect_port_height() {
        let mut state = UiState::demo_console();
        // Give the stereo Output device (NodeId 1, 2 input ports, 0 outputs) 4 effects so its
        // owner shrinks to 1-port hop while fx[0] carries the 2 stereo ports.
        let make_slot = |id: &str| DspSlot {
            slot_id: id.to_owned(),
            bypassed: false,
            effect: DspEffectParams::Limiter {
                ceiling_db: klang_protocol::Decibels::new(-1.0).unwrap(),
                release_ms: 50.0,
            },
        };
        let sink = state
            .nodes
            .iter_mut()
            .find(|n| n.id == NodeId(1))
            .expect("demo output device");
        sink.dsp_chain = vec![
            make_slot("s1"),
            make_slot("s2"),
            make_slot("s3"),
            make_slot("s4"),
        ];

        let graph = Graph::build(&state, None, Scope::Main);
        for (i, a) in graph.nodes.iter().enumerate() {
            for b in graph.nodes.iter().skip(i + 1) {
                let overlap_x = a.x < b.x + b.w && b.x < a.x + a.w;
                let overlap_y = a.y < b.y + b.height() && b.y < a.y + a.height();
                assert!(
                    !(overlap_x && overlap_y),
                    "nodes {:?} (y={}, h={}) and {:?} (y={}, h={}) overlap",
                    a.title,
                    a.y,
                    a.height(),
                    b.title,
                    b.y,
                    b.height()
                );
            }
        }
    }
}
