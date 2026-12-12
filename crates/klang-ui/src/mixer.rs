//! Mixer view: virtual channel strips on the left (fader, meter, routing pills, assigned apps),
//! a grouped device rack on the right (hardware outputs and inputs as compact rows), and the
//! docked effects drawer below the strips.
//!
//! Hardware devices are endpoints, not mix channels, so they live in the rack instead of taking
//! a full-height strip each; strips route to them with `A1`/`A2` (outputs) or `I1` (inputs) pills.

use cpui::{IconName, Sizing, Theme, Ui};
use klang_protocol::{AppStreamInfo, NodeId, VirtualNodeInfo, VirtualNodeKind};

use crate::state::{ActiveView, Device, PluginKey, StripDensity, UiCommand, UiState};
use crate::widgets::{
    Axis, GainReduction, PillTone, RenameEvent, caption, db_scale, format_gain, gain_fader,
    h_meter, inline_rename_editor, label_button, pill, stereo_meter,
};

/// Width of the device rack.
const RACK_W: f32 = 256.0;

/// Drag payload carried when moving an application stream between strips or devices.
#[derive(Debug, Clone)]
struct AppDrag {
    node: NodeId,
    name: String,
}

/// Deferred mixer intent, applied after the frame's widgets have been laid out.
#[derive(Debug)]
pub(crate) enum MixerAction {
    Command(UiCommand),
    Select(String),
    OpenEffects(String),
    OpenDeviceFx(String),
    CloseEffects,
    /// Float the effects panel over the patchbay, or dock it back under the graph.
    ToggleFxFloating,
    /// Open the effects panel on a chain (`dsp.*` target).
    OpenChain(String),
    /// Draw a chain as one card on the patchbay, or as a node per effect again.
    ToggleChainFold(String),
    SelectSlot(usize),
    SelectBand(usize),
    CreateStrip(VirtualNodeKind),
    BeginRename(String),
    UpdateRename(String),
    CommitRename,
    CancelRename,
    /// Open the Plugins view aimed at inserting into this chain.
    BrowsePlugins(String),
    /// Open the Plugins view on one plugin.
    ShowPlugin(PluginKey),
    /// Open or close the floating app / rule picker for this virtual channel.
    ToggleAppPicker(String),
}

/// Renders the Mixer workspace.
pub(crate) fn view_mixer(state: &mut UiState, ui: &mut Ui<'_>) {
    let theme = ui.theme();
    let mut actions = Vec::new();

    ui.row().fill().bg(theme.background).children(|ui| {
        ui.column().h_fill().w_fill().min_w(0).children(|ui| {
            ui.scroll()
                .flex_row()
                .w_fill()
                .h_fill()
                .min_h(300)
                .px(6)
                .children(|ui| render_virtual_group(state, &theme, &mut actions, ui));
        });
        ui.vertical_separator();
        render_device_rack(state, &theme, &mut actions, ui);
    });

    if let Some(drag) = ui.drag_payload::<AppDrag>() {
        let name = drag.name.clone();
        ui.drag_preview(|ui| {
            ui.row()
                .px(10)
                .py(4)
                .bg(theme.accent.alpha(0.9))
                .rounded(5)
                .children(|ui| {
                    ui.text(&name)
                        .text_size(11)
                        .text_color(theme.accent_foreground);
                });
        });
    }

    apply_actions(state, actions);
    crate::channel_picker::render_channel_picker(state, ui);
}

