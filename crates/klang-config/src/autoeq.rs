//! EqualizerAPO / AutoEQ `.txt` parser and formatter.
//!
//! Supports standard Parametric EQ lines (`Preamp:`, `Filter N: ON|OFF PK|LSC|HSC|LP|HP|BP|NO ...`),
//! octave bandwidth (`BW Oct`) conversion to `Q`, and `GraphicEQ:` fixed-band lines (downsampled
//! cleanly to [`MAX_AUTOEQ_BANDS`] when a file contains more than 32 graphic bands). Files with
//! more than [`MAX_AUTOEQ_BANDS`] explicit `Filter` lines are rejected.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use crate::error::{ConfigError, Result};
use crate::model::{DspSlotConfig, EffectPresetConfig};

/// Maximum number of parametric EQ bands supported by Klang's inline `ParametricEqEffect`.
pub const MAX_AUTOEQ_BANDS: usize = 32;

/// Biquad filter shape for an AutoEQ / Parametric EQ band.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AutoEqFilterKind {
    /// Peaking EQ (`PK`).
    Peaking,
    /// Low-shelf (`LSC`).
    LowShelf,
    /// High-shelf (`HSC`).
    HighShelf,
    /// Low-pass (`LP`).
    LowPass,
    /// High-pass (`HP`).
    HighPass,
    /// Band-pass (`BP`).
    BandPass,
    /// Notch (`NO`).
    Notch,
}

/// Single band parsed from an EqualizerAPO / AutoEQ `.txt` profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoEqBand {
    /// Whether this band is active.
    pub enabled: bool,
    /// Biquad filter shape.
    pub kind: AutoEqFilterKind,
    /// Center or corner frequency in Hz.
    pub freq_hz: f32,
    /// Band gain in dB (unused for HP/LP/BP/Notch).
    pub gain_db: f32,
    /// Quality factor (`Q`).
    pub q: f32,
}

/// Parsed AutoEQ / EqualizerAPO Parametric EQ profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoEqProfile {
    /// Global preamp trim in dB.
    pub preamp_db: f32,
    /// Ordered filter bands.
    pub bands: Vec<AutoEqBand>,
}

impl AutoEqProfile {
    /// Converts this profile into a TOML parameter table compatible with Klang's `parametric_eq`.
    ///
    /// # Errors
    /// Returns [`ConfigError::Validation`] if serialization to a TOML table fails.
    pub fn to_params_table(&self) -> Result<toml::Table> {
        let value = toml::Value::try_from(self)
            .map_err(|err| ConfigError::Validation(format!("AutoEQ TOML encode error: {err}")))?;
        if let toml::Value::Table(table) = value {
            Ok(table)
        } else {
            Err(ConfigError::Validation(format!(
                "expected AutoEQ TOML table, got {value:?}"
            )))
        }
    }

    /// Converts this profile into a [`DspSlotConfig`] (`effect = "parametric_eq"`).
    ///
    /// # Errors
    /// Returns [`ConfigError::Validation`] if serialization fails.
    pub fn to_dsp_slot(&self, slot_id: impl Into<String>) -> Result<DspSlotConfig> {
        Ok(DspSlotConfig {
            slot_id: slot_id.into(),
            effect: "parametric_eq".to_owned(),
            bypassed: false,
            params: self.to_params_table()?,
        })
    }

    /// Converts this profile into a reusable [`EffectPresetConfig`] for `parametric_eq`.
    ///
    /// # Errors
    /// Returns [`ConfigError::Validation`] if serialization fails.
    pub fn to_effect_preset(&self, description: Option<String>) -> Result<EffectPresetConfig> {
        Ok(EffectPresetConfig {
            effect: "parametric_eq".to_owned(),
            description,
            params: self.to_params_table()?,
        })
    }
}

