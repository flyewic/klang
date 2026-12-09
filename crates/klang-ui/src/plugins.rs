//! Plugins view: the native CLAP and LV2 library `klangd` discovered on the left (search,
//! format filter, vendor groups), and the selected plugin's detail on the right: identity,
//! "Add to chain" for any channel or device, the chains already hosting it, and its parameters.

use std::collections::BTreeMap;

use cpui::accesskit::Role;
use cpui::{Color, Font, FontWeight, IconName, Rect, Sizing, Theme, Ui};
use klang_protocol::{DspEffectParams, DspPluginFormat, DspPluginInfo, DspPluginParamInfo};

use crate::state::{
    ActiveView, Fetch, FormatFilter, PluginKey, PluginUsage, UiCommand, UiState, format_label,
};
use crate::widgets::{caption, fit_text, hline, vline};

/// Width of the library panel.
const PANEL_W: f32 = 320.0;
/// Parameter table column widths (the name column takes the rest).
const COL_RANGE: f32 = 150.0;
const COL_DEFAULT: f32 = 96.0;
const COL_BAR: f32 = 120.0;
const COL_KIND: f32 = 84.0;
const COL_GAP: f32 = 12.0;
/// Vendor heading for plugins that do not report one.
const NO_VENDOR: &str = "Other";

/// Deferred Plugins view intent, applied after the frame's widgets have been laid out.
#[derive(Debug)]
enum PluginAct {
    Command(UiCommand),
    Select(PluginKey),
    Query(String),
    SearchFocus(bool),
    Filter(FormatFilter),
    Target(String),
    Open { target: String, slot: usize },
}

/// Renders the Plugins view.
pub(crate) fn view_plugins(state: &mut UiState, ui: &mut Ui<'_>) {
    let theme = ui.theme();
    let mut acts = Vec::new();

    if let Some(key) = state.plugins.selected.clone() {
        state.request_plugin_params(key.format, &key.id);
    }

    ui.row().fill().bg(theme.background).children(|ui| {
        if !state.connected {
            ui.column().fill().center().children(|ui| {
                ui.empty("Not connected")
                    .icon(IconName::Modules)
                    .description("CLAP and LV2 plugins appear here once klang-gui reaches klangd.");
            });
            return;
        }
        match &state.plugins.scan {
            Fetch::Idle | Fetch::Loading => render_scanning(&theme, ui),
            Fetch::Failed(err) => render_scan_failed(err, &mut acts, ui),
            Fetch::Ready(list) if list.is_empty() => render_no_plugins(state, &mut acts, ui),
            Fetch::Ready(_) => {
                render_library(state, &theme, &mut acts, ui);
                vline(&theme, ui);
                render_detail(state, &theme, &mut acts, ui);
            }
        }
    });

    state.plugins.search_focused = false;
    for act in acts {
        match act {
            PluginAct::Command(cmd) => state.push_command(cmd),
            PluginAct::Select(key) => state.plugins.selected = Some(key),
            PluginAct::Query(q) => state.plugins.query = q,
            PluginAct::SearchFocus(focused) => state.plugins.search_focused = focused,
            PluginAct::Filter(f) => state.plugins.filter = f,
            PluginAct::Target(t) => state.plugins.insert_target = Some(t),
            PluginAct::Open { target, slot } => {
                state.open_fx(&target, slot);
                state.view = ActiveView::Patchbay;
                state.patchbay.reveal = Some(target);
            }
        }
    }
}

fn render_scanning(theme: &Theme, ui: &mut Ui<'_>) {
    ui.column()
        .fill()
        .center()
        .gap(10)
        .items_center()
        .children(|ui| {
            ui.spinner().size(22);
            ui.text("Scanning CLAP and LV2 folders…")
                .text_size(13)
                .text_color(theme.foreground);
            ui.text("klangd opens each bundle once to read its name and vendor.")
                .text_size(11)
                .text_color(theme.muted_foreground);
        });
}

#[derive(Clone, Copy)]
enum RescanState {
    Idle,
    Scanning,
}

