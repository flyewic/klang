//! PipeWire Patchbay view displaying live nodes, virtual buses, and active audio links.

use std::collections::{BTreeMap, HashMap};

use cpui::{Theme, Ui};
use klang_protocol::{LinkInfo, NodeId, NodeInfo, NodeKind, VirtualNodeInfo, VirtualNodeKind};

use crate::state::{UiCommand, UiState};
use crate::widgets::{PillTone, pill};

/// Renders the PipeWire Patchbay view.
pub(crate) fn view_patchbay(state: &mut UiState, ui: &mut Ui<'_>) {
    let theme = ui.theme();
    let mut commands = Vec::new();
    let total_nodes = state.nodes.len() + state.virtual_nodes.len();

    ui.column()
        .fill()
        .p(16)
        .gap(12)
        .bg(theme.background)
        .children(|ui| {
            ui.row().w_fill().gap(8).children(|ui| {
                ui.text("PipeWire Patchbay")
                    .text_size(14)
                    .text_color(theme.foreground);
                ui.spacer();
                ui.text(format!("{total_nodes} nodes · {} links", state.links.len()))
                    .text_size(11)
                    .text_color(theme.muted_foreground);
                if pill(
                    ui,
                    "Refresh",
                    "Refresh PipeWire graph",
                    PillTone::Neutral,
                    68,
                ) {
                    commands.push(UiCommand::Refresh);
                }
            });

            ui.scroll().w_fill().h_fill().gap(8).children(|ui| {
                render_links_section(
                    &state.nodes,
                    &state.virtual_nodes,
                    &state.links,
                    &theme,
                    &mut commands,
                    ui,
                );
                render_nodes_section(&state.nodes, &state.virtual_nodes, &theme, ui);
            });
        });

    for cmd in commands {
        state.push_command(cmd);
    }
}

fn render_links_section(
    nodes: &[NodeInfo],
    virtual_nodes: &[VirtualNodeInfo],
    links: &[LinkInfo],
    theme: &Theme,
    commands: &mut Vec<UiCommand>,
    ui: &mut Ui<'_>,
) {
    ui.text("ACTIVE LINKS")
        .text_size(10)
        .text_color(theme.muted_foreground);

    let mut names: HashMap<NodeId, &str> =
        HashMap::with_capacity(nodes.len() + virtual_nodes.len());
    for n in nodes {
        names.insert(n.id, n.label.as_str());
    }
    for v in virtual_nodes {
        if let Some(id) = v.node_id {
            names.entry(id).or_insert(v.label.as_str());
        }
    }

    let mut grouped: BTreeMap<(u32, u32), usize> = BTreeMap::new();
    for link in links {
        *grouped
            .entry((link.output_node.0, link.input_node.0))
            .or_insert(0) += 1;
    }

    if grouped.is_empty() {
        ui.text("No active links in graph.")
            .text_size(11)
            .text_color(theme.muted_foreground);
    }
    for ((out_raw, in_raw), channels) in grouped {
        let output_node = NodeId(out_raw);
        let input_node = NodeId(in_raw);
        let out_name = names
            .get(&output_node)
            .copied()
            .map_or_else(|| format!("Node #{out_raw}"), str::to_owned);
        let in_name = names
            .get(&input_node)
            .copied()
            .map_or_else(|| format!("Node #{in_raw}"), str::to_owned);
        let label = if channels > 1 {
            format!("{out_name}  →  {in_name} ({channels} ch)")
        } else {
            format!("{out_name}  →  {in_name}")
        };

        ui.row()
            .w_fill()
            .p(8)
            .gap(8)
            .bg(theme.surface)
            .rounded(5)
            .border(1, theme.border)
            .children(|ui| {
                ui.text(label).text_size(12).text_color(theme.foreground);
                ui.spacer();
                if pill(
                    ui,
                    "Unlink",
                    &format!("Unlink {out_name} from {in_name}"),
                    PillTone::Danger,
                    56,
                ) {
                    commands.push(UiCommand::UnlinkNodes {
                        output_node,
                        input_node,
                    });
                }
            });
    }
}

fn render_nodes_section(
    nodes: &[NodeInfo],
    virtual_nodes: &[VirtualNodeInfo],
    theme: &Theme,
    ui: &mut Ui<'_>,
) {
    ui.text("NODES")
        .text_size(10)
        .text_color(theme.muted_foreground);

    for v in virtual_nodes {
        let badge = match v.kind {
            VirtualNodeKind::Sink => "Virtual Sink",
            VirtualNodeKind::Source => "Virtual Source",
        };
        let id_text = v
            .node_id
            .map_or_else(|| v.id.clone(), |id| format!("#{}", id.0));
        render_node_row(&v.label, &id_text, badge, theme, ui);
    }

    for node in nodes {
        let badge = match node.kind {
            NodeKind::Sink => "HW Sink",
            NodeKind::Source => "HW Source",
            NodeKind::VirtualSink => "Virtual Sink",
            NodeKind::VirtualSource => "Virtual Source",
            NodeKind::StreamOut => "App Output",
            NodeKind::StreamIn => "App Input",
        };
        render_node_row(&node.label, &format!("#{}", node.id.0), badge, theme, ui);
    }
}

fn render_node_row(label: &str, id_text: &str, badge: &str, theme: &Theme, ui: &mut Ui<'_>) {
    ui.row()
        .w_fill()
        .p(8)
        .gap(8)
        .bg(theme.surface)
        .rounded(5)
        .border(1, theme.border)
        .children(|ui| {
            ui.text(label).text_size(12).text_color(theme.foreground);
            ui.text(id_text)
                .text_size(11)
                .text_color(theme.muted_foreground);
            ui.spacer();
            ui.text(badge)
                .text_size(11)
                .text_color(theme.secondary_foreground);
        });
}