/// Parses an EqualizerAPO / AutoEQ `.txt` profile into an [`AutoEqProfile`].
///
/// Supports:
/// - `Preamp: <val> dB` (optional, defaults to `0.0 dB`)
/// - `Filter [N]: ON|OFF <kind> Fc <freq> [Hz|kHz] [Gain <val> [dB]] [Q <val> | BW Oct <val>]`
/// - `GraphicEQ: <f1> <g1>; <f2> <g2>; ...` (converted to peaking bands, downsampled to
///   [`MAX_AUTOEQ_BANDS`] if more than 32 points are present)
///
/// More than [`MAX_AUTOEQ_BANDS`] `Filter` lines are rejected with the offending line number.
///
/// # Errors
/// Returns [`ConfigError::Validation`] if any directive is malformed, the filter-band limit is
/// exceeded, or no filter bands are found.
pub fn parse_autoeq(contents: &str) -> Result<AutoEqProfile> {
    let mut preamp_db = 0.0_f32;
    let mut bands = Vec::new();
    let mut graphic_points: Vec<(f32, f32)> = Vec::new();

    for (line_idx, raw_line) in contents.lines().enumerate() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let line_no = line_idx + 1;

        if let Some(rest) = strip_prefix_ignore_ascii_case(line, "preamp:") {
            let token = rest
                .split_whitespace()
                .next()
                .ok_or_else(|| invalid_line(line_no, "missing preamp value"))?;
            let val = parse_db_token(line_no, token, "preamp")?;
            if !val.is_finite() {
                return Err(invalid_line(line_no, "preamp must be finite"));
            }
            preamp_db = val;
            continue;
        }

        if let Some(rest) = strip_prefix_ignore_ascii_case(line, "graphiceq:") {
            parse_graphic_eq_line(line_no, rest, &mut graphic_points)?;
            continue;
        }

        if strip_prefix_ignore_ascii_case(line, "filter").is_some()
            && let Some((_, after_colon)) = line.split_once(':')
            && let Some(band) = parse_filter_line(line_no, after_colon)?
        {
            if bands.len() >= MAX_AUTOEQ_BANDS {
                return Err(invalid_line(
                    line_no,
                    &format!("exceeds maximum of {MAX_AUTOEQ_BANDS} filter bands"),
                ));
            }
            bands.push(band);
        }
    }

    if bands.is_empty() && !graphic_points.is_empty() {
        bands = graphic_points_to_bands(&graphic_points);
    }

    if bands.is_empty() {
        return Err(ConfigError::Validation(
            "AutoEQ profile contains no filter bands".to_owned(),
        ));
    }

    Ok(AutoEqProfile { preamp_db, bands })
}

/// Formats an [`AutoEqProfile`] as EqualizerAPO / AutoEQ `.txt`.
pub fn format_autoeq(profile: &AutoEqProfile) -> String {
    let mut out = String::new();
    let _preamp = writeln!(out, "Preamp: {:.2} dB", profile.preamp_db);
    for (idx, band) in profile.bands.iter().enumerate() {
        let state = if band.enabled { "ON" } else { "OFF" };
        let kind = match band.kind {
            AutoEqFilterKind::Peaking => "PK",
            AutoEqFilterKind::LowShelf => "LSC",
            AutoEqFilterKind::HighShelf => "HSC",
            AutoEqFilterKind::LowPass => "LP",
            AutoEqFilterKind::HighPass => "HP",
            AutoEqFilterKind::BandPass => "BP",
            AutoEqFilterKind::Notch => "NO",
        };
        match band.kind {
            AutoEqFilterKind::Peaking
            | AutoEqFilterKind::LowShelf
            | AutoEqFilterKind::HighShelf => {
                let _band = writeln!(
                    out,
                    "Filter {}: {} {} Fc {:.1} Hz Gain {:.2} dB Q {:.3}",
                    idx + 1,
                    state,
                    kind,
                    band.freq_hz,
                    band.gain_db,
                    band.q,
                );
            }
            AutoEqFilterKind::LowPass
            | AutoEqFilterKind::HighPass
            | AutoEqFilterKind::BandPass
            | AutoEqFilterKind::Notch => {
                let _band = writeln!(
                    out,
                    "Filter {}: {} {} Fc {:.1} Hz Q {:.3}",
                    idx + 1,
                    state,
                    kind,
                    band.freq_hz,
                    band.q,
                );
            }
        }
    }
    out
}

