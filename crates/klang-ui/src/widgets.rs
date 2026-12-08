//! Custom-drawn CPUI audio console controls: tinted pill toggles, vertical dB faders,
//! stereo zone meters, and combined EQ frequency-response + live FFT spectrum canvas.

use cpui::accesskit::Role;
use cpui::{Color, Font, Key, Rect, Sizing, Theme, Ui};
use klang_dsp::{BiquadCoeffs, BiquadKind};
use klang_protocol::{EqBand, EqFilterKind, MeterRecord};

/// Lowest fader gain in dB (bottom of travel reads `−∞`).
pub(crate) const GAIN_MIN_DB: f32 = -60.0;
/// Highest fader gain in dB.
pub(crate) const GAIN_MAX_DB: f32 = 12.0;

const FADER_PAD: f32 = 5.0;
const METER_FLOOR_DB: f32 = -60.0;
const METER_CEIL_DB: f32 = 6.0;

/// Fader position (`0.0` = bottom, `1.0` = top) for `gain_db` with unity at 75%.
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
    (db * 10.0).round() / 10.0
}

/// Meter position (`0.0` = bottom, `1.0` = top) for a level in dBFS.
pub(crate) fn meter_pos(db: f32) -> f32 {
    if !db.is_finite() {
        return 0.0;
    }
    ((db - METER_FLOOR_DB) / (METER_CEIL_DB - METER_FLOOR_DB)).clamp(0.0, 1.0)
}

/// Formats gain in dB for strip readouts (`+1.5`, `0.0`, `−6.0`, `−∞`).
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

/// Semantic color treatment for [`pill`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PillTone {
    /// Off / inactive.
    Neutral,
    /// Active accent tint.
    Accent,
    /// Mute / destructive tint.
    Danger,
    /// Solo / warning tint.
    Warning,
}

impl PillTone {
    fn colors(self, theme: &Theme) -> (Color, Color) {
        match self {
            Self::Neutral => (theme.muted, theme.secondary_foreground),
            Self::Accent => (theme.accent.alpha(0.24), theme.accent),
            Self::Danger => (theme.danger.alpha(0.32), theme.foreground),
            Self::Warning => (theme.warning.alpha(0.22), theme.warning),
        }
    }
}

/// Tinted 22 px pill button; returns `true` when clicked or activated via Enter/Space.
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
            let font = Font::ui(11.0);
            let tw = p.measure(font, label);
            p.text(
                font,
                (((w - tw) / 2.0).max(2.0), (h - 14.0) / 2.0),
                label,
                fg,
            );
        });
    resp.clicked() || ui.key_pressed_on(&resp, Key::Enter) || ui.key_pressed_on(&resp, Key::Space)
}

/// Interactive vertical dB fader; returns `Some(new_gain_db)` when dragged or nudged with keys.
pub(crate) fn vertical_fader(
    ui: &mut Ui<'_>,
    aria: &str,
    gain_db: f32,
    accent: Color,
    height: impl Into<Sizing>,
) -> Option<f32> {
    let theme = ui.theme();
    let pos = fader_pos(gain_db);
    let val_text = format!("{} dB", format_gain(gain_db));

    let resp = ui
        .canvas(28, height)
        .focusable()
        .keys(&[Key::Up, Key::Down, Key::Home, Key::End])
        .aria_role(Role::Slider)
        .aria_label(aria)
        .aria_value(&val_text)
        .paint(|p| {
            let (w, h) = p.size();
            let cx = w * 0.5;
            let top = FADER_PAD;
            let bot = (h - FADER_PAD).max(top + 1.0);
            let span = bot - top;

            // Recessed track groove (contrasts cleanly against theme.surface strip cards).
            p.rounded(Rect::new(cx - 2.0, top, 4.0, span), 2.0, theme.background);

            // Unity 0 dB tick.
            let unity_y = bot - fader_pos(0.0) * span;
            p.rect(Rect::new(cx - 8.0, unity_y, 16.0, 1.0), theme.border_strong);

            // Active fill from bottom to thumb.
            let thumb_y = bot - pos * span;
            p.rounded(
                Rect::new(cx - 2.0, thumb_y, 4.0, (bot - thumb_y).max(0.0)),
                2.0,
                accent,
            );

            // Thumb cap.
            let cap_bg = if p.response().hovered() || p.response().focused() {
                theme.foreground
            } else {
                theme.secondary_foreground
            };
            p.rounded(Rect::new(cx - 10.0, thumb_y - 5.0, 20.0, 10.0), 3.0, cap_bg);
            p.rect(Rect::new(cx - 6.0, thumb_y - 0.5, 12.0, 1.0), theme.surface);
        });

    let mut next_db: Option<f32> = None;
    if resp.double_clicked() || ui.key_pressed_on(&resp, Key::Home) {
        next_db = Some(0.0);
    } else if ui.key_pressed_on(&resp, Key::End) {
        next_db = Some(GAIN_MIN_DB);
    } else if ui.key_pressed_on(&resp, Key::Up) {
        next_db = Some((gain_db.max(GAIN_MIN_DB) + 1.0).clamp(GAIN_MIN_DB, GAIN_MAX_DB));
    } else if ui.key_pressed_on(&resp, Key::Down) {
        next_db = Some((gain_db - 1.0).clamp(GAIN_MIN_DB, GAIN_MAX_DB));
    } else if resp.pressed()
        && let Some((_, py)) = ui.input().pointer
    {
        let r = resp.rect();
        let local_y = py - r.y;
        let span = (r.h - 2.0 * FADER_PAD).max(1.0);
        let new_pos = 1.0 - ((local_y - FADER_PAD) / span).clamp(0.0, 1.0);
        next_db = Some(fader_db(new_pos));
    }
    next_db.filter(|&v| (v - gain_db).abs() >= 0.05)
}

