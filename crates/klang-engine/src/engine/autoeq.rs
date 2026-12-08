//! EqualizerAPO / AutoEQ `.txt` parser and formatter for `dsp.import_autoeq` / `dsp.export_autoeq`.

use std::fmt::Write as _;

use klang_protocol::{Decibels, DspEffectParams, EqBand, EqFilterKind, RpcError, RpcErrorCode};

/// Parses an EqualizerAPO / AutoEQ `.txt` profile into [`DspEffectParams::ParametricEq`].
pub(super) fn parse_autoeq(contents: &str) -> Result<DspEffectParams, RpcError> {
    let mut preamp_db = Decibels::ZERO;
    let mut bands = Vec::new();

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
            preamp_db = Decibels::new(val)
                .map_err(|err| invalid_line(line_no, &format!("invalid preamp: {err}")))?;
            continue;
        }

        if strip_prefix_ignore_ascii_case(line, "filter").is_some()
            && let Some((_, after_colon)) = line.split_once(':')
            && let Some(band) = parse_filter_line(line_no, after_colon)?
        {
            bands.push(band);
        }
    }

    if bands.is_empty() {
        return Err(RpcError::new(
            RpcErrorCode::INVALID_PARAMS,
            "AutoEQ profile contains no filter bands",
        ));
    }

    Ok(DspEffectParams::ParametricEq { preamp_db, bands })
}

/// Formats a [`DspEffectParams::ParametricEq`] as EqualizerAPO / AutoEQ `.txt`.
pub(super) fn format_autoeq(preamp_db: Decibels, bands: &[EqBand]) -> String {
    let mut out = String::new();
    let _preamp = writeln!(out, "Preamp: {:.2} dB", preamp_db.get());
    for (idx, band) in bands.iter().enumerate() {
        let state = if band.enabled { "ON" } else { "OFF" };
        let kind = match band.kind {
            EqFilterKind::Peaking => "PK",
            EqFilterKind::LowShelf => "LSC",
            EqFilterKind::HighShelf => "HSC",
            EqFilterKind::LowPass => "LP",
            EqFilterKind::HighPass => "HP",
            EqFilterKind::BandPass => "BP",
            EqFilterKind::Notch => "NO",
        };
        match band.kind {
            EqFilterKind::Peaking | EqFilterKind::LowShelf | EqFilterKind::HighShelf => {
                let _band = writeln!(
                    out,
                    "Filter {}: {} {} Fc {:.1} Hz Gain {:.2} dB Q {:.3}",
                    idx + 1,
                    state,
                    kind,
                    band.freq_hz,
                    band.gain_db.get(),
                    band.q,
                );
            }
            EqFilterKind::LowPass
            | EqFilterKind::HighPass
            | EqFilterKind::BandPass
            | EqFilterKind::Notch => {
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

fn parse_filter_line(line_no: usize, body: &str) -> Result<Option<EqBand>, RpcError> {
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

    let kind = match kind_tok.to_ascii_uppercase().as_str() {
        "NONE" => return Ok(None),
        "PK" | "PEQ" => EqFilterKind::Peaking,
        "LSC" | "LS" | "LSQ" => EqFilterKind::LowShelf,
        "HSC" | "HS" | "HSQ" => EqFilterKind::HighShelf,
        "LP" | "LPQ" => EqFilterKind::LowPass,
        "HP" | "HPQ" => EqFilterKind::HighPass,
        "BP" => EqFilterKind::BandPass,
        "NO" => EqFilterKind::Notch,
        other => {
            return Err(invalid_line(
                line_no,
                &format!("unsupported filter type {other:?}"),
            ));
        }
    };

    let mut freq_hz: Option<f32> = None;
    let mut gain_db = Decibels::ZERO;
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
                gain_db = Decibels::new(val)
                    .map_err(|err| invalid_line(line_no, &format!("invalid Gain: {err}")))?;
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
            other => {
                return Err(invalid_line(
                    line_no,
                    &format!("unexpected token {other:?} in filter line"),
                ));
            }
        }
    }

    let freq_hz = freq_hz.ok_or_else(|| invalid_line(line_no, "missing Fc frequency"))?;
    Ok(Some(EqBand {
        enabled,
        kind,
        freq_hz,
        gain_db,
        q,
    }))
}

fn parse_freq_tokens(
    line_no: usize,
    raw: &str,
    next: Option<&str>,
) -> Result<(f32, bool), RpcError> {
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

fn parse_db_token(line_no: usize, raw: &str, field: &str) -> Result<f32, RpcError> {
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

fn invalid_line(line_no: usize, detail: &str) -> RpcError {
    RpcError::new(
        RpcErrorCode::INVALID_PARAMS,
        format!("AutoEQ line {line_no}: {detail}"),
    )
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
        let DspEffectParams::ParametricEq { preamp_db, bands } = parsed else {
            panic!("expected ParametricEq");
        };
        assert!((preamp_db.get() - (-6.2)).abs() < 1e-4);
        assert_eq!(bands.len(), 3);
        assert_eq!(bands[0].kind, EqFilterKind::LowShelf);
        assert_eq!(bands[1].kind, EqFilterKind::Peaking);
        assert!((bands[1].freq_hz - 3200.0).abs() < 1e-3);
        assert!(!bands[2].enabled);
        assert_eq!(bands[2].kind, EqFilterKind::HighPass);

        let formatted = format_autoeq(preamp_db, &bands);
        let reparsed = parse_autoeq(&formatted).unwrap();
        assert_eq!(reparsed, DspEffectParams::ParametricEq { preamp_db, bands });
    }

    #[test]
    fn autoeq_supports_attached_units_and_unnumbered_filter_lines() {
        let sample = "\
Preamp: -3.5dB
Filter: ON PK Fc 1.5kHz Gain 2.0dB Q 1.2
Filter 2: ON PK Fc 500Hz Gain -1.0dB Q 0.8
";
        let DspEffectParams::ParametricEq { preamp_db, bands } = parse_autoeq(sample).unwrap()
        else {
            panic!("expected ParametricEq");
        };
        assert!((preamp_db.get() - (-3.5)).abs() < 1e-4);
        assert_eq!(bands.len(), 2);
        assert!((bands[0].freq_hz - 1500.0).abs() < 1e-3);
        assert!((bands[1].freq_hz - 500.0).abs() < 1e-3);
    }

    #[test]
    fn autoeq_rejects_malformed_lines_and_unknown_tokens() {
        assert!(parse_autoeq("Preamp: -2.0 dB\n").is_err());
        assert!(parse_autoeq("Filter 1: MAYBE PK Fc 100 Hz Gain 1 dB Q 1\n").is_err());
        assert!(parse_autoeq("Filter 1: ON PK Gain 1 dB Q 1\n").is_err());
        assert!(parse_autoeq("Filter 1: ON PK Fc 0 Hz Gain 1 dB Q 1\n").is_err());
        assert!(parse_autoeq("Filter 1: ON PK Fc 100 Hz Gain 1 dB Q 0\n").is_err());
        assert!(parse_autoeq("Filter 1: ON PK Fc 100 Hz Gane 1 dB Q 1\n").is_err());
        assert!(parse_autoeq("Filter 1: ON PK Fc 100 Hz BW Oct 0.5\n").is_err());
    }
}