fn parse_graphic_eq_line(
    line_no: usize,
    body: &str,
    out_points: &mut Vec<(f32, f32)>,
) -> Result<()> {
    for raw_pair in body.split(';') {
        let pair = raw_pair.trim();
        if pair.is_empty() {
            continue;
        }
        let mut parts = pair.split_whitespace();
        let Some(freq_tok) = parts.next() else {
            return Err(invalid_line(line_no, "empty GraphicEQ entry"));
        };
        let Some(gain_tok) = parts.next() else {
            return Err(invalid_line(line_no, "GraphicEQ entry missing gain value"));
        };
        if parts.next().is_some() {
            return Err(invalid_line(
                line_no,
                "GraphicEQ entry has unexpected extra tokens",
            ));
        }
        let freq_hz: f32 = freq_tok
            .parse()
            .map_err(|err| invalid_line(line_no, &format!("invalid GraphicEQ frequency: {err}")))?;
        let gain_db: f32 = gain_tok
            .parse()
            .map_err(|err| invalid_line(line_no, &format!("invalid GraphicEQ gain: {err}")))?;
        if !freq_hz.is_finite() || freq_hz <= 0.0 {
            return Err(invalid_line(
                line_no,
                "GraphicEQ frequency must be finite and positive",
            ));
        }
        if !gain_db.is_finite() {
            return Err(invalid_line(line_no, "GraphicEQ gain must be finite"));
        }
        out_points.push((freq_hz, gain_db));
    }
    Ok(())
}

fn graphic_points_to_bands(points: &[(f32, f32)]) -> Vec<AutoEqBand> {
    let mut sorted = points.to_vec();
    sorted.sort_by(|a, b| a.0.total_cmp(&b.0));

    let reduced: Vec<(f32, f32)> = if sorted.len() <= MAX_AUTOEQ_BANDS {
        sorted
    } else {
        downsample_graphic_points(&sorted, MAX_AUTOEQ_BANDS)
    };

    let mut bands = Vec::with_capacity(reduced.len());
    for (idx, &(freq_hz, gain_db)) in reduced.iter().enumerate() {
        let q = estimate_graphic_band_q(&reduced, idx);
        bands.push(AutoEqBand {
            enabled: true,
            kind: AutoEqFilterKind::Peaking,
            freq_hz,
            gain_db,
            q,
        });
    }
    bands
}

fn downsample_graphic_points(sorted: &[(f32, f32)], target: usize) -> Vec<(f32, f32)> {
    if sorted.len() <= target || target == 0 {
        return sorted.to_vec();
    }
    let mut out = Vec::with_capacity(target);
    let len = sorted.len();
    for bucket in 0..target {
        let start = bucket * len / target;
        let end = ((bucket + 1) * len / target).max(start + 1).min(len);
        let slice = sorted.get(start..end).unwrap_or(&[]);
        if slice.is_empty() {
            continue;
        }
        let mut log_f_sum = 0.0_f64;
        let mut gain_sum = 0.0_f64;
        for &(f, g) in slice {
            log_f_sum += f64::from(f).ln();
            gain_sum += f64::from(g);
        }
        #[expect(
            clippy::as_conversions,
            clippy::cast_precision_loss,
            reason = "bucket length is small (<= 1024) and exact in f64"
        )]
        let count = slice.len() as f64;
        #[expect(
            clippy::as_conversions,
            clippy::cast_possible_truncation,
            reason = "geometric mean frequency and average dB fit cleanly in f32"
        )]
        let freq_hz = (log_f_sum / count).exp() as f32;
        #[expect(
            clippy::as_conversions,
            clippy::cast_possible_truncation,
            reason = "average dB fits cleanly in f32"
        )]
        let gain_db = (gain_sum / count) as f32;
        out.push((freq_hz, gain_db));
    }
    out
}

fn estimate_graphic_band_q(points: &[(f32, f32)], idx: usize) -> f32 {
    let Some(&(freq, _)) = points.get(idx) else {
        return 1.41;
    };
    let ratio = match (
        idx.checked_sub(1).and_then(|p| points.get(p)),
        points.get(idx + 1),
    ) {
        (Some(&(prev, _)), Some(&(next, _))) if prev > 0.0 && next > prev => (next / prev).sqrt(),
        (None, Some(&(next, _))) if next > freq => next / freq,
        (Some(&(prev, _)), None) if prev > 0.0 && freq > prev => freq / prev,
        _ => return 1.41,
    };
    let bw_oct = ratio.log2().abs();
    bandwidth_oct_to_q(bw_oct).unwrap_or(1.41).clamp(0.5, 10.0)
}

/// Converts EqualizerAPO octave bandwidth (`BW Oct`) to filter quality factor `Q`.
///
/// Formula: `Q = sqrt(2^bw) / (2^bw - 1)`.
fn bandwidth_oct_to_q(bw_oct: f32) -> Option<f32> {
    if !bw_oct.is_finite() || bw_oct <= 0.0 {
        return None;
    }
    let two_pow = bw_oct.exp2();
    let denom = two_pow - 1.0;
    if !denom.is_finite() || denom <= f32::EPSILON {
        return None;
    }
    let q = two_pow.sqrt() / denom;
    (q.is_finite() && q > 0.0).then_some(q)
}