fn rescan_button(ui: &mut Ui<'_>, state: RescanState, acts: &mut Vec<PluginAct>) {
    if ui
        .button("Rescan")
        .icon(IconName::Refresh)
        .small()
        .outline()
        .disabled(matches!(state, RescanState::Scanning))
        .tooltip("Scan the plugin folders again")
        .clicked()
    {
        acts.push(PluginAct::Command(UiCommand::ScanPlugins));
    }
}

fn render_scan_failed(err: &str, acts: &mut Vec<PluginAct>, ui: &mut Ui<'_>) {
    ui.column().fill().center().children(|ui| {
        ui.empty("Plugin scan failed")
            .icon(IconName::Warning)
            .description(err)
            .children(|ui| rescan_button(ui, RescanState::Idle, acts));
    });
}

fn render_no_plugins(state: &UiState, acts: &mut Vec<PluginAct>, ui: &mut Ui<'_>) {
    ui.column().fill().center().children(|ui| {
        ui.empty("No plugins found")
            .icon(IconName::Modules)
            .description(
                "Install CLAP plugins into ~/.clap or /usr/lib/clap and LV2 bundles into ~/.lv2 \
                 or /usr/lib/lv2 (or point CLAP_PATH / LV2_PATH at them), then rescan.",
            )
            .children(|ui| {
                let rescan = if state.plugins.scanning {
                    RescanState::Scanning
                } else {
                    RescanState::Idle
                };
                rescan_button(ui, rescan, acts);
            });
    });
}

// Library panel --------------------------------------------------------------------------------

/// Number of chain slots hosting each plugin, for the library's usage badges.
fn usage_counts(state: &UiState) -> BTreeMap<(bool, &str), usize> {
    let mut counts = BTreeMap::new();
    let chains = state
        .virtual_nodes
        .iter()
        .map(|v| v.dsp_chain.as_slice())
        .chain(state.nodes.iter().map(|n| n.dsp_chain.as_slice()));
    for chain in chains {
        for slot in chain {
            if let DspEffectParams::External {
                plugin_id, format, ..
            } = &slot.effect
            {
                let is_clap = matches!(format, DspPluginFormat::Clap);
                *counts.entry((is_clap, plugin_id.as_str())).or_insert(0) += 1;
            }
        }
    }
    counts
}

fn render_library(state: &UiState, theme: &Theme, acts: &mut Vec<PluginAct>, ui: &mut Ui<'_>) {
    let lib = &state.plugins;
    let all = lib.plugins();
    let clap = all
        .iter()
        .filter(|p| p.format == DspPluginFormat::Clap)
        .count();
    let lv2 = all.len() - clap;

    ui.column()
        .w(PANEL_W)
        .h_fill()
        .bg(theme.surface)
        .children(|ui| {
            ui.row()
                .w_fill()
                .h(40)
                .px(14)
                .items_center()
                .gap(8)
                .children(|ui| {
                    ui.icon(IconName::Modules)
                        .size(14)
                        .text_color(theme.muted_foreground);
                    ui.text("Plugin library")
                        .text_size(13)
                        .font_semibold()
                        .text_color(theme.foreground);
                    ui.spacer();
                    if lib.scanning {
                        ui.spinner().size(12);
                    }
                    if ui
                        .button("Rescan plugins")
                        .icon(IconName::Refresh)
                        .ghost()
                        .small()
                        .icon_only()
                        .disabled(lib.scanning)
                        .tooltip("Rescan plugin folders")
                        .clicked()
                    {
                        acts.push(PluginAct::Command(UiCommand::ScanPlugins));
                    }
                });
            hline(theme, ui);
            ui.column().w_fill().px(12).py(10).gap(8).children(|ui| {
                let mut query = lib.query.clone();
                let resp = ui
                    .text_input(&mut query)
                    .placeholder("Search name, vendor, or ID")
                    .icon(IconName::Search)
                    .clearable()
                    .small()
                    .aria_label("Search plugins")
                    .response();
                if resp.focused() {
                    acts.push(PluginAct::SearchFocus(true));
                }
                if resp.changed() {
                    acts.push(PluginAct::Query(query));
                }
                let mut filter = lib.filter;
                let changed = ui
                    .segmented(&mut filter)
                    .small()
                    .w_fill()
                    .aria_label("Plugin format")
                    .children(|g| {
                        g.item(FormatFilter::All, "All").badge(all.len());
                        g.item(FormatFilter::Clap, "CLAP").badge(clap);
                        g.item(FormatFilter::Lv2, "LV2").badge(lv2);
                    });
                if changed {
                    acts.push(PluginAct::Filter(filter));
                }
            });
            hline(theme, ui);
            render_plugin_list(state, theme, acts, ui);
        });
}

