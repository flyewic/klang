//! Settings view: profiles, theme & density selectors, and daemon status.

use cpui::{Theme, Ui};
use klang_protocol::ProfileSummary;

use crate::state::{StripDensity, UiCommand, UiState};
use crate::theme::ThemeMode;
use crate::widgets::{PillTone, pill};

/// Renders the Settings view.
pub(crate) fn view_settings(state: &mut UiState, ui: &mut Ui<'_>) {
    let theme = ui.theme();
    let mut commands = Vec::new();
    let mut new_theme: Option<ThemeMode> = None;
    let mut new_density: Option<StripDensity> = None;

    ui.column()
        .fill()
        .p(16)
        .gap(16)
        .bg(theme.background)
        .children(|ui| {
            ui.text("Settings")
                .text_size(15)
                .text_color(theme.foreground);

            ui.scroll().w_fill().h_fill().gap(14).children(|ui| {
                render_appearance_card(
                    state.theme_mode,
                    state.density,
                    &theme,
                    &mut new_theme,
                    &mut new_density,
                    ui,
                );
                render_profiles_card(
                    &state.profiles,
                    state.active_profile.as_deref(),
                    &theme,
                    &mut commands,
                    ui,
                );
                render_history_card(&state.history, &theme, &mut commands, ui);
                render_daemon_card(state, &theme, ui);
            });
        });

    if let Some(mode) = new_theme {
        state.theme_mode = mode;
    }
    if let Some(density) = new_density {
        state.density = density;
    }
    for cmd in commands {
        state.push_command(cmd);
    }
}

fn render_appearance_card(
    current_theme: ThemeMode,
    current_density: StripDensity,
    theme: &Theme,
    new_theme: &mut Option<ThemeMode>,
    new_density: &mut Option<StripDensity>,
    ui: &mut Ui<'_>,
) {
    ui.column()
        .w_fill()
        .p(12)
        .gap(8)
        .bg(theme.surface)
        .rounded(6)
        .border(1, theme.border)
        .children(|ui| {
            ui.text("APPEARANCE")
                .text_size(10)
                .text_color(theme.muted_foreground);

            ui.row().gap(8).children(|ui| {
                ui.text("Theme")
                    .text_size(11)
                    .text_color(theme.secondary_foreground);
                for mode in [
                    ThemeMode::DarkDiscord,
                    ThemeMode::SlateDark,
                    ThemeMode::SlateLight,
                ] {
                    let tone = if current_theme == mode {
                        PillTone::Accent
                    } else {
                        PillTone::Neutral
                    };
                    if pill(ui, mode.label(), mode.label(), tone, 108) {
                        *new_theme = Some(mode);
                    }
                }
            });

            ui.row().gap(8).children(|ui| {
                ui.text("Density")
                    .text_size(11)
                    .text_color(theme.secondary_foreground);
                for density in [
                    StripDensity::Compact,
                    StripDensity::Standard,
                    StripDensity::Broadcast,
                ] {
                    let tone = if current_density == density {
                        PillTone::Accent
                    } else {
                        PillTone::Neutral
                    };
                    if pill(ui, density.label(), density.label(), tone, 96) {
                        *new_density = Some(density);
                    }
                }
            });
        });
}

fn render_profiles_card(
    profiles: &[ProfileSummary],
    active_profile: Option<&str>,
    theme: &Theme,
    commands: &mut Vec<UiCommand>,
    ui: &mut Ui<'_>,
) {
    ui.column()
        .w_fill()
        .p(12)
        .gap(8)
        .bg(theme.surface)
        .rounded(6)
        .border(1, theme.border)
        .children(|ui| {
            ui.text("PROFILES")
                .text_size(10)
                .text_color(theme.muted_foreground);
            if profiles.is_empty() {
                ui.text("No saved profiles yet.")
                    .text_size(11)
                    .text_color(theme.muted_foreground);
            }
            for profile in profiles {
                let name = &profile.name;
                let is_active = profile.active || active_profile == Some(name.as_str());
                ui.row().w_fill().gap(8).children(|ui| {
                    ui.text(name).text_size(12).text_color(theme.foreground);
                    if is_active {
                        ui.text("· Active").text_size(11).text_color(theme.success);
                    }
                    ui.spacer();
                    if !is_active
                        && pill(
                            ui,
                            "Load",
                            &format!("Load profile {name}"),
                            PillTone::Neutral,
                            56,
                        )
                    {
                        commands.push(UiCommand::LoadProfile { name: name.clone() });
                    }
                    if pill(
                        ui,
                        "Save",
                        &format!("Save profile {name}"),
                        PillTone::Neutral,
                        52,
                    ) {
                        commands.push(UiCommand::SaveProfile { name: name.clone() });
                    }
                });
            }
        });
}

fn render_history_card(
    history: &[klang_protocol::HistoryEntry],
    theme: &Theme,
    commands: &mut Vec<UiCommand>,
    ui: &mut Ui<'_>,
) {
    ui.column()
        .w_fill()
        .p(12)
        .gap(6)
        .bg(theme.surface)
        .rounded(6)
        .border(1, theme.border)
        .children(|ui| {
            ui.row().w_fill().gap(8).children(|ui| {
                ui.text("RECENT HISTORY")
                    .text_size(10)
                    .text_color(theme.muted_foreground);
                ui.spacer();
                if !history.is_empty()
                    && pill(ui, "Undo", "Undo last transaction", PillTone::Neutral, 54)
                {
                    commands.push(UiCommand::Undo);
                }
            });
            if history.is_empty() {
                ui.text("No recorded transactions yet.")
                    .text_size(11)
                    .text_color(theme.muted_foreground);
            } else {
                for entry in history.iter().rev().take(8) {
                    ui.text(format!(
                        "rev {} · {:?} · {}",
                        entry.revision.0, entry.source, entry.label
                    ))
                    .text_size(11)
                    .text_color(theme.secondary_foreground);
                }
            }
        });
}

fn render_daemon_card(state: &UiState, theme: &Theme, ui: &mut Ui<'_>) {
    let rate_text = if state.sample_rate_hz.is_multiple_of(1000) {
        format!("{} kHz", state.sample_rate_hz / 1000)
    } else {
        #[expect(
            clippy::as_conversions,
            clippy::cast_precision_loss,
            reason = "audio sample rate (<= 384_000) is exact in f32"
        )]
        let khz = (state.sample_rate_hz as f32) / 1000.0;
        format!("{khz:.1} kHz")
    };
    ui.column()
        .w_fill()
        .p(12)
        .gap(6)
        .bg(theme.surface)
        .rounded(6)
        .border(1, theme.border)
        .children(|ui| {
            ui.text("DAEMON")
                .text_size(10)
                .text_color(theme.muted_foreground);
            ui.text(format!(
                "klangd v{} · {rate_text} / {} frames · rev {}",
                state.daemon_version, state.quantum, state.revision.0
            ))
            .text_size(12)
            .text_color(theme.secondary_foreground);
        });
}