fn parse_filter_kind(line_no: usize, kind_tok: &str) -> Result<Option<AutoEqFilterKind>> {
    match kind_tok.to_ascii_uppercase().as_str() {
        "NONE" => Ok(None),
        "PK" | "PEQ" => Ok(Some(AutoEqFilterKind::Peaking)),
        "LSC" | "LS" | "LSQ" => Ok(Some(AutoEqFilterKind::LowShelf)),
        "HSC" | "HS" | "HSQ" => Ok(Some(AutoEqFilterKind::HighShelf)),
        "LP" | "LPQ" => Ok(Some(AutoEqFilterKind::LowPass)),
        "HP" | "HPQ" => Ok(Some(AutoEqFilterKind::HighPass)),
        "BP" => Ok(Some(AutoEqFilterKind::BandPass)),
        "NO" => Ok(Some(AutoEqFilterKind::Notch)),
        other => Err(invalid_line(
            line_no,
            &format!("unsupported filter type {other:?}"),
        )),
    }
}

fn parse_filter_line(line_no: usize, body: &str) -> Result<Option<AutoEqBand>> {
    let tokens: Vec<&str> = body.split_whitespace().collect();
    let (Some(&state_tok), Some(&kind_tok)) = (tokens.first(), tokens.get(1)) else {
        return Err(invalid_line(line_no, "incomplete filter line"));
    };

    let enabled = match state_tok.to_ascii_uppercase().as_str() {
        "ON" => true,
        "OFF" => false,
        other => {
            return Err(invalid_line(
                line_no,
                &format!("expected ON or OFF, got {other:?}"),
            ));
        }
    };

    let Some(kind) = parse_filter_kind(line_no, kind_tok)? else {
        return Ok(None);
    };

    let mut freq_hz: Option<f32> = None;
    let mut gain_db = 0.0_f32;
    let mut q: f32 = 0.707;

    let mut i = 2;
    while let Some(&tok) = tokens.get(i) {
        match tok.to_ascii_uppercase().as_str() {
            "FC" => {
                let raw = tokens
                    .get(i + 1)
                    .ok_or_else(|| invalid_line(line_no, "missing Fc value"))?;
                let (val, consumed_unit) =
                    parse_freq_tokens(line_no, raw, tokens.get(i + 2).copied())?;
                freq_hz = Some(val);
                i += if consumed_unit { 3 } else { 2 };
            }
            "GAIN" => {
                let raw = tokens
                    .get(i + 1)
                    .ok_or_else(|| invalid_line(line_no, "missing Gain value"))?;
                let val = parse_db_token(line_no, raw, "Gain")?;
                if !val.is_finite() {
                    return Err(invalid_line(line_no, "Gain must be finite"));
                }
                gain_db = val;
                let consumed_unit = tokens
                    .get(i + 2)
                    .is_some_and(|u| u.eq_ignore_ascii_case("db"));
                i += if consumed_unit { 3 } else { 2 };
            }
            "Q" => {
                let raw = tokens
                    .get(i + 1)
                    .ok_or_else(|| invalid_line(line_no, "missing Q value"))?;
                let val: f32 = raw
                    .parse()
                    .map_err(|err| invalid_line(line_no, &format!("invalid Q factor: {err}")))?;
                if !val.is_finite() || val <= 0.0 {
                    return Err(invalid_line(line_no, "Q factor must be positive"));
                }
                q = val;
                i += 2;
            }
            "BW" => {
                let unit = tokens
                    .get(i + 1)
                    .ok_or_else(|| invalid_line(line_no, "missing BW unit (expected Oct)"))?;
                if !unit.eq_ignore_ascii_case("oct") {
                    return Err(invalid_line(
                        line_no,
                        &format!("unsupported BW unit {unit:?}; expected Oct"),
                    ));
                }
                let raw = tokens
                    .get(i + 2)
                    .ok_or_else(|| invalid_line(line_no, "missing BW Oct value"))?;
                let bw: f32 = raw.parse().map_err(|err| {
                    invalid_line(line_no, &format!("invalid BW Oct value: {err}"))
                })?;
                q = bandwidth_oct_to_q(bw)
                    .ok_or_else(|| invalid_line(line_no, "BW Oct must be positive and finite"))?;
                i += 3;
            }
            other => {
                return Err(invalid_line(
                    line_no,
                    &format!("unexpected token {other:?} in filter line"),
                ));
            }
        }
    }

    let freq_hz = freq_hz.ok_or_else(|| invalid_line(line_no, "missing Fc frequency"))?;
    Ok(Some(AutoEqBand {
        enabled,
        kind,
        freq_hz,
        gain_db,
        q,
    }))
}