fn render_plugin_list(state: &UiState, theme: &Theme, acts: &mut Vec<PluginAct>, ui: &mut Ui<'_>) {
    let lib = &state.plugins;
    let mut groups: BTreeMap<String, Vec<&DspPluginInfo>> = BTreeMap::new();
    for p in lib.visible() {
        let vendor = p.vendor.as_deref().filter(|v| !v.trim().is_empty());
        groups
            .entry(vendor.unwrap_or(NO_VENDOR).to_owned())
            .or_default()
            .push(p);
    }
    if groups.is_empty() {
        ui.column()
            .w_fill()
            .px(14)
            .py(24)
            .gap(6)
            .items_center()
            .children(|ui| {
                ui.icon(IconName::Search)
                    .size(18)
                    .text_color(theme.muted_foreground);
                ui.text("No plugins match")
                    .text_size(12)
                    .text_color(theme.foreground);
                ui.text("Try another name or format.")
                    .text_size(11)
                    .text_color(theme.muted_foreground);
            });
        return;
    }
    // "Other" last, everything else alphabetically.
    let mut ordered: Vec<_> = groups.into_iter().collect();
    ordered.sort_by_key(|(vendor, _)| (vendor == NO_VENDOR, vendor.to_lowercase()));
    let usage = usage_counts(state);

    ui.scroll().w_fill().h_fill().children(|ui| {
        ui.column().w_fill().px(8).py(6).gap(2).children(|ui| {
            for (vendor, plugins) in &ordered {
                ui.key(("vendor", vendor.as_str()), |ui| {
                    ui.row()
                        .w_fill()
                        .h(26)
                        .px(6)
                        .items_end()
                        .pb(4)
                        .gap(6)
                        .children(|ui| {
                            caption(theme, ui, &vendor.to_uppercase());
                            ui.spacer();
                            ui.text(plugins.len().to_string())
                                .mono()
                                .text_size(10)
                                .text_color(theme.muted_foreground.alpha(0.7));
                        });
                    for p in plugins {
                        let key = PluginKey::of(p);
                        let selected = if lib.selected.as_ref() == Some(&key) {
                            RowSelection::Selected
                        } else {
                            RowSelection::Unselected
                        };
                        let uses = usage
                            .get(&(p.format == DspPluginFormat::Clap, p.id.as_str()))
                            .copied()
                            .unwrap_or(0);
                        ui.key(("plugin", format_label(p.format), p.id.as_str()), |ui| {
                            if plugin_row(ui, theme, p, selected, uses) {
                                acts.push(PluginAct::Select(key));
                            }
                        });
                    }
                });
            }
        });
    });
}

#[derive(Clone, Copy)]
enum RowSelection {
    Selected,
    Unselected,
}

