//! Floating channel app picker (`cpui::FloatingPanel`): lets the user assign active streams,
//! toggle rules for installed desktop apps, or build custom glob / `media.role` rules for one
//! virtual channel without leaving the Mixer.

use std::collections::HashSet;

use cpui::{IconName, Theme, Ui};
use klang_protocol::{AppStreamInfo, RoutingRule, RuleMatchField, StreamDirection};

use crate::floating::floating_pane;
use crate::routing::{
    COMMON_MEDIA_ROLES, InstalledApp, count_matching_apps, find_exact_rule, match_field_chip,
    match_field_label, rule_spec_for_app,
};
use crate::state::{UiCommand, UiState};
use crate::widgets::caption;

/// Maximum installed desktop apps listed at once before asking the user to narrow the search.
const MAX_VISIBLE_INSTALLED: usize = 40;

/// Renders the floating channel app picker when `state.channel_picker.target` is open.
#[expect(
    clippy::too_many_lines,
    reason = "single floating panel coordinating search, channel rules, active/installed checklists, and custom rule footer"
)]
pub(crate) fn render_channel_picker(state: &mut UiState, root_ui: &mut Ui<'_>) {
    let Some(target_id) = state.channel_picker.target().map(str::to_owned) else {
        state.channel_picker.text_focused = false;
        return;
    };
    let Some(channel_label) = state
        .virtual_nodes
        .iter()
        .find(|v| v.id == target_id)
        .map(|v| v.label.clone())
    else {
        state.channel_picker.close();
        state.channel_picker.text_focused = false;
        return;
    };

    let theme = root_ui.theme();
    let geom = state.channel_picker.pane.snapshot();
    let mut search = state.channel_picker.search.clone();
    let mut custom_open = state.channel_picker.custom_open;
    let mut custom_field = state.channel_picker.custom_field;
    let mut custom_pattern = state.channel_picker.custom_pattern.clone();
    let mut text_focused = false;
    let mut commands: Vec<UiCommand> = Vec::new();

    let title = format!("Apps · {channel_label}");
    let outcome = floating_pane(root_ui, "channel_app_picker", &title, geom, |ui| {
        // Search & quick-add bar.
        let search_resp = ui
            .text_input(&mut search)
            .placeholder("Filter apps or type a binary / pattern…")
            .w_fill()
            .small()
            .response();
        text_focused |= search_resp.focused();

        let query = search.trim().to_owned();
        if !query.is_empty() {
            let quick_field = if query.contains(' ') {
                RuleMatchField::AppName
            } else {
                RuleMatchField::Binary
            };
            let already = find_exact_rule(&state.rules, &target_id, quick_field, &query).is_some();
            if !already {
                let add_now = search_resp.submitted()
                    || ui
                        .button(format!(
                            "Add {} rule matching \"{query}\"",
                            match_field_chip(quick_field)
                        ))
                        .icon(IconName::Plus)
                        .outline()
                        .small()
                        .w_fill()
                        .clicked();
                if add_now {
                    commands.push(UiCommand::AddRule {
                        match_field: quick_field,
                        pattern: query.clone(),
                        target: target_id.clone(),
                    });
                    search.clear();
                }
            }
        }

        // Rules currently targeting this channel.
        let channel_rules: Vec<&RoutingRule> = state
            .rules
            .iter()
            .filter(|r| r.target == target_id)
            .collect();
        if !channel_rules.is_empty() {
            render_channel_rules(&channel_rules, &theme, &mut commands, ui);
        }

        // Active audio streams.
        let active_apps: Vec<&AppStreamInfo> = state
            .apps
            .iter()
            .filter(|a| a.direction == StreamDirection::StreamOut)
            .filter(|a| matches_query(&query, &a.app_name, a.binary.as_deref()))
            .collect();
        render_active_section(state, &target_id, &active_apps, &theme, &mut commands, ui);

        // Installed desktop apps (excluding binaries already shown in Active now).
        let active_bins: HashSet<String> = active_apps
            .iter()
            .filter_map(|a| a.binary.as_deref())
            .map(str::to_ascii_lowercase)
            .collect();
        let matching_installed: Vec<&InstalledApp> = state
            .installed_apps
            .iter()
            .filter(|app| !active_bins.contains(&app.binary.to_ascii_lowercase()))
            .filter(|app| matches_query(&query, &app.name, Some(&app.binary)))
            .collect();
        if !matching_installed.is_empty() || !state.installed_apps.is_empty() {
            render_installed_section(
                state,
                &target_id,
                &matching_installed,
                &query,
                &theme,
                &mut commands,
                ui,
            );
        }

        // Collapsible custom rule builder (globs and media.role).
        ui.separator();
        render_custom_rule_footer(
            state,
            &target_id,
            &mut custom_open,
            &mut custom_field,
            &mut custom_pattern,
            &mut text_focused,
            &theme,
            &mut commands,
            ui,
        );
    });

    state.channel_picker.pane.apply(outcome);
    state.channel_picker.search = search;
    state.channel_picker.custom_open = custom_open;
    state.channel_picker.custom_field = custom_field;
    state.channel_picker.custom_pattern = custom_pattern;
    state.channel_picker.text_focused = if outcome.closed { false } else { text_focused };

    for cmd in commands {
        state.push_command(cmd);
    }
}

