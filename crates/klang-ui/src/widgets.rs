//! Custom-drawn console controls shared by the mixer, device rack, and effects drawer: tinted
//! pill toggles, vertical and horizontal gain faders, zoned level meters, and the dB scale.

use crate::theme::SignalPalette;
use cpui::accesskit::Role;
use cpui::{Color, Font, FontWeight, Key, Rect, Sizing, Theme, Ui};
use klang_protocol::{MeterRecord, NodeId};

use crate::state::RenameDraft;

/// Lowest fader gain; the bottom of the travel reads `−∞`.
pub(crate) const GAIN_MIN_DB: f32 = -60.0;
/// Highest fader gain.
pub(crate) const GAIN_MAX_DB: f32 = 12.0;

/// Padding inside a fader so the cap never clips at either end.
const FADER_PAD: f32 = 5.0;
/// Bottom of the meter scale.
const METER_FLOOR_DB: f32 = -60.0;
/// Top of the meter scale (headroom above 0 dBFS).
const METER_CEIL_DB: f32 = 6.0;
/// Fine-tuning multiplier when Shift is held during a fader drag.
const FINE_DRAG_SCALE: f32 = 0.15;

/// Lossless-enough `usize` to `f32` for UI indices and counts.
pub(crate) fn idx_f32(i: usize) -> f32 {
    f32::from(u16::try_from(i).unwrap_or(u16::MAX))
}

/// Fader position (0 = bottom, 1 = top) for `gain_db`: the top half is `−12…+12 dB` linear,
/// the bottom half `−60…−12 dB` on a 1.5 power curve, so unity sits at 75 %.
pub(crate) fn fader_pos(gain_db: f32) -> f32 {
    if !gain_db.is_finite() {
        return fader_pos(0.0);
    }
    let db = gain_db.clamp(GAIN_MIN_DB, GAIN_MAX_DB);
    if db >= -12.0 {
        0.5 + (db + 12.0) / 48.0
    } else {
        0.5 * ((db - GAIN_MIN_DB) / 48.0).max(0.0).powf(1.5)
    }
}

/// Inverse of [`fader_pos`], rounded to 0.1 dB.
pub(crate) fn fader_db(pos: f32) -> f32 {
    if !pos.is_finite() {
        return 0.0;
    }
    let pos = pos.clamp(0.0, 1.0);
    let db = if pos >= 0.5 {
        -12.0 + (pos - 0.5) * 48.0
    } else {
        GAIN_MIN_DB + 48.0 * (pos / 0.5).powf(1.0 / 1.5)
    };
    round_tenth(db)
}

/// Meter position (0 = bottom, 1 = top) for a level in dBFS.
pub(crate) fn meter_pos(db: f32) -> f32 {
    if !db.is_finite() {
        return 0.0;
    }
    ((db - METER_FLOOR_DB) / (METER_CEIL_DB - METER_FLOOR_DB)).clamp(0.0, 1.0)
}

/// Formats a gain for strip readouts: `+1.5`, `0.0`, `−6.0`, `−∞` at the floor.
pub(crate) fn format_gain(gain_db: f32) -> String {
    if gain_db <= GAIN_MIN_DB + 0.05 {
        "−∞".to_owned()
    } else if gain_db.abs() < 0.05 {
        "0.0".to_owned()
    } else if gain_db > 0.0 {
        format!("+{gain_db:.1}")
    } else {
        format!("−{:.1}", gain_db.abs())
    }
}

pub(crate) fn round_tenth(v: f32) -> f32 {
    (v * 10.0).round() / 10.0
}

fn fine_fader_pos(current_pos: f32, delta: f32, travel: f32) -> f32 {
    (current_pos + (delta / travel.max(1.0)) * FINE_DRAG_SCALE).clamp(0.0, 1.0)
}

/// Colour treatment of a [`pill`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PillTone {
    /// Off: `muted` fill, muted text.
    Neutral,
    /// On (route, FX open, selected band): accent tint.
    Accent,
    /// Mute on: danger tint.
    Danger,
    /// Solo on: warning tint.
    Warning,
}