/// One library row: name, version, format chip, and how many chains use it. Returns `true`
/// when activated.
fn plugin_row(
    ui: &mut Ui<'_>,
    theme: &Theme,
    p: &DspPluginInfo,
    selection: RowSelection,
    uses: usize,
) -> bool {
    let selected = matches!(selection, RowSelection::Selected);
    let fg = theme.foreground;
    let muted = theme.muted_foreground;
    let accent = theme.accent;
    let sel_bg = theme.accent.alpha(0.14);
    let hover_bg = theme.muted;
    let (chip_fill, chip_text) = format_colors(theme, p.format);
    let version = p.version.clone().unwrap_or_default();
    let resp = ui
        .canvas(Sizing::FILL, 34)
        .focusable()
        .keys(&[cpui::Key::Enter, cpui::Key::Space])
        .rounded(6)
        .aria_role(Role::Button)
        .aria_label(format!("{} ({})", p.name, format_label(p.format)))
        .aria_value(if selected { "selected" } else { "" })
        .paint(|painter| {
            let (w, h) = painter.size();
            if selected {
                painter.rounded(Rect::new(0.0, 0.0, w, h), 6.0, sel_bg);
                painter.rounded(Rect::new(0.0, 8.0, 2.5, h - 16.0), 1.25, accent);
            } else if painter.response().hovered() {
                painter.rounded(Rect::new(0.0, 0.0, w, h), 6.0, hover_bg);
            }
            // Right side: format chip, then the usage badge to its left.
            let chip_font = Font::mono(9.0).weight(FontWeight::SEMIBOLD);
            let chip_label = format_label(p.format);
            let chip_w = painter.measure(chip_font, chip_label) + 10.0;
            let chip_x = w - chip_w - 8.0;
            painter.rounded(
                Rect::new(chip_x, (h - 16.0) / 2.0, chip_w, 16.0),
                4.0,
                chip_fill,
            );
            painter.text(
                chip_font,
                (chip_x + 5.0, (h - 12.0) / 2.0),
                chip_label,
                chip_text,
            );
            let mut right = chip_x - 6.0;
            if uses > 0 {
                let badge_font = Font::mono(9.5).weight(FontWeight::SEMIBOLD);
                let text = format!("{uses}×");
                let bw = painter.measure(badge_font, &text) + 10.0;
                right -= bw;
                painter.rounded(
                    Rect::new(right, (h - 16.0) / 2.0, bw, 16.0),
                    8.0,
                    accent.alpha(0.2),
                );
                painter.text(badge_font, (right + 5.0, (h - 12.0) / 2.0), text, accent);
                right -= 6.0;
            }
            let name_font = Font::ui(12.0).weight(if selected {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            });
            let text_w = (right - 12.0).max(10.0);
            let name = fit_text(&p.name, text_w, |t| painter.measure(name_font, t));
            painter.text(name_font, (10.0, 3.5), name, fg);
            let sub_font = Font::mono(9.5);
            let sub = if version.is_empty() {
                p.id.clone()
            } else {
                format!("v{version} · {}", p.id)
            };
            let sub = fit_text(&sub, text_w, |t| painter.measure(sub_font, t));
            painter.text(sub_font, (10.0, 19.0), sub, muted);
        });
    resp.clicked()
        || ui.key_pressed_on(&resp, cpui::Key::Enter)
        || ui.key_pressed_on(&resp, cpui::Key::Space)
}

/// Chip fill and text colour for a plugin format.
pub(crate) fn format_colors(theme: &Theme, format: DspPluginFormat) -> (Color, Color) {
    match format {
        DspPluginFormat::Clap => (theme.accent.alpha(0.18), theme.accent),
        DspPluginFormat::Lv2 => (theme.success.alpha(0.16), theme.success),
    }
}

/// A small mono `CLAP` / `LV2` chip.
pub(crate) fn format_chip(ui: &mut Ui<'_>, format: DspPluginFormat) {
    let theme = ui.theme();
    let (bg, fg) = format_colors(&theme, format);
    let label = format_label(format);
    let chip_width = if matches!(format, DspPluginFormat::Clap) {
        38
    } else {
        30
    };
    ui.canvas(chip_width, 18)
        .aria_role(Role::Label)
        .aria_label("Plugin format")
        .aria_value(label)
        .paint(|p| {
            let (w, h) = p.size();
            p.rounded(Rect::new(0.0, 0.0, w, h), 4.0, bg);
            let font = Font::mono(9.5).weight(FontWeight::SEMIBOLD);
            let tw = p.measure(font, label);
            p.text(font, ((w - tw) / 2.0, (h - 12.0) / 2.0), label, fg);
        });
}

// Detail pane ----------------------------------------------------------------------------------

