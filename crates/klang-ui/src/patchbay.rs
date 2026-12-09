//! Patchbay view: a free-form PipeWire node graph in the style of Helvum and qpwgraph.
//!
//! Every node is a card with its input ports down the left edge and output ports down the right
//! edge (one per channel, or one per direction when ports are bundled). Wires are bezier curves
//! from output to input port, coloured by the source node.
//!
//! - Drag a node's header to move it (positions are remembered; "Arrange" resets them).
//! - Drag from a port onto a port or body of a node of the opposite direction to link the two
//!   nodes, channels matched automatically (klangd does not link individual port pairs yet).
//! - Click a wire to select it, then press Delete (or its Unlink button) to disconnect.

use std::collections::{HashMap, HashSet};

use cpui::accesskit::Role;
use cpui::{Color, Font, FontWeight, Key, Painter, Path, Rect, Sizing, StrokeStyle, Theme, Ui};
use klang_protocol::{LinkId, NodeId, NodeKind, PortDirection, PortId, VirtualNodeKind};

use crate::state::{PortGrouping, UiCommand, UiState};
use crate::theme::strip_accent;
use crate::widgets::{PillTone, fit_text, hline, idx_f32, pill};

const NODE_W: f32 = 196.0;
const HEADER_H: f32 = 30.0;
const ROW_H: f32 = 20.0;
const BODY_PAD: f32 = 6.0;
/// How far port dots overhang the card edge.
const OVERHANG: f32 = 6.0;
const PORT_R: f32 = 4.5;
const PORT_HIT: f32 = 9.0;
const COL_GAP: f32 = 150.0;
const ROW_GAP: f32 = 18.0;
const PAD: f32 = 36.0;

/// Column a node is auto-placed in, following signal flow left to right.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Column {
    Sources,
    Klang,
    Sinks,
}

#[derive(Debug, Clone)]
struct GraphPort {
    /// PipeWire ports behind this dot (several when bundled; empty when synthesized).
    ids: Vec<PortId>,
    label: String,
}

#[derive(Debug, Clone)]
struct GraphNode {
    id: NodeId,
    title: String,
    kind_label: &'static str,
    /// Number of effects on the node's chain (channel or device FX).
    fx: usize,
    color: Color,
    column: Column,
    order: u8,
    ins: Vec<GraphPort>,
    outs: Vec<GraphPort>,
    x: f32,
    y: f32,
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
            PortDirection::Output => (self.x + NODE_W, y),
        }
    }

    fn ports(&self, dir: PortDirection) -> &[GraphPort] {
        match dir {
            PortDirection::Input => &self.ins,
            PortDirection::Output => &self.outs,
        }
    }

    fn contains(&self, (x, y): (f32, f32)) -> bool {
        x >= self.x && x <= self.x + NODE_W && y >= self.y && y <= self.y + self.height()
    }

    fn in_header(&self, (x, y): (f32, f32)) -> bool {
        x >= self.x && x <= self.x + NODE_W && y >= self.y && y <= self.y + HEADER_H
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
}

#[derive(Debug, Clone)]
struct Graph {
    nodes: Vec<GraphNode>,
    wires: Vec<Wire>,
    width: f32,
    height: f32,
}

fn kind_color(kind: NodeKind) -> Color {
    match kind {
        NodeKind::Sink | NodeKind::VirtualSink => Color::hex(0x5e_aa_b5),
        NodeKind::Source | NodeKind::VirtualSource => Color::hex(0xe6_cc_77),
        NodeKind::StreamOut => Color::hex(0x8a_8f_98),
        NodeKind::StreamIn => Color::hex(0xb0_8e_d8),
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
    }]
}