/// Toggle state to tone: `true` (on) is `Accent`, `false` is `Neutral`.
impl From<bool> for PillTone {
    fn from(on: bool) -> Self {
        if on { Self::Accent } else { Self::Neutral }
    }
}

impl PillTone {
    fn colors(self, theme: &Theme) -> (Color, Color) {
        match self {
            Self::Neutral => (theme.muted, theme.muted_foreground),
            Self::Accent => (theme.accent.alpha(0.2), theme.accent),
            Self::Danger => (
                theme.danger.alpha(0.22),
                theme.danger.mix(theme.foreground, 0.25),
            ),
            Self::Warning => (theme.warning.alpha(0.16), theme.warning),
        }
    }
}

/// A tinted 22 px pill button; returns `true` when activated by click, Enter, or Space.
/// `aria` is the accessible name and the tone's on/off state is read by assistive technology.
pub(crate) fn pill(
    ui: &mut Ui<'_>,
    label: &str,
    aria: &str,
    tone: PillTone,
    width: impl Into<Sizing>,
) -> bool {
    let theme = ui.theme();
    let on = tone != PillTone::Neutral;
    let (bg, fg) = tone.colors(&theme);
    let hover_bg = bg.mix(theme.foreground, 0.06);
    let resp = ui
        .canvas(width, 22)
        .focusable()
        .keys(&[Key::Enter, Key::Space])
        .rounded(4)
        .aria_role(Role::Button)
        .aria_label(aria)
        .aria_value(if on { "on" } else { "off" })
        .paint(|p| {
            let (w, h) = p.size();
            let fill = if p.response().hovered() { hover_bg } else { bg };
            p.rounded(Rect::new(0.0, 0.0, w, h), 4.0, fill);
            let font = Font::ui(11.0).weight(FontWeight::MEDIUM);
            let text = fit_text(label, w - 4.0, |t| p.measure(font, t));
            let tw = p.measure(font, &text);
            p.text(
                font,
                (((w - tw) / 2.0).max(2.0), (h - 14.0) / 2.0),
                text,
                fg,
            );
        });
    // The label is a short code (`A1`) or truncated: the tooltip says what the pill does.
    ui.tooltip(&resp, aria);
    resp.clicked() || ui.key_pressed_on(&resp, Key::Enter) || ui.key_pressed_on(&resp, Key::Space)
}

/// A borderless bold text button that fills the available width and truncates its label with
/// an ellipsis (strip names); returns `true` when activated.
/// What happened to a [`label_button`] this frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct LabelClick {
    /// Clicked, or activated with Enter/Space.
    pub activated: bool,
    /// Double-clicked.
    pub double_clicked: bool,
}

pub(crate) fn label_button(ui: &mut Ui<'_>, label: &str, color: Color) -> LabelClick {
    let hover = ui.theme().muted;
    let resp = ui
        .canvas(Sizing::FILL, 22)
        .focusable()
        .keys(&[Key::Enter, Key::Space])
        .rounded(4)
        .aria_role(Role::Button)
        .aria_label(label)
        .paint(|p| {
            let (w, h) = p.size();
            if p.response().hovered() {
                p.rounded(Rect::new(0.0, 0.0, w, h), 4.0, hover);
            }
            let font = Font::ui(12.0).weight(FontWeight::SEMIBOLD);
            let text = fit_text(label, w - 6.0, |t| p.measure(font, t));
            p.text(font, (3.0, (h - 15.0) / 2.0), text, color);
        });
    LabelClick {
        activated: resp.clicked()
            || ui.key_pressed_on(&resp, Key::Enter)
            || ui.key_pressed_on(&resp, Key::Space),
        double_clicked: resp.double_clicked(),
    }
}

/// `text`, shortened with a trailing ellipsis until `measure` reports it fits in `max_w`.
pub(crate) fn fit_text(text: &str, max_w: f32, measure: impl Fn(&str) -> f32) -> String {
    if measure(text) <= max_w {
        return text.to_owned();
    }
    let mut chars: Vec<char> = text.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let mut candidate: String = chars.iter().collect();
        candidate.push('…');
        if measure(&candidate) <= max_w {
            return candidate;
        }
    }
    "…".to_owned()
}