fn render_detail(state: &UiState, theme: &Theme, acts: &mut Vec<PluginAct>, ui: &mut Ui<'_>) {
    let lib = &state.plugins;
    let Some(plugin) = lib
        .selected
        .as_ref()
        .and_then(|k| lib.find(k.format, &k.id))
    else {
        ui.column().fill().center().children(|ui| {
            ui.empty("Pick a plugin")
                .icon(IconName::Modules)
                .description("Its parameters and the chains using it show here.");
        });
        return;
    };
    let key = PluginKey::of(plugin);
    ui.column().fill().min_w(0).children(|ui| {
        render_identity(plugin, theme, ui);
        hline(theme, ui);
        render_insert_bar(state, plugin, theme, acts, ui);
        hline(theme, ui);
        ui.scroll().w_fill().h_fill().children(|ui| {
            ui.column().w_fill().px(16).py(12).gap(16).children(|ui| {
                render_usages(&state.plugin_usages(&key), theme, acts, ui);
                render_params(lib.params.get(&key), theme, acts, &key, ui);
            });
        });
    });
}

fn render_identity(plugin: &DspPluginInfo, theme: &Theme, ui: &mut Ui<'_>) {
    ui.column()
        .w_fill()
        .px(16)
        .pt(14)
        .pb(12)
        .gap(6)
        .children(|ui| {
            ui.row().w_fill().items_center().gap(10).children(|ui| {
                format_chip(ui, plugin.format);
                ui.text(&plugin.name)
                    .text_size(17)
                    .font_semibold()
                    .truncate()
                    .text_color(theme.foreground);
                ui.spacer();
                if let Some(v) = &plugin.version {
                    ui.text(format!("v{v}"))
                        .mono()
                        .text_size(11)
                        .text_color(theme.muted_foreground);
                }
            });
            if let Some(vendor) = plugin.vendor.as_deref().filter(|v| !v.is_empty()) {
                ui.text(vendor)
                    .text_size(12)
                    .text_color(theme.muted_foreground);
            }
            ui.row()
                .w_fill()
                .items_center()
                .gap(6)
                .pt(2)
                .children(|ui| {
                    ui.icon(IconName::Hash)
                        .size(11)
                        .text_color(theme.muted_foreground.alpha(0.7));
                    ui.text(&plugin.id)
                        .mono()
                        .text_size(11)
                        .truncate()
                        .text_color(theme.foreground.alpha(0.85))
                        .tooltip(&plugin.id);
                    if ui
                        .button("Copy ID")
                        .icon(IconName::Copy)
                        .ghost()
                        .small()
                        .icon_only()
                        .tooltip("Copy plugin ID")
                        .clicked()
                    {
                        ui.copy_text(&plugin.id);
                    }
                });
            ui.row().w_fill().items_center().gap(6).children(|ui| {
                ui.icon(IconName::Folder)
                    .size(11)
                    .text_color(theme.muted_foreground.alpha(0.7));
                ui.text(&plugin.bundle_path)
                    .mono()
                    .text_size(11)
                    .truncate()
                    .text_color(theme.muted_foreground)
                    .tooltip(&plugin.bundle_path);
            });
        });
}

/// Channels and devices a plugin can be inserted on, as `(target, label)`.
fn insert_targets(state: &UiState) -> Vec<(String, String)> {
    state
        .virtual_nodes
        .iter()
        .map(|v| (v.id.clone(), v.label.clone()))
        .chain(
            state
                .hardware_outputs()
                .into_iter()
                .chain(state.hardware_inputs())
                .map(|d| {
                    (
                        d.node.name.clone(),
                        format!("{} · {}", d.short, d.node.label),
                    )
                }),
        )
        .collect()
}

/// The chain "Add to chain" aims at: the remembered one if it still exists, else the selected
/// channel, else the first.
fn current_target(state: &UiState, options: &[(String, String)]) -> Option<String> {
    let exists = |t: &String| options.iter().any(|(id, _)| id == t);
    state
        .plugins
        .insert_target
        .clone()
        .filter(exists)
        .or_else(|| state.selected_virtual_id.clone().filter(exists))
        .or_else(|| options.first().map(|(id, _)| id.clone()))
}