impl Graph {
    fn build(state: &UiState) -> Self {
        let grouping = state.patchbay.grouping;
        let mut nodes: Vec<GraphNode> = Vec::new();

        // Klang virtual nodes carry the strip colour and label even when also in `nodes`.
        let virtual_by_node: HashMap<NodeId, &klang_protocol::VirtualNodeInfo> = state
            .virtual_nodes
            .iter()
            .filter_map(|v| v.node_id.map(|id| (id, v)))
            .collect();
        let mut seen: HashSet<NodeId> = HashSet::new();
        let mut push = |id: NodeId, title: &str, kind: NodeKind, color: Color, channels: u16| {
            if !seen.insert(id) {
                return;
            }
            let (kind_label, column, order) = kind_meta(kind);
            let mut ins = Vec::new();
            let mut outs = Vec::new();
            for p in state.ports.iter().filter(|p| p.node_id == id) {
                let gp = GraphPort {
                    ids: vec![p.id],
                    label: channel_label(p.channel.as_deref(), &p.name),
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
            let fx = virtual_by_node.get(&id).map_or_else(
                || {
                    state
                        .nodes
                        .iter()
                        .find(|n| n.id == id)
                        .map_or(0, |n| n.dsp_chain.len())
                },
                |v| v.dsp_chain.len(),
            );
            nodes.push(GraphNode {
                id,
                title: title.to_owned(),
                kind_label,
                fx,
                color,
                column,
                order,
                ins,
                outs,
                x: 0.0,
                y: 0.0,
            });
        };

        for v in &state.virtual_nodes {
            if let Some(id) = v.node_id {
                let kind = match v.kind {
                    VirtualNodeKind::Sink => NodeKind::VirtualSink,
                    VirtualNodeKind::Source => NodeKind::VirtualSource,
                };
                push(
                    id,
                    &v.label,
                    kind,
                    strip_accent(v.color.as_deref()),
                    v.channels,
                );
            }
        }
        for n in &state.nodes {
            if virtual_by_node.contains_key(&n.id) {
                continue;
            }
            push(n.id, &n.label, n.kind, kind_color(n.kind), n.channels);
        }

        let (width, height) = layout(&mut nodes, state);
        let wires = build_wires(state, &nodes);
        Self {
            nodes,
            wires,
            width,
            height,
        }
    }

    fn port_at(&self, p: (f32, f32)) -> Option<PortRef> {
        for (ni, node) in self.nodes.iter().enumerate().rev() {
            for dir in [PortDirection::Input, PortDirection::Output] {
                for pi in 0..node.ports(dir).len() {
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
        Some(bezier(a, b))
    }

    fn wire_at(&self, p: (f32, f32)) -> Option<usize> {
        self.wires
            .iter()
            .enumerate()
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
        out_node.outs.get(out.port)?;
        in_node.ins.get(inp.port)?;
        Some(UiCommand::LinkNodes {
            output_node: out_node.id,
            input_node: in_node.id,
        })
    }

    /// Links an armed port to a whole node (drop on the card body), channels matched by `klangd`.
    fn connect_node(&self, a: PortRef, node: usize) -> Option<UiCommand> {
        let src = self.nodes.get(a.node)?;
        let dst = self.nodes.get(node)?;
        if a.node == node {
            return None;
        }
        match a.dir {
            PortDirection::Output if !dst.ins.is_empty() => Some(UiCommand::LinkNodes {
                output_node: src.id,
                input_node: dst.id,
            }),
            PortDirection::Input if !dst.outs.is_empty() => Some(UiCommand::LinkNodes {
                output_node: dst.id,
                input_node: src.id,
            }),
            PortDirection::Output | PortDirection::Input => None,
        }
    }
}

/// Assigns positions: remembered ones first, auto-layout columns for the rest.
fn layout(nodes: &mut [GraphNode], state: &UiState) -> (f32, f32) {
    let mut order: Vec<usize> = (0..nodes.len()).collect();
    order.sort_by_key(|&i| nodes.get(i).map(|n| (n.column, n.order)));
    let mut col_y = [PAD + 8.0; 3];
    for i in order {
        let Some(n) = nodes.get_mut(i) else { continue };
        let col = match n.column {
            Column::Sources => 0,
            Column::Klang => 1,
            Column::Sinks => 2,
        };
        let auto_x = PAD + idx_f32(col) * (NODE_W + COL_GAP);
        let slot = col_y.get_mut(col);
        let auto_y = slot.as_deref().copied().unwrap_or(PAD);
        if let Some(y) = slot {
            *y += n.height() + ROW_GAP;
        }
        let (x, y) = state
            .patchbay
            .positions
            .get(&n.id)
            .copied()
            .unwrap_or((auto_x, auto_y));
        n.x = x;
        n.y = y;
    }
    let width = nodes
        .iter()
        .map(|n| n.x + NODE_W + OVERHANG)
        .fold(0.0, f32::max)
        + PAD;
    let height = nodes.iter().map(|n| n.y + n.height()).fold(0.0, f32::max) + PAD;
    (width, height)
}

fn build_wires(state: &UiState, nodes: &[GraphNode]) -> Vec<Wire> {
    let node_idx: HashMap<NodeId, usize> =
        nodes.iter().enumerate().map(|(i, n)| (n.id, i)).collect();
    let mut port_idx: HashMap<PortId, (usize, PortDirection, usize)> = HashMap::new();
    for (ni, n) in nodes.iter().enumerate() {
        for dir in [PortDirection::Input, PortDirection::Output] {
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
        let ni = *node_idx.get(&node)?;
        (!nodes.get(ni)?.ports(dir).is_empty()).then_some(PortRef {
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
        if let Some(existing) = wires.iter_mut().find(|w| w.from == from && w.to == to) {
            existing.links.push(link.id);
            continue;
        }
        let color = nodes
            .get(from.node)
            .map_or(Color::hex(0x8a_8f_98), |n| n.color);
        wires.push(Wire {
            from,
            to,
            links: vec![link.id],
            color,
        });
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

/// Per-view pointer interaction kept across frames.
#[derive(Debug, Clone, Default)]
struct Interaction {
    /// Port a connection drag started from.
    armed: Option<PortRef>,
    /// Node being moved and the grab offset inside it.
    moving: Option<(NodeId, f32, f32)>,
    /// Links behind the selected wire.
    selected: Vec<LinkId>,
    /// Window-space origin of the canvas from the previous frame.
    origin: (f32, f32),
}

/// Renders the Patchbay node graph.
pub(crate) fn view_patchbay(state: &mut UiState, ui: &mut Ui<'_>) {
    let theme = ui.theme();
    let mut it = ui.local_mut("patchbay", Interaction::default, |i| i.clone());
    let before = Graph::build(state);
    if it.armed.is_some_and(|a| a.node >= before.nodes.len()) {
        it.armed = None;
    }
    let pointer = ui
        .input()
        .pointer
        .map(|(x, y)| (x - it.origin.0, y - it.origin.1));
    let mut commands = Vec::new();

    handle_pointer(state, &before, pointer, &mut it, &mut commands, ui);
    // Rebuild so a node moved this frame is drawn at its new position.
    let graph = Graph::build(state);
    let hovered_wire = pointer.and_then(|p| graph.wire_at(p));

    ui.column().fill().bg(theme.background).children(|ui| {
        render_toolbar(state, &graph, &theme, &it, &mut commands, ui);
        hline(&theme, ui);
        ui.scroll().both_axes().w_fill().h_fill().children(|ui| {
            let ((), resp) = ui
                .stack()
                .w(graph.width.max(400.0))
                .h(graph.height.max(300.0))
                .children_with_response(|ui| {
                    render_wires(&graph, &theme, pointer, hovered_wire, &it, ui);
                    render_column_labels(&graph, &theme, ui);
                    for idx in 0..graph.nodes.len() {
                        ui.key(("pb-node", idx), |ui| {
                            render_node(state, &graph, idx, &theme, pointer, &it, ui);
                        });
                    }
                    if render_unlink_button(&graph, &it, ui) {
                        commands.extend(it.selected.drain(..).map(UiCommand::UnlinkLink));
                    }
                });
            let rect = resp.rect();
            it.origin = (rect.x, rect.y);
        });
    });

    if (ui.key_pressed(Key::Delete) || ui.key_pressed(Key::Backspace)) && !it.selected.is_empty() {
        commands.extend(it.selected.drain(..).map(UiCommand::UnlinkLink));
    }
    if ui.key_pressed(Key::Escape) {
        it.armed = None;
        it.selected.clear();
    }
    ui.local_mut("patchbay", Interaction::default, |i| *i = it);
    for cmd in commands {
        state.push_command(cmd);
    }
}

fn handle_pointer(
    state: &mut UiState,
    graph: &Graph,
    pointer: Option<(f32, f32)>,
    it: &mut Interaction,
    commands: &mut Vec<UiCommand>,
    ui: &mut Ui<'_>,
) {
    let input = ui.input();
    let (pressed, released, down) = (input.pressed, input.released, input.down);
    let Some(p) = pointer else {
        if released {
            it.armed = None;
            it.moving = None;
        }
        return;
    };
    // Ignore presses outside the canvas area (toolbar sits above it).
    let in_canvas = p.0 >= 0.0 && p.1 >= 0.0;

    if pressed && in_canvas {
        if let Some(port) = graph.port_at(p) {
            it.armed = Some(port);
        } else if let Some(ni) = graph.node_at(p) {
            if let Some(n) = graph.nodes.get(ni)
                && n.in_header(p)
            {
                it.moving = Some((n.id, p.0 - n.x, p.1 - n.y));
            }
        } else if let Some(wi) = graph.wire_at(p) {
            it.selected = graph
                .wires
                .get(wi)
                .map_or_else(Vec::new, |w| w.links.clone());
        } else {
            it.selected.clear();
        }
    }

    if let Some((id, gx, gy)) = it.moving {
        if down {
            state
                .patchbay
                .positions
                .insert(id, ((p.0 - gx).max(0.0), (p.1 - gy).max(0.0)));
            ui.set_cursor(cpui::CursorIcon::Grabbing);
        }
        if released || !down {
            it.moving = None;
        }
    }

    if let Some(from) = it.armed {
        ui.set_cursor(cpui::CursorIcon::Crosshair);
        if released {
            let cmd = graph
                .port_at(p)
                .and_then(|to| graph.connect(from, to))
                .or_else(|| graph.node_at(p).and_then(|n| graph.connect_node(from, n)));
            commands.extend(cmd);
            it.armed = None;
        }
        ui.request_repaint();
    }
}

fn render_toolbar(
    state: &mut UiState,
    graph: &Graph,
    theme: &Theme,
    it: &Interaction,
    commands: &mut Vec<UiCommand>,
    ui: &mut Ui<'_>,
) {
    ui.row()
        .w_fill()
        .h(40)
        .px(16)
        .items_center()
        .gap(10)
        .bg(theme.surface)
        .children(|ui| {
            ui.text("Patchbay").font_semibold();
            let links: usize = graph.wires.iter().map(|w| w.links.len()).sum();
            ui.text(format!("{} nodes · {links} links", graph.nodes.len()))
                .text_size(11)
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
                .button("Arrange")
                .icon(cpui::IconName::Layers)
                .ghost()
                .small()
                .tooltip("Reset node positions to the automatic layout")
                .clicked()
            {
                state.patchbay.positions.clear();
            }
            if ui
                .button("Refresh")
                .icon(cpui::IconName::Refresh)
                .ghost()
                .small()
                .icon_only()
                .tooltip("Refresh graph from klangd")
                .clicked()
            {
                commands.push(UiCommand::Refresh);
            }
            ui.spacer();
            let (hint, color) = if let Some(a) = it.armed {
                let name = graph.nodes.get(a.node).map_or("", |n| n.title.as_str());
                (
                    format!("Linking from {name}: release on a port or node · Esc cancels"),
                    theme.accent,
                )
            } else if !it.selected.is_empty() {
                (
                    "Press Delete or click Unlink to disconnect · Esc deselects".to_owned(),
                    theme.accent,
                )
            } else {
                (
                    "Drag headers to move · drag port to port to link · click a wire to select"
                        .to_owned(),
                    theme.muted_foreground,
                )
            };
            ui.text(hint).text_size(11).text_color(color);
        });
}

/// A small "Unlink" pill at the midpoint of the selected wire; returns `true` when clicked.
fn render_unlink_button(graph: &Graph, it: &Interaction, ui: &mut Ui<'_>) -> bool {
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
    ui.row().offset(mid.0 - 32.0, mid.1 - 11.0).children(|ui| {
        clicked = pill(
            ui,
            "Unlink",
            "Disconnect selected link",
            PillTone::Danger,
            64,
        );
    });
    clicked
}

fn render_column_labels(graph: &Graph, theme: &Theme, ui: &mut Ui<'_>) {
    for (col, label) in [
        (Column::Sources, "SOURCES"),
        (Column::Klang, "KLANG"),
        (Column::Sinks, "DESTINATIONS"),
    ] {
        // Label each column at the left edge of its auto-layout slot.
        let x = PAD
            + match col {
                Column::Sources => 0.0,
                Column::Klang => NODE_W + COL_GAP,
                Column::Sinks => 2.0 * (NODE_W + COL_GAP),
            };
        if graph.nodes.iter().any(|n| n.column == col) {
            ui.row().offset(x, 14.0).children(|ui| {
                ui.text(label)
                    .text_size(10)
                    .font_semibold()
                    .text_color(theme.muted_foreground.alpha(0.6));
            });
        }
    }
}

fn render_wires(
    graph: &Graph,
    theme: &Theme,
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
        Some((pts, node.color))
    });
    let grid = theme.border.alpha(0.45);
    let total: usize = graph.wires.iter().map(|w| w.links.len()).sum();
    ui.canvas(Sizing::FILL, Sizing::FILL)
        .aria_role(Role::Group)
        .aria_label("Patchbay graph")
        .aria_value(format!("{} nodes, {total} links", graph.nodes.len()))
        .paint(|p| {
            let (w, h) = p.size();
            // Dot grid backdrop.
            let mut y = 24.0;
            while y < h {
                let mut x = 24.0;
                while x < w {
                    p.rect(Rect::new(x, y, 1.5, 1.5), grid);
                    x += 24.0;
                }
                y += 24.0;
            }
            for (i, wire) in graph.wires.iter().enumerate() {
                let Some(pts) = graph.wire_points(wire) else {
                    continue;
                };
                let selected = !it.selected.is_empty() && it.selected == wire.links;
                let (width, color) = if selected {
                    (3.0, theme.foreground)
                } else if hovered == Some(i) {
                    (3.0, wire.color.mix(theme.foreground, 0.3))
                } else {
                    (2.0, wire.color.alpha(0.8))
                };
                p.stroke_path(&wire_path(pts), StrokeStyle::new(width), color);
            }
            if let Some((pts, color)) = preview {
                p.stroke_path(&wire_path(pts), StrokeStyle::new(2.0), color.alpha(0.7));
            }
        });
}

/// Paints the `FX n` badge (effects run on this node; edited in the mixer's effects drawer)
/// ending at `right`, returning the width it takes including its gap (0 without effects).
fn paint_fx_badge(p: &mut Painter<'_>, fx: usize, right: f32, accent: Color) -> f32 {
    if fx == 0 {
        return 0.0;
    }
    let font = Font::ui(9.5).weight(FontWeight::SEMIBOLD);
    let label = format!("FX {fx}");
    let w = p.measure(font, &label) + 10.0;
    let x = right - w;
    p.rounded(Rect::new(x, 6.0, w, 15.0), 4.0, accent.alpha(0.18));
    p.text(font, (x + 5.0, 7.5), &label, accent);
    w + 6.0
}

fn render_node(
    state: &UiState,
    graph: &Graph,
    idx: usize,
    theme: &Theme,
    pointer: Option<(f32, f32)>,
    it: &Interaction,
    ui: &mut Ui<'_>,
) {
    let Some(node) = graph.nodes.get(idx) else {
        return;
    };
    let connected: HashSet<(usize, PortDirection, usize)> = graph
        .wires
        .iter()
        .flat_map(|w| {
            [
                (w.from.node, w.from.dir, w.from.port),
                (w.to.node, w.to.dir, w.to.port),
            ]
        })
        .filter(|(n, _, _)| *n == idx)
        .collect();
    let hovered_port = pointer
        .and_then(|p| graph.port_at(p))
        .filter(|p| p.node == idx);
    let drop_target = it.armed.is_some_and(|a| {
        a.node != idx
            && pointer.is_some_and(|p| node.contains(p) || hovered_port.is_some())
            && graph.connect_node(a, idx).is_some()
    });
    // Highlight the channel, or the device with FX open, that the effects drawer edits.
    let selected = state.fx_target().and_then(|t| t.node_id) == Some(node.id);
    let moving = it.moving.is_some_and(|(id, _, _)| id == node.id);
    let h = node.height();
    let card = theme.surface;
    let border = if drop_target || moving {
        theme.accent
    } else if selected {
        theme.accent.alpha(0.5)
    } else {
        theme.border_strong
    };
    let armed_dir = it.armed.map(|a| a.dir);
    let hole = theme.surface;
    let fg = theme.foreground;
    let muted = theme.muted_foreground;
    let sep = theme.border;
    let accent = theme.accent;

    ui.row().offset(node.x - OVERHANG, node.y).children(|ui| {
        ui.canvas(NODE_W + 2.0 * OVERHANG, h)
            .aria_role(Role::Group)
            .aria_label(&node.title)
            .aria_value(format!(
                "{}, {} in, {} out",
                node.kind_label,
                node.ins.len(),
                node.outs.len()
            ))
            .paint(|p| {
                let x0 = OVERHANG;
                p.rounded(Rect::new(x0, 0.0, NODE_W, h), 7.0, border);
                p.rounded(Rect::new(x0 + 1.0, 1.0, NODE_W - 2.0, h - 2.0), 6.0, card);
                // Header: colour stripe, title, kind.
                p.rounded(
                    Rect::new(x0 + 1.0, 1.0, 3.0, HEADER_H - 2.0),
                    1.5,
                    node.color,
                );
                let title_font = Font::ui(12.0).weight(FontWeight::SEMIBOLD);
                let kind_font = Font::ui(10.0);
                let kind_w = p.measure(kind_font, node.kind_label);
                let badge_w = paint_fx_badge(p, node.fx, x0 + NODE_W - kind_w - 16.0, accent);
                let title_room = NODE_W - kind_w - 30.0 - badge_w;
                let title = fit_text(&node.title, title_room, |t| p.measure(title_font, t));
                p.text(title_font, (x0 + 12.0, 7.0), title, fg);
                p.text(
                    kind_font,
                    (x0 + NODE_W - kind_w - 10.0, 9.0),
                    node.kind_label,
                    muted.alpha(0.8),
                );
                p.rect(Rect::new(x0 + 1.0, HEADER_H, NODE_W - 2.0, 1.0), sep);

                let port_font = Font::mono(10.0);
                for dir in [PortDirection::Input, PortDirection::Output] {
                    for (pi, port) in node.ports(dir).iter().enumerate() {
                        let cy = HEADER_H + BODY_PAD + (idx_f32(pi) + 0.5) * ROW_H;
                        let (cx, tx) = match dir {
                            PortDirection::Input => (x0, x0 + 10.0),
                            PortDirection::Output => {
                                let tw = p.measure(port_font, &port.label);
                                (x0 + NODE_W, x0 + NODE_W - 10.0 - tw)
                            }
                        };
                        p.text(port_font, (tx, cy - 7.0), &port.label, muted);
                        let hot = hovered_port.is_some_and(|hp| hp.dir == dir && hp.port == pi)
                            || (armed_dir.is_some_and(|d| d != dir)
                                && hovered_port.is_some_and(|hp| hp.port == pi && hp.dir == dir));
                        let linked = connected.contains(&(idx, dir, pi));
                        let r = if hot { PORT_R + 1.5 } else { PORT_R };
                        p.rounded(Rect::new(cx - r, cy - r, 2.0 * r, 2.0 * r), r, node.color);
                        if !linked && !hot {
                            let ir = r - 1.75;
                            p.rounded(Rect::new(cx - ir, cy - ir, 2.0 * ir, 2.0 * ir), ir, hole);
                        }
                    }
                }
            });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graph_has_port_level_wires_for_every_demo_link() {
        let state = UiState::demo_console();
        let graph = Graph::build(&state);
        let wired: usize = graph.wires.iter().map(|w| w.links.len()).sum();
        assert_eq!(wired, state.links.len());
        // Per-channel mode: each stereo link pair is two separate wires.
        assert!(graph.wires.iter().all(|w| w.links.len() == 1));
    }

    #[test]
    fn bundled_mode_collapses_parallel_channel_links() {
        let mut state = UiState::demo_console();
        state.patchbay.grouping = PortGrouping::Bundled;
        let graph = Graph::build(&state);
        let wired: usize = graph.wires.iter().map(|w| w.links.len()).sum();
        assert_eq!(wired, state.links.len());
        assert!(graph.wires.len() < state.links.len());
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
        let graph = Graph::build(&state);
        let x_of = |g: &Graph, id: u32| g.nodes.iter().find(|n| n.id == NodeId(id)).unwrap().x;
        assert!(x_of(&graph, 10) < x_of(&graph, 101));
        assert!(x_of(&graph, 101) < x_of(&graph, 1));
        state.patchbay.positions.insert(NodeId(1), (5.0, 7.0));
        let moved = Graph::build(&state);
        assert!((x_of(&moved, 1) - 5.0).abs() < 1e-6);
    }

    #[test]
    fn connect_requires_opposite_directions_on_different_nodes() {
        let state = UiState::demo_console();
        let graph = Graph::build(&state);
        let idx = |id: u32| graph.nodes.iter().position(|n| n.id == NodeId(id)).unwrap();
        let chromium_out = PortRef {
            node: idx(16),
            dir: PortDirection::Output,
            port: 0,
        };
        let music_in = PortRef {
            node: idx(103),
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
            graph.connect_node(chromium_out, idx(103)),
            Some(UiCommand::LinkNodes { .. })
        ));
    }

    #[test]
    fn wire_hit_testing_finds_wires_near_the_curve() {
        let state = UiState::demo_console();
        let graph = Graph::build(&state);
        let wire = &graph.wires[0];
        let mid = bezier_at(graph.wire_points(wire).unwrap(), 0.5);
        assert!(graph.wire_at((mid.0, mid.1 + 2.0)).is_some());
        assert_eq!(graph.wire_at((-500.0, -500.0)), None);
    }
}