pub(crate) fn apply_actions(state: &mut UiState, actions: Vec<MixerAction>) {
    for action in actions {
        match action {
            MixerAction::Command(cmd) => state.push_command(cmd),
            MixerAction::Select(id) => state.select_virtual(&id),
            // Effects are edited in the patchbay; mixer FX pills jump there.
            MixerAction::OpenEffects(id) => {
                state.select_virtual_for_dsp(&id);
                state.view = ActiveView::Patchbay;
                state.patchbay.reveal = Some(id);
            }
            MixerAction::OpenDeviceFx(name) => {
                state.open_device_fx(&name);
                state.view = ActiveView::Patchbay;
                state.patchbay.reveal = Some(name);
            }
            MixerAction::CloseEffects => state.close_dsp_drawer(),
            MixerAction::ToggleFxFloating => {
                state.patchbay.fx_floating = !state.patchbay.fx_floating;
            }
            MixerAction::OpenChain(target) => state.open_chain(&target),
            MixerAction::ToggleChainFold(target) => state.toggle_chain_folded(&target),
            MixerAction::SelectSlot(idx) => {
                state.selected_dsp_slot = idx;
                state.selected_eq_band = 0;
            }
            MixerAction::SelectBand(idx) => state.selected_eq_band = idx,
            MixerAction::BeginRename(id) => state.begin_rename(&id),
            MixerAction::UpdateRename(draft) => {
                if let Some(r) = &mut state.renaming {
                    r.draft = draft;
                }
            }
            MixerAction::CommitRename => state.commit_rename(),
            MixerAction::CancelRename => state.cancel_rename(),
            MixerAction::BrowsePlugins(target) => state.browse_plugins(&target),
            MixerAction::ToggleAppPicker(id) => state.channel_picker.toggle(&id),
            MixerAction::ShowPlugin(key) => {
                if !state.plugins.filter.admits(key.format) {
                    state.plugins.filter = crate::state::FormatFilter::All;
                }
                if !state.plugins.query.is_empty()
                    && !state.plugins.visible().any(|p| PluginKey::of(p) == key)
                {
                    state.plugins.query.clear();
                }
                state.plugins.selected = Some(key);
                state.view = ActiveView::Plugins;
            }
            MixerAction::CreateStrip(kind) => {
                let (prefix, name) = match kind {
                    VirtualNodeKind::Sink => ("sink", "Sink"),
                    VirtualNodeKind::Source => ("source", "Source"),
                };
                let id = state.next_unique_virtual_id(prefix);
                let n = state.virtual_nodes.len() + 1;
                let label = format!("{name} {n}");
                // Open the name field as soon as the new strip appears.
                state.renaming = Some(crate::state::RenameDraft {
                    id: id.clone(),
                    draft: label.clone(),
                });
                state.push_command(UiCommand::CreateVirtual { id, label, kind });
            }
        }
    }
}

fn group_header(theme: &Theme, label: &str, ui: &mut Ui<'_>, extra: impl FnOnce(&mut Ui<'_>)) {
    ui.row()
        .w_fill()
        .h(36)
        .px(4)
        .items_center()
        .gap(8)
        .children(|ui| {
            caption(theme, ui, label);
            extra(ui);
        });
}

fn render_virtual_group(
    state: &UiState,
    theme: &Theme,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    let unassigned: Vec<&AppStreamInfo> = state
        .apps
        .iter()
        .filter(|a| a.target_virtual_id.is_none() && a.target_node_id.is_none())
        .collect();

    // With no strips the group spans the scroll viewport so the empty state can centre.
    let width = if state.virtual_nodes.is_empty() {
        Sizing::FILL
    } else {
        Sizing::Fit
    };
    ui.column().w(width).h_fill().pb(8).children(|ui| {
        group_header(theme, "CHANNELS", ui, |ui| {
            let add = ui
                .button("Add channel")
                .icon(IconName::Plus)
                .ghost()
                .small()
                .icon_only()
                .tooltip("Add channel")
                .response();
            ui.dropdown_menu(&add).children(|ui| {
                if ui.menu_item("Virtual sink (playback)").clicked() {
                    actions.push(MixerAction::CreateStrip(VirtualNodeKind::Sink));
                }
                if ui.menu_item("Virtual source (capture)").clicked() {
                    actions.push(MixerAction::CreateStrip(VirtualNodeKind::Source));
                }
            });
            if ui.drag_payload::<AppDrag>().is_some() {
                ui.text("Drop on a channel or device")
                    .text_size(11)
                    .text_color(theme.accent);
            } else if !unassigned.is_empty() {
                ui.text("Unrouted")
                    .text_size(11)
                    .text_color(theme.muted_foreground);
                for (idx, app) in unassigned.iter().enumerate() {
                    ui.key(("unassigned", idx), |ui| {
                        let chip = ui
                            .button(&app.app_name)
                            .outline()
                            .small()
                            .tooltip("Drag onto a channel")
                            .response();
                        drag_app(ui, &chip, app);
                    });
                }
            }
        });
        if state.virtual_nodes.is_empty() {
            render_empty_console(actions, ui);
            return;
        }
        ui.row().h_fill().gap(6).children(|ui| {
            for (idx, v) in state.virtual_nodes.iter().enumerate() {
                ui.key(("strip", idx), |ui| {
                    channel_strip(state, theme, v, actions, ui);
                });
            }
        });
    });
}