#[derive(Default)]
struct FaderDrag {
    active: bool,
    last: f32,
    pos: f32,
}

/// Axis a [`gain_fader`] travels along.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Axis {
    /// Bottom to top (strip faders).
    Vertical,
    /// Left to right (device rack faders).
    Horizontal,
}

/// A gain fader filling the available length along `axis`. Returns the new gain when the user
/// drags (`Shift` for fine control), double-clicks (reset to 0 dB), or presses the arrow keys
/// (`Shift` for 0.2 dB) / Home / End. `fill` colours the travel below the cap, if any.
#[expect(clippy::too_many_lines, reason = "one painter plus one input handler")]
pub(crate) fn gain_fader(
    ui: &mut Ui<'_>,
    aria: &str,
    gain_db: f32,
    fill: Option<Color>,
    axis: Axis,
) -> Option<f32> {
    let theme = ui.theme();
    let pos = fader_pos(gain_db);
    let unity = fader_pos(0.0);
    let (width, height): (Sizing, Sizing) = match axis {
        Axis::Vertical => (28.0.into(), Sizing::FILL),
        Axis::Horizontal => (Sizing::FILL, 20.0.into()),
    };
    let resp = ui
        .canvas(width, height)
        .focusable()
        .keys(&[
            Key::Up,
            Key::Down,
            Key::Left,
            Key::Right,
            Key::Home,
            Key::End,
        ])
        .rounded(4)
        .aria_role(Role::Slider)
        .aria_label(aria)
        .aria_value(format!("{} dB", format_gain(gain_db)))
        .aria_range(
            f64::from(gain_db),
            f64::from(GAIN_MIN_DB),
            f64::from(GAIN_MAX_DB),
        )
        .paint(|p| {
            let (w, h) = p.size();
            let hot = p.response().hovered() || p.response().focused();
            let cap = if hot {
                theme.foreground
            } else {
                theme.foreground.mix(theme.muted_foreground, 0.25)
            };
            match axis {
                Axis::Vertical => {
                    let travel = (h - 2.0 * FADER_PAD).max(1.0);
                    let cx = w / 2.0;
                    let cap_y = FADER_PAD + (1.0 - pos) * travel;
                    p.rounded(
                        Rect::new(cx - 1.5, FADER_PAD, 3.0, travel),
                        1.5,
                        theme.muted,
                    );
                    if let Some(color) = fill {
                        p.rounded(
                            Rect::new(cx - 1.5, cap_y, 3.0, h - FADER_PAD - cap_y),
                            1.5,
                            color,
                        );
                    }
                    let notch_y = FADER_PAD + (1.0 - unity) * travel;
                    p.rect(
                        Rect::new(cx - 6.0, notch_y, 12.0, 1.0),
                        theme.muted_foreground.alpha(0.5),
                    );
                    p.rounded(
                        Rect::new(cx - 11.0, cap_y - 4.0, 22.0, 11.0),
                        3.0,
                        theme.background.alpha(0.55),
                    );
                    p.rounded(Rect::new(cx - 11.0, cap_y - 5.0, 22.0, 10.0), 3.0, cap);
                    p.rect(
                        Rect::new(cx - 6.0, cap_y - 0.5, 12.0, 1.0),
                        theme.background.alpha(0.5),
                    );
                }
                Axis::Horizontal => {
                    let travel = (w - 2.0 * FADER_PAD).max(1.0);
                    let cy = h / 2.0;
                    let cap_x = FADER_PAD + pos * travel;
                    p.rounded(
                        Rect::new(FADER_PAD, cy - 1.5, travel, 3.0),
                        1.5,
                        theme.muted,
                    );
                    if let Some(color) = fill {
                        p.rounded(
                            Rect::new(FADER_PAD, cy - 1.5, cap_x - FADER_PAD, 3.0),
                            1.5,
                            color,
                        );
                    }
                    let notch_x = FADER_PAD + unity * travel;
                    p.rect(
                        Rect::new(notch_x, cy - 5.0, 1.0, 10.0),
                        theme.muted_foreground.alpha(0.5),
                    );
                    p.rounded(
                        Rect::new(cap_x - 4.0, cy - 7.0, 9.0, 15.0),
                        3.0,
                        theme.background.alpha(0.55),
                    );
                    p.rounded(Rect::new(cap_x - 4.5, cy - 7.0, 9.0, 14.0), 3.0, cap);
                }
            }
        });

    let step = if ui.input().shift { 0.2 } else { 1.0 };
    if resp.double_clicked() || ui.key_pressed_on(&resp, Key::Home) {
        return Some(0.0);
    }
    if ui.key_pressed_on(&resp, Key::End) {
        return Some(GAIN_MIN_DB);
    }
    if ui.key_pressed_on(&resp, Key::Up) || ui.key_pressed_on(&resp, Key::Right) {
        return Some(round_tenth(
            (gain_db.max(GAIN_MIN_DB) + step).min(GAIN_MAX_DB),
        ));
    }
    if ui.key_pressed_on(&resp, Key::Down) || ui.key_pressed_on(&resp, Key::Left) {
        return Some(round_tenth((gain_db - step).max(GAIN_MIN_DB)));
    }
    let pointer = ui.input().pointer;
    let shift = ui.input().shift;
    let pressed = resp.pressed();
    let r = resp.rect();
    let next = ui.local_mut("fader_drag", FaderDrag::default, |drag| {
        let Some((px, py)) = pointer.filter(|_| pressed) else {
            drag.active = false;
            return None;
        };
        // Coordinate along the travel, growing towards higher gain.
        let (along, travel, start) = match axis {
            Axis::Vertical => (
                -py,
                (r.h - 2.0 * FADER_PAD).max(1.0),
                -(r.y + r.h - FADER_PAD),
            ),
            Axis::Horizontal => (px, (r.w - 2.0 * FADER_PAD).max(1.0), r.x + FADER_PAD),
        };
        if shift {
            if !drag.active {
                *drag = FaderDrag {
                    active: true,
                    last: along,
                    pos,
                };
                return None;
            }
            drag.pos = fine_fader_pos(drag.pos, along - drag.last, travel);
            drag.last = along;
            return Some(fader_db(drag.pos));
        }
        let new_pos = ((along - start) / travel).clamp(0.0, 1.0);
        *drag = FaderDrag {
            active: true,
            last: along,
            pos: new_pos,
        };
        Some(fader_db(new_pos))
    });
    next.filter(|&v| (v - gain_db).abs() >= 0.05)
}