fn render_insert_bar(
    state: &UiState,
    plugin: &DspPluginInfo,
    theme: &Theme,
    acts: &mut Vec<PluginAct>,
    ui: &mut Ui<'_>,
) {
    let options = insert_targets(state);
    ui.row()
        .w_fill()
        .h(48)
        .px(16)
        .items_center()
        .gap(10)
        .children(|ui| {
            caption(theme, ui, "INSERT ON");
            let Some(mut target) = current_target(state, &options) else {
                ui.text("Create a channel first.")
                    .text_size(12)
                    .text_color(theme.muted_foreground);
                return;
            };
            if ui
                .select(&mut target, &options)
                .small()
                .w(220)
                .aria_label("Chain to insert into")
                .changed()
            {
                acts.push(PluginAct::Target(target.clone()));
            }
            if ui
                .button("Add to chain")
                .icon(IconName::Plus)
                .small()
                .primary()
                .tooltip("Append this plugin to the end of the chain")
                .clicked()
            {
                acts.push(PluginAct::Target(target.clone()));
                acts.push(PluginAct::Command(UiCommand::AddEffect {
                    target,
                    effect: DspEffectParams::External {
                        plugin_id: plugin.id.clone(),
                        format: plugin.format,
                        parameters: BTreeMap::new(),
                        state_blob_b64: None,
                    },
                    index: None,
                }));
            }
            ui.spacer();
            ui.text("Runs inline on the audio thread, bypassed on fault")
                .text_size(11)
                .truncate()
                .text_color(theme.muted_foreground.alpha(0.8));
        });
}

fn section_header(theme: &Theme, ui: &mut Ui<'_>, title: &str, count: Option<usize>) {
    ui.row()
        .w_fill()
        .h(22)
        .items_center()
        .gap(8)
        .children(|ui| {
            caption(theme, ui, title);
            if let Some(n) = count {
                ui.text(n.to_string())
                    .mono()
                    .text_size(10)
                    .text_color(theme.muted_foreground.alpha(0.7));
            }
        });
}

/// Subtle rounded panel used for detail groups.
fn well(theme: &Theme, ui: &mut Ui<'_>, body: impl FnOnce(&mut Ui<'_>)) {
    ui.column()
        .w_fill()
        .bg(theme.background.mix(theme.foreground, 0.03))
        .border(1, theme.border)
        .rounded(8)
        .children(body);
}

fn render_usages(
    usages: &[PluginUsage],
    theme: &Theme,
    acts: &mut Vec<PluginAct>,
    ui: &mut Ui<'_>,
) {
    ui.column().w_fill().gap(6).children(|ui| {
        section_header(theme, ui, "IN USE", Some(usages.len()));
        well(theme, ui, |ui| {
            if usages.is_empty() {
                ui.row()
                    .w_fill()
                    .px(12)
                    .py(12)
                    .items_center()
                    .gap(8)
                    .children(|ui| {
                        ui.icon(IconName::Info)
                            .size(13)
                            .text_color(theme.muted_foreground);
                        ui.text("Not on any chain yet. Add it to a channel or device above.")
                            .text_size(11)
                            .text_color(theme.muted_foreground);
                    });
                return;
            }
            for (idx, u) in usages.iter().enumerate() {
                if idx > 0 {
                    hline(theme, ui);
                }
                ui.key(("usage", u.target.as_str(), u.slot), |ui| {
                    ui.row()
                        .w_fill()
                        .px(12)
                        .py(7)
                        .items_center()
                        .gap(10)
                        .children(|ui| {
                            let dot = if u.bypassed {
                                theme.border_strong
                            } else {
                                theme.success
                            };
                            ui.text("●").text_size(9).text_color(dot);
                            ui.text(&u.label)
                                .text_size(12)
                                .font_medium()
                                .truncate()
                                .text_color(theme.foreground);
                            ui.text(format!("slot {} of {}", u.slot + 1, u.chain_len))
                                .mono()
                                .text_size(11)
                                .text_color(theme.muted_foreground);
                            if u.bypassed {
                                ui.text("bypassed").text_size(11).text_color(theme.warning);
                            }
                            ui.spacer();
                            if ui
                                .button("Edit")
                                .icon(IconName::Diagram)
                                .small()
                                .outline()
                                .tooltip("Edit this chain in the patchbay")
                                .aria_label(format!("Edit {} chain", u.label))
                                .clicked()
                            {
                                acts.push(PluginAct::Open {
                                    target: u.target.clone(),
                                    slot: u.slot,
                                });
                            }
                        });
                });
            }
        });
    });
}