fn render_channel_rules(
    rules: &[&RoutingRule],
    theme: &Theme,
    commands: &mut Vec<UiCommand>,
    ui: &mut Ui<'_>,
) {
    ui.column().w_fill().gap(4).children(|ui| {
        caption(
            theme,
            ui,
            &format!("RULES ON THIS CHANNEL ({})", rules.len()),
        );
        for rule in rules {
            ui.key(("chan_rule", &rule.id), |ui| {
                ui.row()
                    .w_fill()
                    .px(8)
                    .py(4)
                    .gap(6)
                    .items_center()
                    .bg(theme.muted.alpha(0.35))
                    .rounded(5)
                    .children(|ui| {
                        ui.badge(match_field_chip(rule.match_field));
                        ui.text(&rule.pattern)
                            .mono()
                            .text_size(11)
                            .text_color(theme.foreground)
                            .truncate();
                        ui.spacer();
                        if ui
                            .button(format!("Remove rule {}", rule.pattern))
                            .icon(IconName::Close)
                            .ghost()
                            .small()
                            .icon_only()
                            .tooltip("Remove this auto-routing rule")
                            .clicked()
                        {
                            commands.push(UiCommand::RemoveRule {
                                id: rule.id.clone(),
                            });
                        }
                    });
            });
        }
    });
}

fn render_active_section(
    state: &UiState,
    target_id: &str,
    active_apps: &[&AppStreamInfo],
    theme: &Theme,
    commands: &mut Vec<UiCommand>,
    ui: &mut Ui<'_>,
) {
    ui.column().w_fill().gap(4).children(|ui| {
        caption(theme, ui, "ACTIVE NOW");
        if active_apps.is_empty() {
            ui.text("No matching active playback streams.")
                .text_size(11)
                .muted();
            return;
        }
        for app in active_apps {
            let (field, pattern) = rule_spec_for_app(app);
            let existing = find_exact_rule(&state.rules, target_id, field, &pattern);
            let on_this_channel = app.target_virtual_id.as_deref() == Some(target_id);
            let mut checked = existing.is_some();
            let was_checked = checked;

            let other_label = app
                .target_virtual_id
                .as_deref()
                .filter(|id| *id != target_id)
                .map(|id| {
                    state
                        .virtual_nodes
                        .iter()
                        .find(|v| v.id == id)
                        .map_or(id, |v| v.label.as_str())
                });

            ui.key(("active_app", app.node_id.0), |ui| {
                ui.row()
                    .w_fill()
                    .px(6)
                    .py(3)
                    .gap(6)
                    .items_center()
                    .children(|ui| {
                        drop(ui.checkbox(&mut checked, &app.app_name));
                        if let Some(bin) = app.binary.as_deref()
                            && !bin.eq_ignore_ascii_case(&app.app_name)
                        {
                            ui.text(bin)
                                .mono()
                                .text_size(10)
                                .text_color(theme.muted_foreground)
                                .truncate();
                        }
                        ui.spacer();
                        if on_this_channel {
                            ui.badge("playing here");
                        } else if let Some(other) = other_label {
                            ui.badge(format!("on {other}"));
                        }
                    });
            });

            if checked != was_checked {
                if checked {
                    if !on_this_channel {
                        commands.push(UiCommand::AssignApp {
                            app_node: app.node_id,
                            target: target_id.to_owned(),
                        });
                    }
                    if existing.is_none() {
                        commands.push(UiCommand::AddRule {
                            match_field: field,
                            pattern,
                            target: target_id.to_owned(),
                        });
                    }
                } else if let Some(rule) = existing {
                    commands.push(UiCommand::RemoveRule {
                        id: rule.id.clone(),
                    });
                }
            }
        }
    });
}