/// Whether a [`stereo_meter`] draws the inline gain-reduction bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GainReduction {
    /// Level bars only.
    Hidden,
    /// Level bars plus the amber gain-reduction bar (Broadcast density).
    Shown,
}

fn silent(node_id: NodeId) -> MeterRecord {
    MeterRecord {
        node_id,
        peak_l_db: METER_FLOOR_DB,
        peak_r_db: METER_FLOOR_DB,
        rms_l_db: METER_FLOOR_DB,
        rms_r_db: METER_FLOOR_DB,
        gr_db: 0.0,
    }
}

/// Paints one zoned meter bar from `lo` to `level` (both `0..1`) along `len`, using
/// `rect(start, len)` to place segments on the bar's axis.
fn paint_zones(
    p: &mut cpui::Painter<'_>,
    signal: &SignalPalette,
    level: f32,
    mut rect: impl FnMut(f32, f32) -> Rect,
) {
    let zones = [
        (METER_FLOOR_DB, -12.0, signal.meter_low),
        (-12.0, -3.0, signal.meter_mid),
        (-3.0, METER_CEIL_DB, signal.meter_high),
    ];
    for (lo, hi, color) in zones {
        let bottom = meter_pos(lo);
        let top = meter_pos(hi).min(level);
        if top > bottom {
            p.rect(rect(bottom, top - bottom), color);
        }
    }
}