/// Whether to draw the dynamics gain-reduction bar alongside the stereo level meter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GainReduction {
    /// Hide gain-reduction bar (compact/standard density).
    Hidden,
    /// Show gain-reduction bar (broadcast density).
    Shown,
}

/// Stereo Peak/RMS level meter with green/amber/red zone coloring and optional GR bar.
pub(crate) fn stereo_meter(
    ui: &mut Ui<'_>,
    meter: Option<MeterRecord>,
    height: impl Into<Sizing>,
    gr: GainReduction,
) {
    let theme = ui.theme();
    let show_gr = gr == GainReduction::Shown;
    let width = if show_gr { 22.0 } else { 14.0 };
    let _resp = ui.canvas(width, height).paint(|painter| {
        let (_w, h) = painter.size();
        let m = meter.unwrap_or(MeterRecord {
            node_id: klang_protocol::NodeId(0),
            peak_l_db: METER_FLOOR_DB,
            peak_r_db: METER_FLOOR_DB,
            rms_l_db: METER_FLOOR_DB,
            rms_r_db: METER_FLOOR_DB,
            gr_db: 0.0,
        });

        let draw_bar = |p: &mut cpui::Painter<'_>, x: f32, peak_db: f32, rms_db: f32| {
            p.rounded(Rect::new(x, 0.0, 5.0, h), 2.0, theme.background);
            let rms_h = meter_pos(rms_db) * h;
            let peak_h = meter_pos(peak_db) * h;
            let color = if peak_db >= -3.0 {
                theme.danger
            } else if peak_db >= -12.0 {
                theme.warning
            } else {
                theme.success
            };
            if rms_h > 0.5 {
                p.rounded(Rect::new(x, h - rms_h, 5.0, rms_h), 2.0, color);
            }
            if peak_h > 1.0 {
                p.rect(Rect::new(x, (h - peak_h).max(0.0), 5.0, 2.0), color);
            }
        };

        draw_bar(painter, 0.0, m.peak_l_db, m.rms_l_db);
        draw_bar(painter, 7.0, m.peak_r_db, m.rms_r_db);

        if show_gr {
            painter.rounded(Rect::new(15.0, 0.0, 5.0, h), 2.0, theme.background);
            let gr_val = if m.gr_db.is_finite() { m.gr_db } else { 0.0 };
            let gr_norm = (-gr_val / 24.0).clamp(0.0, 1.0);
            let gr_h = gr_norm * h;
            if gr_h > 0.5 {
                painter.rounded(Rect::new(15.0, 0.0, 5.0, gr_h), 2.0, theme.warning);
            }
        }
    });
}

fn design_eq_coeffs(bands: &[EqBand], sr: f32) -> Vec<BiquadCoeffs> {
    bands
        .iter()
        .filter(|b| b.enabled)
        .map(|b| {
            let kind = match b.kind {
                EqFilterKind::Peaking => BiquadKind::Peaking,
                EqFilterKind::LowShelf => BiquadKind::LowShelf,
                EqFilterKind::HighShelf => BiquadKind::HighShelf,
                EqFilterKind::LowPass => BiquadKind::LowPass,
                EqFilterKind::HighPass => BiquadKind::HighPass,
                EqFilterKind::BandPass => BiquadKind::BandPass,
                EqFilterKind::Notch => BiquadKind::Notch,
            };
            BiquadCoeffs::design(kind, sr, b.freq_hz, b.q, b.gain_db.get())
        })
        .collect()
}