/// Value formatted for display with its unit, if any.
pub(crate) fn format_param_value(p: &DspPluginParamInfo, v: f32) -> String {
    if p.is_toggle {
        return if v > f32::midpoint(p.min, p.max) {
            "On"
        } else {
            "Off"
        }
        .to_owned();
    }
    // One precision per parameter, picked from its span, so readouts don't jitter in width.
    let span = (p.max - p.min).abs();
    let num = if p.is_stepped || span >= 100.0 {
        format!("{v:.0}")
    } else if span >= 10.0 {
        format!("{v:.1}")
    } else {
        format!("{v:.2}")
    };
    match p.unit.as_deref().filter(|u| !u.is_empty()) {
        Some(unit) => format!("{num} {unit}"),
        None => num,
    }
}

fn param_kind(p: &DspPluginParamInfo) -> &'static str {
    if p.is_toggle {
        "Toggle"
    } else if p.is_stepped {
        "Stepped"
    } else {
        "Continuous"
    }
}

fn render_params(
    params: Option<&Fetch<Vec<DspPluginParamInfo>>>,
    theme: &Theme,
    acts: &mut Vec<PluginAct>,
    key: &PluginKey,
    ui: &mut Ui<'_>,
) {
    let count = params.and_then(Fetch::ready).map(Vec::len);
    ui.column().w_fill().gap(6).children(|ui| {
        section_header(theme, ui, "PARAMETERS", count);
        well(theme, ui, |ui| match params {
            None | Some(Fetch::Idle | Fetch::Loading) => {
                ui.row()
                    .w_fill()
                    .px(12)
                    .py(12)
                    .items_center()
                    .gap(8)
                    .children(|ui| {
                        ui.spinner().size(12);
                        ui.text("Reading parameters…")
                            .text_size(11)
                            .text_color(theme.muted_foreground);
                    });
            }
            Some(Fetch::Failed(err)) => {
                ui.row()
                    .w_fill()
                    .px(12)
                    .py(10)
                    .items_center()
                    .gap(8)
                    .children(|ui| {
                        ui.icon(IconName::Warning)
                            .size(13)
                            .text_color(theme.warning);
                        ui.text(err)
                            .text_size(11)
                            .truncate()
                            .text_color(theme.foreground);
                        ui.spacer();
                        if ui.button("Retry").small().ghost().clicked() {
                            acts.push(PluginAct::Command(UiCommand::FetchPluginParams(
                                key.clone(),
                            )));
                        }
                    });
            }
            Some(Fetch::Ready(list)) if list.is_empty() => {
                ui.row().w_fill().px(12).py(12).children(|ui| {
                    ui.text("This plugin exposes no automatable parameters.")
                        .text_size(11)
                        .text_color(theme.muted_foreground);
                });
            }
            Some(Fetch::Ready(list)) => {
                param_header(theme, ui);
                for (idx, p) in list.iter().enumerate() {
                    hline(theme, ui);
                    ui.key(("param", idx), |ui| param_line(theme, p, ui));
                }
            }
        });
    });
}

fn param_header(theme: &Theme, ui: &mut Ui<'_>) {
    ui.row()
        .w_fill()
        .h(28)
        .px(12)
        .items_center()
        .gap(COL_GAP)
        .children(|ui| {
            let head = |row: &mut Ui<'_>, w: Sizing, text: &str| {
                row.row()
                    .w(w)
                    .min_w(0)
                    .children(|cell| caption(theme, cell, text));
            };
            head(ui, Sizing::FILL, "NAME");
            head(ui, COL_RANGE.into(), "RANGE");
            head(ui, COL_DEFAULT.into(), "DEFAULT");
            head(ui, COL_BAR.into(), "");
            head(ui, COL_KIND.into(), "TYPE");
        });
}