/// Two 4 px vertical meter bars with fixed green / yellow / red zones, a 1 px peak tick, and
/// (with `gr`) a top-down amber gain-reduction bar.
pub(crate) fn stereo_meter(
    ui: &mut Ui<'_>,
    signal: &SignalPalette,
    aria: &str,
    meter: Option<MeterRecord>,
    gr: GainReduction,
) {
    let show_gr = gr == GainReduction::Shown;
    let theme = ui.theme();
    let width = if show_gr { 16.0 } else { 10.0 };
    let m = meter.unwrap_or_else(|| silent(NodeId(0)));
    ui.canvas(width, Sizing::FILL)
        .aria_role(Role::Meter)
        .aria_label(aria)
        .aria_value(format!("{:.1} dB", m.peak_l_db.max(m.peak_r_db)))
        .paint(|p| {
            let (_, h) = p.size();
            for (x, rms, peak) in [
                (0.0, m.rms_l_db, m.peak_l_db),
                (6.0, m.rms_r_db, m.peak_r_db),
            ] {
                p.rounded(Rect::new(x, 0.0, 4.0, h), 2.0, theme.muted);
                paint_zones(p, signal, meter_pos(rms), |start, len| {
                    Rect::new(x, (1.0 - start - len) * h, 4.0, len * h)
                });
                if peak > METER_FLOOR_DB + 0.5 {
                    let peak_y = (1.0 - meter_pos(peak)) * h;
                    p.rect(Rect::new(x, peak_y, 4.0, 1.0), theme.foreground.alpha(0.8));
                }
            }
            if show_gr {
                let gr_val = if m.gr_db.is_finite() { m.gr_db } else { 0.0 };
                let gr_norm = (gr_val.abs() / 24.0).clamp(0.0, 1.0);
                p.rounded(Rect::new(13.0, 0.0, 3.0, h), 1.5, theme.muted);
                if gr_norm > 0.0 {
                    p.rect(
                        Rect::new(13.0, 0.0, 3.0, gr_norm * h),
                        signal.gain_reduction,
                    );
                }
            }
        });
}

/// Two 3 px horizontal meter bars (device rack) with the same zones as [`stereo_meter`].
pub(crate) fn h_meter(
    ui: &mut Ui<'_>,
    signal: &SignalPalette,
    aria: &str,
    meter: Option<MeterRecord>,
) {
    let theme = ui.theme();
    let m = meter.unwrap_or_else(|| silent(NodeId(0)));
    ui.canvas(Sizing::FILL, 8)
        .aria_role(Role::Meter)
        .aria_label(aria)
        .aria_value(format!("{:.1} dB", m.peak_l_db.max(m.peak_r_db)))
        .paint(|p| {
            let (w, _) = p.size();
            let inner = (w - 2.0 * FADER_PAD).max(1.0);
            for (y, rms, peak) in [
                (0.0, m.rms_l_db, m.peak_l_db),
                (5.0, m.rms_r_db, m.peak_r_db),
            ] {
                p.rounded(Rect::new(FADER_PAD, y, inner, 3.0), 1.5, theme.muted);
                paint_zones(p, signal, meter_pos(rms), |start, len| {
                    Rect::new(FADER_PAD + start * inner, y, len * inner, 3.0)
                });
                if peak > METER_FLOOR_DB + 0.5 {
                    let px = FADER_PAD + meter_pos(peak) * inner;
                    p.rect(Rect::new(px, y, 1.0, 3.0), theme.foreground.alpha(0.8));
                }
            }
        });
}

/// Mono dB labels (`0, −12, −24, −48`) aligned to [`stereo_meter`]'s scale.
pub(crate) fn db_scale(ui: &mut Ui<'_>) {
    let theme = ui.theme();
    ui.canvas(20, Sizing::FILL).paint(|p| {
        let (w, h) = p.size();
        let font = Font::mono(9.0);
        for (db, label) in [(0.0, "0"), (-12.0, "−12"), (-24.0, "−24"), (-48.0, "−48")] {
            let y = ((1.0 - meter_pos(db)) * h - 6.0).clamp(0.0, (h - 12.0).max(0.0));
            let tw = p.measure(font, label);
            p.text(
                font,
                (w - tw - 2.0, y),
                label,
                theme.muted_foreground.alpha(0.7),
            );
        }
    });
}