fn parse_freq_tokens(line_no: usize, raw: &str, next: Option<&str>) -> Result<(f32, bool)> {
    let (num_str, multiplier, consumed_next) =
        if let Some(num) = strip_suffix_ignore_ascii_case(raw, "khz") {
            (num, 1000.0_f32, false)
        } else if let Some(num) = strip_suffix_ignore_ascii_case(raw, "hz") {
            (num, 1.0_f32, false)
        } else if next.is_some_and(|u| u.eq_ignore_ascii_case("khz")) {
            (raw, 1000.0_f32, true)
        } else if next.is_some_and(|u| u.eq_ignore_ascii_case("hz")) {
            (raw, 1.0_f32, true)
        } else {
            (raw, 1.0_f32, false)
        };
    let val: f32 = num_str
        .parse()
        .map_err(|err| invalid_line(line_no, &format!("invalid Fc frequency: {err}")))?;
    let hz = val * multiplier;
    if !hz.is_finite() || hz <= 0.0 {
        return Err(invalid_line(line_no, "Fc frequency must be positive"));
    }
    Ok((hz, consumed_next))
}

fn parse_db_token(line_no: usize, raw: &str, field: &str) -> Result<f32> {
    let num_str = strip_suffix_ignore_ascii_case(raw, "db").unwrap_or(raw);
    num_str
        .parse()
        .map_err(|err| invalid_line(line_no, &format!("invalid {field} dB: {err}")))
}

fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| s.get(prefix.len()..))
        .flatten()
}

fn strip_suffix_ignore_ascii_case<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    let split = s.len().checked_sub(suffix.len())?;
    let tail = s.get(split..)?;
    tail.eq_ignore_ascii_case(suffix)
        .then(|| s.get(..split))
        .flatten()
}