fn render_installed_section(
    state: &UiState,
    target_id: &str,
    apps: &[&InstalledApp],
    query: &str,
    theme: &Theme,
    commands: &mut Vec<UiCommand>,
    ui: &mut Ui<'_>,
) {
    ui.column().w_fill().gap(4).children(|ui| {
        caption(theme, ui, "INSTALLED APPS");
        if apps.is_empty() {
            let msg = if query.is_empty() {
                "No additional desktop apps found."
            } else {
                "No installed apps match that filter."
            };
            ui.text(msg).text_size(11).muted();
            return;
        }
        let shown = apps.len().min(MAX_VISIBLE_INSTALLED);
        for app in apps.iter().take(shown) {
            let existing =
                find_exact_rule(&state.rules, target_id, RuleMatchField::Binary, &app.binary);
            let mut checked = existing.is_some();
            let was_checked = checked;

            ui.key(("inst_app", &app.binary), |ui| {
                ui.row()
                    .w_fill()
                    .px(6)
                    .py(3)
                    .gap(6)
                    .items_center()
                    .children(|ui| {
                        drop(ui.checkbox(&mut checked, &app.name));
                        ui.spacer();
                        ui.text(&app.binary)
                            .mono()
                            .text_size(10)
                            .text_color(theme.muted_foreground)
                            .truncate();
                    });
            });

            if checked != was_checked {
                if checked {
                    commands.push(UiCommand::AddRule {
                        match_field: RuleMatchField::Binary,
                        pattern: app.binary.clone(),
                        target: target_id.to_owned(),
                    });
                } else if let Some(rule) = existing {
                    commands.push(UiCommand::RemoveRule {
                        id: rule.id.clone(),
                    });
                }
            }
        }
        if apps.len() > shown {
            ui.text(format!(
                "Showing {shown} of {} apps. Type above to narrow the list.",
                apps.len()
            ))
            .text_size(10)
            .muted();
        }
    });
}

#[expect(
    clippy::too_many_arguments,
    reason = "custom rule builder mutates panel draft fields and emits commands"
)]
fn render_custom_rule_footer(
    state: &UiState,
    target_id: &str,
    custom_open: &mut bool,
    custom_field: &mut RuleMatchField,
    custom_pattern: &mut String,
    text_focused: &mut bool,
    theme: &Theme,
    commands: &mut Vec<UiCommand>,
    ui: &mut Ui<'_>,
) {
    let icon = if *custom_open {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    };
    if ui
        .button("Custom rule")
        .icon(icon)
        .ghost()
        .small()
        .clicked()
    {
        *custom_open = !*custom_open;
    }
    if !*custom_open {
        return;
    }

    ui.column().w_fill().gap(6).children(|ui| {
        ui.row().w_fill().gap(4).children(|ui| {
            for field in [
                RuleMatchField::Binary,
                RuleMatchField::AppName,
                RuleMatchField::MediaRole,
            ] {
                let selected = *custom_field == field;
                let btn = ui.button(match_field_label(field)).small();
                let clicked = if selected {
                    btn.primary().clicked()
                } else {
                    btn.ghost().clicked()
                };
                if clicked {
                    *custom_field = field;
                }
            }
        });

        if *custom_field == RuleMatchField::MediaRole {
            ui.row().w_fill().gap(4).flex_wrap().children(|ui| {
                for role in COMMON_MEDIA_ROLES {
                    if ui.button(*role).outline().small().clicked() {
                        (*role).clone_into(custom_pattern);
                    }
                }
            });
        }

        let placeholder = match *custom_field {
            RuleMatchField::Binary => "e.g. *firefox* or wine*",
            RuleMatchField::AppName => "e.g. Discord",
            RuleMatchField::MediaRole => "e.g. Game or Communication",
        };
        let input = ui
            .text_input(custom_pattern)
            .placeholder(placeholder)
            .w_fill()
            .small()
            .response();
        *text_focused |= input.focused();

        let trimmed = custom_pattern.trim().to_owned();
        let duplicate = !trimmed.is_empty()
            && find_exact_rule(&state.rules, target_id, *custom_field, &trimmed).is_some();

        ui.row().w_fill().items_center().gap(6).children(|ui| {
            if !trimmed.is_empty() {
                let count = count_matching_apps(&state.apps, *custom_field, &trimmed);
                let label = if duplicate {
                    "Rule already exists on this channel".to_owned()
                } else if count == 1 {
                    "Matches 1 active stream".to_owned()
                } else {
                    format!("Matches {count} active streams")
                };
                ui.text(label)
                    .text_size(10)
                    .text_color(theme.muted_foreground);
            }
            ui.spacer();
            let can_add = !trimmed.is_empty() && !duplicate;
            let submit = (input.submitted() && can_add)
                || ui
                    .button("Add rule")
                    .primary()
                    .small()
                    .disabled(!can_add)
                    .clicked();
            if submit {
                commands.push(UiCommand::AddRule {
                    match_field: *custom_field,
                    pattern: trimmed.clone(),
                    target: target_id.to_owned(),
                });
                custom_pattern.clear();
            }
        });
    });
}

fn matches_query(query: &str, name: &str, binary: Option<&str>) -> bool {
    if query.is_empty() {
        return true;
    }
    let q = query.to_ascii_lowercase();
    name.to_ascii_lowercase().contains(&q)
        || binary.is_some_and(|b| b.to_ascii_lowercase().contains(&q))
}