fn render_empty_console(actions: &mut Vec<MixerAction>, ui: &mut Ui<'_>) {
    ui.empty("No channels yet")
        .description(
            "Channels are virtual sinks apps play into, or virtual sources apps record from.",
        )
        .children(|ui| {
            if ui
                .button("Add virtual sink")
                .icon(IconName::Plus)
                .small()
                .clicked()
            {
                actions.push(MixerAction::CreateStrip(VirtualNodeKind::Sink));
            }
        });
}

fn drag_app(ui: &mut Ui<'_>, handle: &cpui::Response, app: &AppStreamInfo) {
    let payload = AppDrag {
        node: app.node_id,
        name: app.app_name.clone(),
    };
    let _dragging = ui.drag_source(handle, move || payload);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Selection {
    Selected,
    Unselected,
}

fn channel_strip(
    state: &UiState,
    theme: &Theme,
    v: &VirtualNodeInfo,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    let selected = if state.selected_virtual_id.as_deref() == Some(v.id.as_str()) {
        Selection::Selected
    } else {
        Selection::Unselected
    };
    let any_solo = state.virtual_nodes.iter().any(|s| s.solo);
    let dimmed = any_solo && !v.solo;
    let accent = state.theme.signal.strip_accent(v.color.as_deref());
    let drop_hover = ui.drag_payload::<AppDrag>().is_some()
        && v.kind == VirtualNodeKind::Sink
        && ui.local_mut("strip_hover", || false, |h| *h);
    let card_bg = if drop_hover {
        theme.background.mix(theme.accent, 0.14)
    } else if selected == Selection::Selected {
        theme.background.mix(theme.accent, 0.06)
    } else {
        theme.background.mix(theme.foreground, 0.03)
    };
    let outline = if drop_hover {
        theme.accent
    } else if selected == Selection::Selected {
        theme.accent.alpha(0.45)
    } else {
        card_bg
    };
    let density = state.density;

    let ((), card) = ui
        .column()
        .w(density.strip_width())
        .h_fill()
        .bg(card_bg)
        .border(1, outline)
        .rounded(6)
        .overflow_hidden()
        .opacity(if dimmed { 0.45 } else { 1.0 })
        .children_with_response(|ui| {
            ui.row()
                .w_fill()
                .h(2)
                .bg(accent.alpha(0.85))
                .children(|_| {});
            ui.column().fill().px(7).pt(4).pb(8).gap(4).children(|ui| {
                strip_header(state, theme, v, selected, actions, ui);
                strip_fader(state, theme, v, selected, actions, ui);
                strip_toggles(v, density, actions, ui);
                strip_routes(state, v, actions, ui);
                if density.roomy() {
                    strip_apps(state, theme, v, actions, ui);
                }
            });
        });

    ui.context_menu(&card)
        .children(|ui| channel_menu(v, actions, ui));

    if v.kind == VirtualNodeKind::Sink {
        let mut target = ui.drop_target::<AppDrag>(&card);
        let hovered = target.hovered();
        if let Some(app) = target.drop() {
            actions.push(MixerAction::Command(UiCommand::AssignApp {
                app_node: app.node,
                target: v.id.clone(),
            }));
        }
        ui.local_mut("strip_hover", || false, |h| *h = hovered);
    }
}

fn strip_header(
    state: &UiState,
    theme: &Theme,
    v: &VirtualNodeInfo,
    selected: Selection,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    let open = selected == Selection::Selected && state.dsp_drawer_open;
    let editing = state.renaming.as_ref().filter(|r| r.id == v.id);
    ui.row().w_fill().items_center().gap(2).children(|ui| {
        if let Some(r) = editing {
            strip_name_editor(r, v, actions, ui);
            return;
        }
        let click = label_button(ui, &v.label, theme.foreground);
        if click.double_clicked {
            actions.push(MixerAction::BeginRename(v.id.clone()));
        } else if click.activated {
            actions.push(MixerAction::Select(v.id.clone()));
        }
        let fx = if v.dsp_chain.is_empty() {
            "FX".to_owned()
        } else {
            format!("FX {}", v.dsp_chain.len())
        };
        if pill(
            ui,
            &fx,
            &format!("Edit effects for {} in the patchbay", v.label),
            PillTone::from(open),
            34,
        ) {
            actions.push(MixerAction::OpenEffects(v.id.clone()));
        }
    });
    let sub = match v.kind {
        VirtualNodeKind::Sink => "Virtual sink",
        VirtualNodeKind::Source => "Virtual source",
    };
    ui.row().w_fill().h(20).items_center().children(|ui| {
        ui.text(sub)
            .text_size(10)
            .text_color(theme.muted_foreground.alpha(0.8))
            .truncate();
        ui.spacer();
        let more = ui
            .button("Channel options")
            .icon(IconName::More)
            .ghost()
            .small()
            .icon_only()
            .tooltip("Rename, effects, remove")
            .response();
        ui.dropdown_menu(&more)
            .children(|ui| channel_menu(v, actions, ui));
    });
}

/// Shared contents of a strip's right-click menu and its options (`⋯`) menu.
fn channel_menu(v: &VirtualNodeInfo, actions: &mut Vec<MixerAction>, ui: &mut Ui<'_>) {
    if ui.menu_item("Rename").icon(IconName::Edit).clicked() {
        actions.push(MixerAction::BeginRename(v.id.clone()));
    }
    if ui.menu_item("Effects…").clicked() {
        actions.push(MixerAction::OpenEffects(v.id.clone()));
    }
    if v.kind == VirtualNodeKind::Sink && ui.menu_item("Apps & rules…").clicked() {
        actions.push(MixerAction::ToggleAppPicker(v.id.clone()));
    }
    ui.menu_separator();
    if ui
        .menu_item(format!("Remove {}", v.label))
        .icon(IconName::Trash)
        .danger()
        .clicked()
    {
        actions.push(MixerAction::Command(UiCommand::DeleteVirtual {
            id: v.id.clone(),
        }));
    }
}

/// Inline name field: Enter or clicking away saves, Esc cancels.
fn strip_name_editor(
    r: &crate::state::RenameDraft,
    v: &VirtualNodeInfo,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    match inline_rename_editor(ui, r, &format!("Rename {}", v.label), None) {
        RenameEvent::Cancel => actions.push(MixerAction::CancelRename),
        RenameEvent::Editing(draft) => {
            actions.push(MixerAction::UpdateRename(draft));
        }
        RenameEvent::Commit(draft) => {
            actions.push(MixerAction::UpdateRename(draft));
            actions.push(MixerAction::CommitRename);
        }
    }
}

fn strip_fader(
    state: &UiState,
    theme: &Theme,
    v: &VirtualNodeInfo,
    selected: Selection,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    let is_selected = selected == Selection::Selected;
    let meter = v.node_id.and_then(|id| state.meters.get(&id).copied());
    let gr = match state.density {
        StripDensity::Broadcast => GainReduction::Shown,
        StripDensity::Compact | StripDensity::Standard => GainReduction::Hidden,
    };
    let gain = v.gain_db.get();
    ui.row()
        .w_fill()
        .h_fill()
        .min_h(64)
        .py(6)
        .gap(6)
        .justify_center()
        .children(|ui| {
            if state.density.roomy() {
                db_scale(ui);
            }
            stereo_meter(
                ui,
                &state.theme.signal,
                &format!("{} level", v.label),
                meter,
                gr,
            );
            let fill = Some(if is_selected {
                state.theme.signal.strip_accent(v.color.as_deref())
            } else {
                theme.muted_foreground.alpha(0.45)
            });
            if let Some(next) =
                gain_fader(ui, &format!("{} gain", v.label), gain, fill, Axis::Vertical)
            {
                actions.push(MixerAction::Command(UiCommand::SetGain {
                    target: v.id.clone(),
                    gain_db: next,
                }));
                if !is_selected {
                    actions.push(MixerAction::Select(v.id.clone()));
                }
            }
        });

    ui.row().w_fill().justify_center().children(|ui| {
        ui.text(format_gain(gain))
            .mono()
            .tabular_nums(true)
            .text_size(11)
            .text_color(if is_selected {
                theme.foreground
            } else {
                theme.muted_foreground
            });
    });

    if state.density.roomy() {
        let pan = v.pan.get();
        let mut next = pan;
        ui.row().w_fill().px(4).children(|ui| {
            ui.slider(&mut next, -1.0..=1.0)
                .w_fill()
                .aria_label(format!("{} pan", v.label));
        });
        if (next - pan).abs() > 0.01 {
            actions.push(MixerAction::Command(UiCommand::SetPan {
                target: v.id.clone(),
                pan: if next.abs() < 0.04 { 0.0 } else { next },
            }));
        }
    }
}

fn strip_toggles(
    v: &VirtualNodeInfo,
    density: StripDensity,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    ui.row().w_fill().gap(3).children(|ui| {
        let target = || v.id.clone();
        let mute = if v.muted {
            PillTone::Danger
        } else {
            PillTone::Neutral
        };
        if pill(ui, "M", &format!("Mute {}", v.label), mute, Sizing::FILL) {
            actions.push(MixerAction::Command(UiCommand::ToggleMute {
                target: target(),
            }));
        }
        let solo = if v.solo {
            PillTone::Warning
        } else {
            PillTone::Neutral
        };
        if pill(ui, "S", &format!("Solo {}", v.label), solo, Sizing::FILL) {
            actions.push(MixerAction::Command(UiCommand::ToggleSolo {
                target: target(),
            }));
        }
        if pill(
            ui,
            if density.roomy() { "Mono" } else { "1ch" },
            &format!("Mono {}", v.label),
            PillTone::from(v.mono),
            Sizing::FILL,
        ) {
            actions.push(MixerAction::Command(UiCommand::ToggleMono {
                target: target(),
            }));
        }
    });
}

/// Routing pills: sinks feed hardware outputs (`A1`, `A2`), sources take hardware inputs (`I1`).
fn strip_routes(
    state: &UiState,
    v: &VirtualNodeInfo,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    let Some(node) = v.node_id else {
        return;
    };
    let devices = match v.kind {
        VirtualNodeKind::Sink => state.hardware_outputs(),
        VirtualNodeKind::Source => state.hardware_inputs(),
    };
    if devices.is_empty() {
        return;
    }
    ui.row().w_fill().gap(3).children(|ui| {
        for (idx, dev) in devices.iter().enumerate() {
            let (output_node, input_node, verb) = match v.kind {
                VirtualNodeKind::Sink => (node, dev.node.id, "to"),
                VirtualNodeKind::Source => (dev.node.id, node, "from"),
            };
            let on = state.is_linked(output_node, input_node);
            ui.key(("route", idx), |ui| {
                let aria = format!("Route {} {verb} {}", v.label, dev.node.label);
                if pill(ui, dev.short, &aria, PillTone::from(on), Sizing::FILL) {
                    let cmd = if on {
                        UiCommand::UnlinkNodes {
                            output_node,
                            input_node,
                        }
                    } else {
                        UiCommand::LinkNodes {
                            output_node,
                            input_node,
                        }
                    };
                    actions.push(MixerAction::Command(cmd));
                }
            });
        }
    });
}

/// Fixed-height footer so every strip's fader lines up: sinks show an Apps / rules picker
/// button plus the apps playing into them (draggable), sources list the apps recording from them.
fn strip_apps(
    state: &UiState,
    theme: &Theme,
    v: &VirtualNodeInfo,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    ui.separator();
    ui.column()
        .w_fill()
        .h(72)
        .gap(2)
        .overflow_hidden()
        .children(|ui| {
            let empty = match v.kind {
                VirtualNodeKind::Sink => {
                    let rule_count = state.rules.iter().filter(|r| r.target == v.id).count();
                    let open = state.channel_picker.pane.is_open_on(&v.id);
                    let label = if rule_count > 0 {
                        format!("Apps · {rule_count}")
                    } else {
                        "Apps".to_owned()
                    };
                    let picker_btn = ui
                        .button(&label)
                        .icon(IconName::Plus)
                        .small()
                        .w_fill()
                        .tooltip("Choose apps and auto-routing rules for this channel");
                    let clicked = if open {
                        picker_btn.outline().clicked()
                    } else {
                        picker_btn.ghost().clicked()
                    };
                    if clicked {
                        actions.push(MixerAction::ToggleAppPicker(v.id.clone()));
                    }

                    let assigned: Vec<&AppStreamInfo> = state
                        .apps
                        .iter()
                        .filter(|a| a.target_virtual_id.as_deref() == Some(v.id.as_str()))
                        .collect();
                    for (idx, app) in assigned.iter().enumerate() {
                        ui.key(("app", idx), |ui| {
                            let btn = ui
                                .button(&app.app_name)
                                .ghost()
                                .small()
                                .tooltip("Drag onto another channel or device")
                                .response();
                            drag_app(ui, &btn, app);
                        });
                    }
                    assigned.is_empty().then_some("Drop apps here")
                }
                VirtualNodeKind::Source => {
                    let recorders: Vec<&str> = v.node_id.map_or_else(Vec::new, |id| {
                        state
                            .nodes
                            .iter()
                            .filter(|n| {
                                n.kind == klang_protocol::NodeKind::StreamIn
                                    && state.is_linked(id, n.id)
                            })
                            .map(|n| n.label.as_str())
                            .collect()
                    });
                    for name in &recorders {
                        ui.row()
                            .w_fill()
                            .px(8)
                            .py(3)
                            .gap(5)
                            .items_center()
                            .children(|ui| {
                                ui.icon(IconName::Mic)
                                    .size(10)
                                    .text_color(theme.muted_foreground);
                                ui.text(*name)
                                    .text_size(11)
                                    .text_color(theme.foreground.alpha(0.85))
                                    .truncate();
                            });
                    }
                    recorders.is_empty().then_some("No recorders")
                }
            };
            if let Some(text) = empty {
                ui.row().w_fill().py(8).justify_center().children(|ui| {
                    ui.text(text)
                        .text_size(10)
                        .text_color(theme.muted_foreground.alpha(0.55));
                });
            }
        });
}

fn render_device_rack(
    state: &UiState,
    theme: &Theme,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    let outputs = state.hardware_outputs();
    let inputs = state.hardware_inputs();
    ui.column()
        .w(RACK_W)
        .h_fill()
        .bg(theme.background.mix(theme.surface, 0.45))
        .children(|ui| {
            group_header(theme, "DEVICES", ui, |ui| {
                ui.spacer();
                ui.text(format!("{} out · {} in", outputs.len(), inputs.len()))
                    .text_size(10)
                    .text_color(theme.muted_foreground.alpha(0.7));
            });
            ui.scroll()
                .w_fill()
                .h_fill()
                .px(8)
                .pb(8)
                .gap(6)
                .children(|ui| {
                    render_device_section(
                        state,
                        theme,
                        "Outputs",
                        IconName::Headphones,
                        &outputs,
                        actions,
                        ui,
                    );
                    ui.row().h(6).children(|_| {});
                    render_device_section(
                        state,
                        theme,
                        "Inputs",
                        IconName::Mic,
                        &inputs,
                        actions,
                        ui,
                    );
                });
        });
}

fn render_device_section(
    state: &UiState,
    theme: &Theme,
    title: &str,
    icon: IconName,
    devices: &[Device<'_>],
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    ui.row()
        .w_fill()
        .px(2)
        .gap(6)
        .items_center()
        .children(|ui| {
            ui.icon(icon).size(12).text_color(theme.muted_foreground);
            ui.text(title)
                .text_size(11)
                .font_medium()
                .text_color(theme.muted_foreground);
        });
    if devices.is_empty() {
        ui.text("None detected")
            .text_size(11)
            .text_color(theme.muted_foreground.alpha(0.6));
    }
    for (idx, dev) in devices.iter().enumerate() {
        ui.key((title, idx), |ui| {
            device_row(state, theme, dev, actions, ui);
        });
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "one device card: header, feeds, meter, fader"
)]
fn device_row(
    state: &UiState,
    theme: &Theme,
    dev: &Device<'_>,
    actions: &mut Vec<MixerAction>,
    ui: &mut Ui<'_>,
) {
    let node = dev.node;
    let target = node.id.0.to_string();
    let accepts_apps = node.kind == klang_protocol::NodeKind::Sink;
    let drop_hover = accepts_apps
        && ui.drag_payload::<AppDrag>().is_some()
        && ui.local_mut("dev_hover", || false, |h| *h);
    let bg = if drop_hover {
        theme.background.mix(theme.accent, 0.14)
    } else {
        theme.background.mix(theme.foreground, 0.035)
    };
    let feeds: Vec<&str> = state
        .virtual_nodes
        .iter()
        .filter(|v| {
            v.node_id.is_some_and(|id| match v.kind {
                VirtualNodeKind::Sink => state.is_linked(id, node.id),
                VirtualNodeKind::Source => state.is_linked(node.id, id),
            })
        })
        .map(|v| v.label.as_str())
        .collect();
    let muted_fg = theme.muted_foreground;

    let ((), card) = ui
        .column()
        .w_fill()
        .px(10)
        .py(8)
        .gap(5)
        .bg(bg)
        .border(1, if drop_hover { theme.accent } else { bg })
        .rounded(6)
        .opacity(if node.muted { 0.6 } else { 1.0 })
        .children_with_response(|ui| {
            ui.row().w_fill().items_center().gap(6).children(|ui| {
                ui.badge(dev.short).primary();
                ui.text(&node.label)
                    .text_size(12)
                    .font_semibold()
                    .truncate()
                    .w_fill()
                    .text_color(theme.foreground);
                let mute = if node.muted {
                    PillTone::Danger
                } else {
                    PillTone::Neutral
                };
                let fx_open =
                    state.dsp_drawer_open && state.fx_device.as_deref() == Some(node.name.as_str());
                let fx_count = node.dsp_chain.len();
                let fx_label = if fx_count == 0 {
                    "FX".to_owned()
                } else {
                    format!("FX {fx_count}")
                };
                let fx_tone = PillTone::from(fx_open || fx_count > 0);
                if pill(
                    ui,
                    &fx_label,
                    &format!("Edit effects on {} in the patchbay", node.label),
                    fx_tone,
                    if fx_count == 0 { 26 } else { 38 },
                ) {
                    actions.push(MixerAction::OpenDeviceFx(node.name.clone()));
                }
                if pill(ui, "M", &format!("Mute {}", node.label), mute, 26) {
                    actions.push(MixerAction::Command(UiCommand::ToggleMute {
                        target: target.clone(),
                    }));
                }
            });
            let fed = if feeds.is_empty() {
                "Not routed".to_owned()
            } else {
                let arrow = if accepts_apps { "←" } else { "→" };
                format!("{arrow} {}", feeds.join(", "))
            };
            ui.text(fed)
                .text_size(10)
                .text_color(muted_fg.alpha(0.8))
                .truncate();
            h_meter(
                ui,
                &state.theme.signal,
                &format!("{} level", node.label),
                state.meters.get(&node.id).copied(),
            );
            ui.row().w_fill().items_center().gap(4).children(|ui| {
                let gain = node.gain_db.get();
                if let Some(next) = gain_fader(
                    ui,
                    &format!("{} gain", node.label),
                    gain,
                    Some(muted_fg.alpha(0.45)),
                    Axis::Horizontal,
                ) {
                    actions.push(MixerAction::Command(UiCommand::SetGain {
                        target: target.clone(),
                        gain_db: next,
                    }));
                }
                ui.row().w(34).justify_end().children(|ui| {
                    ui.text(format_gain(gain))
                        .mono()
                        .tabular_nums(true)
                        .text_size(10)
                        .text_color(muted_fg);
                });
            });
        });

    if accepts_apps {
        let mut drop = ui.drop_target::<AppDrag>(&card);
        let hovered = drop.hovered();
        if let Some(app) = drop.drop() {
            actions.push(MixerAction::Command(UiCommand::AssignApp {
                app_node: app.node,
                target: node.id.0.to_string(),
            }));
        }
        ui.local_mut("dev_hover", || false, |h| *h = hovered);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_strip_action_queues_unique_virtual_sink() {
        let mut state = UiState::demo_console();
        apply_actions(
            &mut state,
            vec![
                MixerAction::CreateStrip(VirtualNodeKind::Sink),
                MixerAction::CreateStrip(VirtualNodeKind::Sink),
            ],
        );
        let ids: Vec<String> = state
            .drain_commands()
            .into_iter()
            .filter_map(|c| {
                if let UiCommand::CreateVirtual { id, .. } = c {
                    Some(id)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(ids, ["sink-1", "sink-2"]);
    }
}