fn invalid_line(line_no: usize, detail: &str) -> ConfigError {
    ConfigError::Validation(format!("AutoEQ line {line_no}: {detail}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autoeq_parse_and_format_roundtrip() {
        let sample = "\
# HD650 AutoEQ
Preamp: -6.2 dB
Filter 1: ON LSC Fc 105 Hz Gain 5.5 dB Q 0.71
Filter 2: ON PK Fc 3.2 kHz Gain -2.4 dB Q 1.80
Filter 3: OFF HP Fc 40 Hz Q 0.707
Filter 4: OFF NONE
";
        let parsed = parse_autoeq(sample).unwrap();
        assert!((parsed.preamp_db - (-6.2)).abs() < 1e-4);
        assert_eq!(parsed.bands.len(), 3);
        assert_eq!(parsed.bands[0].kind, AutoEqFilterKind::LowShelf);
        assert_eq!(parsed.bands[1].kind, AutoEqFilterKind::Peaking);
        assert!((parsed.bands[1].freq_hz - 3200.0).abs() < 1e-3);
        assert!(!parsed.bands[2].enabled);
        assert_eq!(parsed.bands[2].kind, AutoEqFilterKind::HighPass);

        let formatted = format_autoeq(&parsed);
        let reparsed = parse_autoeq(&formatted).unwrap();
        assert_eq!(reparsed, parsed);
    }

    #[test]
    fn autoeq_supports_bw_oct_and_graphic_eq() {
        let bw_sample = "Filter 1: ON PK Fc 1000 Hz Gain -3.0 dB BW Oct 1.0\n";
        let parsed = parse_autoeq(bw_sample).unwrap();
        assert_eq!(parsed.bands.len(), 1);
        // 1 octave bandwidth => Q = sqrt(2) / (2 - 1) ≈ 1.4142
        assert!((parsed.bands[0].q - std::f32::consts::SQRT_2).abs() < 1e-3);

        let graphic = "GraphicEQ: 25 2.0; 50 1.5; 100 0.0; 200 -1.0; 400 -2.0; 1000 0.5\n";
        let g_parsed = parse_autoeq(graphic).unwrap();
        assert_eq!(g_parsed.bands.len(), 6);
        assert_eq!(g_parsed.bands[0].kind, AutoEqFilterKind::Peaking);
        assert!((g_parsed.bands[0].freq_hz - 25.0).abs() < 1e-3);
        assert!((g_parsed.bands[0].gain_db - 2.0).abs() < 1e-3);

        // 127-band AutoEQ GraphicEQ is downsampled cleanly to MAX_AUTOEQ_BANDS (32).
        let mut big = String::from("GraphicEQ: ");
        for i in 0..127_u32 {
            let f = 20.0 * (1000.0_f32).powf(f32::from(u16::try_from(i).unwrap()) / 126.0);
            write!(big, "{f:.1} -1.5; ").unwrap();
        }
        let big_parsed = parse_autoeq(&big).unwrap();
        assert_eq!(big_parsed.bands.len(), MAX_AUTOEQ_BANDS);
    }

    #[test]
    fn autoeq_rejects_filter_bands_beyond_maximum() {
        let mut at_limit = String::new();
        for idx in 1..=MAX_AUTOEQ_BANDS {
            writeln!(at_limit, "Filter {idx}: ON PK Fc 1000 Hz Gain 1.0 dB Q 1.0").unwrap();
        }
        let at_limit_parsed = parse_autoeq(&at_limit).unwrap();
        assert_eq!(at_limit_parsed.bands.len(), MAX_AUTOEQ_BANDS);

        let extra_line = MAX_AUTOEQ_BANDS + 1;
        writeln!(
            at_limit,
            "Filter {extra_line}: ON PK Fc 1000 Hz Gain 1.0 dB Q 1.0"
        )
        .unwrap();
        let overflow_err = parse_autoeq(&at_limit).unwrap_err();
        assert!(
            matches!(overflow_err, ConfigError::Validation(_)),
            "{overflow_err}"
        );
        assert!(
            overflow_err
                .to_string()
                .contains(&format!("line {extra_line}")),
            "expected offending line number, got: {overflow_err}"
        );

        let mut graphic = String::from("GraphicEQ: ");
        for i in 0..64_u32 {
            write!(graphic, "{} -1.0; ", 20 + i).unwrap();
        }
        let graphic_parsed = parse_autoeq(&graphic).unwrap();
        assert_eq!(graphic_parsed.bands.len(), MAX_AUTOEQ_BANDS);
    }

    #[test]
    fn autoeq_converts_to_dsp_slot_and_preset() {
        let sample = "Preamp: -4.0 dB\nFilter 1: ON PK Fc 1000 Hz Gain 2.5 dB Q 1.4\n";
        let profile = parse_autoeq(sample).unwrap();
        let slot = profile.to_dsp_slot("autoeq-1").unwrap();
        assert_eq!(slot.effect, "parametric_eq");
        assert!(slot.params.contains_key("preamp_db"));
        assert!(slot.params.contains_key("bands"));

        let preset = profile.to_effect_preset(Some("HD650".to_owned())).unwrap();
        assert_eq!(preset.effect, "parametric_eq");
        assert_eq!(preset.description.as_deref(), Some("HD650"));
    }

    #[test]
    fn autoeq_rejects_malformed_lines() {
        assert!(parse_autoeq("Preamp: -2.0 dB\n").is_err());
        assert!(parse_autoeq("Filter 1: MAYBE PK Fc 100 Hz Gain 1 dB Q 1\n").is_err());
        assert!(parse_autoeq("Filter 1: ON PK Gain 1 dB Q 1\n").is_err());
        assert!(parse_autoeq("Filter 1: ON PK Fc 0 Hz Gain 1 dB Q 1\n").is_err());
        assert!(parse_autoeq("Filter 1: ON PK Fc 100 Hz Gain 1 dB Q 0\n").is_err());
        assert!(parse_autoeq("Filter 1: ON PK Fc 100 Hz Gane 1 dB Q 1\n").is_err());
        assert!(parse_autoeq("Filter 1: ON PK Fc 100 Hz BW Hz 50\n").is_err());
        assert!(parse_autoeq("GraphicEQ: 100\n").is_err());
    }
}

#[cfg(test)]
mod prop_tests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        /// Arbitrary uploaded AutoEQ text never panics the parser.
        #[test]
        fn arbitrary_autoeq_text_never_panics(raw in "\\PC{0,300}") {
            let _parsed = parse_autoeq(&raw);
        }
    }
}