fn param_line(theme: &Theme, p: &DspPluginParamInfo, ui: &mut Ui<'_>) {
    ui.row()
        .w_fill()
        .h(30)
        .px(12)
        .items_center()
        .gap(COL_GAP)
        .children(|ui| {
            ui.column().w_fill().min_w(0).children(|ui| {
                ui.text(&p.name)
                    .text_size(12)
                    .truncate()
                    .text_color(theme.foreground)
                    .tooltip(format!("ID {}", p.id));
            });
            ui.row().w(COL_RANGE).min_w(0).children(|ui| {
                let range = if p.is_toggle {
                    "Off / On".to_owned()
                } else {
                    format!(
                        "{} … {}",
                        format_param_value(p, p.min),
                        format_param_value(p, p.max)
                    )
                };
                ui.text(range)
                    .mono()
                    .text_size(11)
                    .truncate()
                    .text_color(theme.muted_foreground);
            });
            ui.row().w(COL_DEFAULT).min_w(0).children(|ui| {
                ui.text(format_param_value(p, p.default))
                    .mono()
                    .text_size(11)
                    .truncate()
                    .text_color(theme.foreground);
            });
            ui.row().w(COL_BAR).children(|ui| default_bar(theme, p, ui));
            ui.row().w(COL_KIND).children(|ui| {
                ui.text(param_kind(p))
                    .text_size(11)
                    .text_color(theme.muted_foreground);
            });
        });
}

/// Normalised position of `v` within a parameter's range.
pub(crate) fn param_norm(p: &DspPluginParamInfo, v: f32) -> f32 {
    let span = p.max - p.min;
    if !v.is_finite() || span.abs() < f32::EPSILON || !span.is_finite() {
        0.0
    } else {
        ((v - p.min) / span).clamp(0.0, 1.0)
    }
}

/// A thin track marking where the default sits in the range.
fn default_bar(theme: &Theme, param: &DspPluginParamInfo, ui: &mut Ui<'_>) {
    let pos = param_norm(param, param.default);
    let track = theme.muted;
    let fill = theme.accent.alpha(0.55);
    let mark = theme.accent;
    ui.canvas(Sizing::FILL, 10)
        .aria_role(Role::Meter)
        .aria_label(format!("{} default", param.name))
        .aria_value(format!("{:.0} %", pos * 100.0))
        .paint(|painter| {
            let (width, height) = painter.size();
            let track_y = (height - 4.0) / 2.0;
            painter.rounded(Rect::new(0.0, track_y, width, 4.0), 2.0, track);
            painter.rounded(
                Rect::new(0.0, track_y, (width * pos).max(4.0), 4.0),
                2.0,
                fill,
            );
            let mark_x = (width * pos - 1.5).min(width - 3.0).max(0.0);
            painter.rounded(Rect::new(mark_x, 0.0, 3.0, height), 1.5, mark);
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn param(min: f32, max: f32, unit: Option<&str>) -> DspPluginParamInfo {
        DspPluginParamInfo {
            id: "p".to_owned(),
            name: "P".to_owned(),
            min,
            max,
            default: min,
            current: min,
            is_toggle: false,
            is_stepped: false,
            unit: unit.map(str::to_owned),
        }
    }

    #[test]
    fn param_values_format_with_units_and_precision() {
        let p = param(-60.0, 0.0, Some("dB"));
        assert_eq!(format_param_value(&p, -12.5), "-12.5 dB");
        assert_eq!(
            format_param_value(&param(0.1, 10.0, Some("s")), 0.6),
            "0.60 s"
        );
        let hz = param(20.0, 20_000.0, Some("Hz"));
        assert_eq!(format_param_value(&hz, 1_250.0), "1250 Hz");
        let mut toggle = param(0.0, 1.0, None);
        toggle.is_toggle = true;
        assert_eq!(format_param_value(&toggle, 1.0), "On");
        assert_eq!(format_param_value(&toggle, 0.0), "Off");
    }

    #[test]
    fn param_norm_clamps_and_survives_empty_ranges() {
        let p = param(-60.0, 0.0, None);
        assert!((param_norm(&p, -30.0) - 0.5).abs() < 1e-6);
        assert!(param_norm(&p, 10.0) <= 1.0);
        assert!(param_norm(&param(1.0, 1.0, None), 1.0).abs() < 1e-6);
    }
}