/// Combined live FFT spectrum bar graph and Parametric EQ magnitude response curve canvas.
pub(crate) fn eq_fft_canvas(
    ui: &mut Ui<'_>,
    preamp_db: f32,
    bands: &[EqBand],
    fft_bins: &[f32],
    sample_rate_hz: u32,
) {
    let theme = ui.theme();
    #[expect(
        clippy::as_conversions,
        clippy::cast_precision_loss,
        reason = "audio sample rate (<= 384_000) is exact in f32"
    )]
    let sr = sample_rate_hz.max(8_000) as f32;
    let coeffs = design_eq_coeffs(bands, sr);

    let _resp = ui
        .canvas(Sizing::FILL, 148)
        .aria_role(Role::Image)
        .aria_label("EQ response and live FFT spectrum")
        .paint(|p| {
            let (w, h) = p.size();
            if w <= 4.0 || h <= 4.0 {
                return;
            }
            p.rounded(Rect::new(0.0, 0.0, w, h), 6.0, theme.background);

            // 0 dB center line + +/- 12 dB reference lines + subtle axis labels.
            let mid_y = h * 0.5;
            p.rect(Rect::new(0.0, mid_y, w, 1.0), theme.border_strong);
            p.rect(Rect::new(0.0, h * 0.25, w, 1.0), theme.border);
            p.rect(Rect::new(0.0, h * 0.75, w, 1.0), theme.border);

            let axis_font = Font::ui(9.0);
            p.text(axis_font, (4.0, 2.0), "+12 dB", theme.muted_foreground);
            p.text(
                axis_font,
                (4.0, mid_y - 11.0),
                "0 dB",
                theme.muted_foreground,
            );
            p.text(axis_font, (4.0, h - 13.0), "20 Hz", theme.muted_foreground);
            p.text(
                axis_font,
                (w * 0.5 - 10.0, h - 13.0),
                "1 kHz",
                theme.muted_foreground,
            );
            p.text(
                axis_font,
                (w - 34.0, h - 13.0),
                "20 kHz",
                theme.muted_foreground,
            );

            // Live FFT spectrum bars (guard against NaN/Inf telemetry).
            if !fft_bins.is_empty() {
                #[expect(
                    clippy::as_conversions,
                    clippy::cast_precision_loss,
                    reason = "fft_bins.len() <= 512 is exact in f32"
                )]
                let bin_w = (w / (fft_bins.len() as f32)).max(1.0);
                let bar_color = theme.accent.alpha(0.28);
                for (i, &db) in fft_bins.iter().enumerate() {
                    if !db.is_finite() {
                        continue;
                    }
                    #[expect(
                        clippy::as_conversions,
                        clippy::cast_precision_loss,
                        reason = "bin index <= 512"
                    )]
                    let x = (i as f32) * bin_w;
                    let norm = ((db + 96.0) / 96.0).clamp(0.0, 1.0);
                    let bh = norm * h;
                    p.rect(Rect::new(x, h - bh, (bin_w - 1.0).max(1.0), bh), bar_color);
                }
            }

            // Parametric EQ magnitude curve in high-contrast amber over blue FFT bars.
            let steps = 64_usize;
            let mut prev: Option<(f32, f32)> = None;
            for idx in 0..=steps {
                #[expect(
                    clippy::as_conversions,
                    clippy::cast_precision_loss,
                    reason = "steps <= 64"
                )]
                let frac = (idx as f32) / (steps as f32);
                let freq = 20.0 * 1_000.0_f32.powf(frac);
                let mut total_db = preamp_db;
                for c in &coeffs {
                    total_db += c.magnitude_db(freq, sr);
                }
                let px_x = frac * w;
                let px_y = (mid_y - (total_db / 18.0) * (h * 0.45)).clamp(2.0, h - 2.0);
                if let Some((prev_x, prev_y)) = prev {
                    p.line((prev_x, prev_y), (px_x, px_y), 2.0, theme.warning);
                }
                prev = Some((px_x, px_y));
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fader_pos_and_db_roundtrip_and_handle_nan() {
        assert!((fader_pos(0.0) - 0.75).abs() < 1e-5);
        assert!((fader_db(0.75) - 0.0).abs() < 1e-5);
        for db in [-60.0_f32, -24.0, -12.0, -6.0, 0.0, 6.0, 12.0] {
            let rt = fader_db(fader_pos(db));
            assert!((rt - db).abs() <= 0.15, "db={db}, rt={rt}");
        }
        assert!(fader_pos(f32::NAN).is_finite());
        assert_eq!(fader_db(f32::NAN), 0.0);
        assert_eq!(meter_pos(f32::NAN), 0.0);
        assert_eq!(format_gain(-60.0), "−∞");
        assert_eq!(format_gain(0.0), "0.0");
        assert_eq!(format_gain(3.5), "+3.5");
    }
}