/// Subtle rounded panel used for grouped controls and detail sections.
pub(crate) fn well(theme: &Theme, ui: &mut Ui<'_>, body: impl FnOnce(&mut Ui<'_>)) {
    ui.column()
        .w_fill()
        .bg(theme.background.mix(theme.foreground, 0.03))
        .border(1, theme.border)
        .rounded(8)
        .children(body);
}

/// Result of one frame of [`inline_rename_editor`].
pub(crate) enum RenameEvent {
    /// Escape was pressed while focused.
    Cancel,
    /// Still editing; sync the draft text.
    Editing(String),
    /// Enter was pressed or focus left; sync the draft and commit.
    Commit(String),
}

/// Inline single-line rename field: Enter or focus loss commits, Esc cancels.
pub(crate) fn inline_rename_editor(
    ui: &mut Ui<'_>,
    rename: &RenameDraft,
    aria_label: &str,
    placeholder: Option<&str>,
) -> RenameEvent {
    let mut draft = rename.draft.clone();
    let mut input = ui
        .text_input(&mut draft)
        .small()
        .w_fill()
        .autofocus()
        .max_length(48)
        .aria_label(aria_label);
    if let Some(placeholder) = placeholder {
        input = input.placeholder(placeholder);
    }
    let resp = input.response();
    if resp.focused() && ui.key_pressed(Key::Escape) {
        return RenameEvent::Cancel;
    }
    if resp.submitted() || resp.lost_focus() {
        RenameEvent::Commit(draft)
    } else {
        RenameEvent::Editing(draft)
    }
}

/// Small uppercase section caption.
pub(crate) fn caption(theme: &Theme, ui: &mut Ui<'_>, text: &str) {
    ui.text(text)
        .text_size(10)
        .font_semibold()
        .text_color(theme.muted_foreground.alpha(0.85));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fader_taper_places_unity_at_three_quarters_and_round_trips() {
        assert!((fader_pos(0.0) - 0.75).abs() < 1e-6);
        assert!((fader_pos(GAIN_MAX_DB) - 1.0).abs() < 1e-6);
        assert!(fader_pos(GAIN_MIN_DB).abs() < 1e-6);
        for db in [-48.0_f32, -24.0, -12.0, -6.0, -1.5, 0.0, 3.0, 12.0] {
            assert!((fader_db(fader_pos(db)) - db).abs() < 0.11, "{db}");
        }
        assert!(fader_pos(f32::NAN).is_finite());
        assert_eq!(fader_db(f32::NAN), 0.0);
    }

    #[test]
    fn fader_taper_is_monotonic() {
        let mut last = -1.0_f32;
        for i in 0_u8..=72 {
            let pos = fader_pos(GAIN_MIN_DB + f32::from(i));
            assert!(pos > last);
            last = pos;
        }
    }

    #[test]
    fn gain_readout_uses_typographic_minus_and_infinity() {
        assert_eq!(format_gain(-60.0), "−∞");
        assert_eq!(format_gain(0.0), "0.0");
        assert_eq!(format_gain(2.84), "+2.8");
        assert_eq!(format_gain(-6.0), "−6.0");
    }

    #[test]
    fn fit_text_truncates_with_ellipsis() {
        let measure = |t: &str| idx_f32(t.chars().count()) * 7.0;
        assert_eq!(fit_text("Mic", 100.0, measure), "Mic");
        assert_eq!(fit_text("Headphones", 40.0, measure), "Head…");
    }

    #[test]
    fn meter_scale_clamps_and_handles_nan() {
        assert!(meter_pos(-90.0).abs() < 1e-6);
        assert!((meter_pos(12.0) - 1.0).abs() < 1e-6);
        assert!(meter_pos(-12.0) > meter_pos(-24.0));
        assert_eq!(meter_pos(f32::NAN), 0.0);
    }

    #[test]
    fn shift_drag_fine_tunes_fader_position() {
        let start = fader_pos(0.0);
        let fine = fine_fader_pos(start, 20.0, 200.0);
        assert!((fine - (start + 0.1 * FINE_DRAG_SCALE)).abs() < 1e-6);
        assert!(fine_fader_pos(0.99, 200.0, 200.0) <= 1.0);
        assert!(fine_fader_pos(0.01, -200.0, 200.0) >= 0.0);
    }
}
