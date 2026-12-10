//! Adapter between `klang-config`'s EqualizerAPO / AutoEQ parser and `klang-protocol` types.

use klang_config::{AutoEqBand, AutoEqFilterKind, AutoEqProfile};
use klang_protocol::{Decibels, DspEffectParams, EqBand, EqFilterKind, RpcError, RpcErrorCode};

/// Parses an EqualizerAPO / AutoEQ `.txt` profile into [`DspEffectParams::ParametricEq`].
pub(super) fn parse_autoeq(contents: &str) -> Result<DspEffectParams, RpcError> {
    let profile = klang_config::parse_autoeq(contents)
        .map_err(|err| RpcError::new(RpcErrorCode::INVALID_PARAMS, err.to_string()))?;
    let preamp_db = Decibels::new(profile.preamp_db).map_err(|err| {
        RpcError::new(
            RpcErrorCode::INVALID_PARAMS,
            format!("invalid AutoEQ preamp: {err}"),
        )
    })?;
    let mut bands = Vec::with_capacity(profile.bands.len());
    for band in profile.bands {
        let gain_db = Decibels::new(band.gain_db).map_err(|err| {
            RpcError::new(
                RpcErrorCode::INVALID_PARAMS,
                format!("invalid AutoEQ band gain: {err}"),
            )
        })?;
        bands.push(EqBand {
            enabled: band.enabled,
            kind: from_config_kind(band.kind),
            freq_hz: band.freq_hz,
            gain_db,
            q: band.q,
            channel: klang_protocol::EqChannel::Both,
        });
    }
    Ok(DspEffectParams::ParametricEq { preamp_db, bands })
}

/// Formats a [`DspEffectParams::ParametricEq`] as EqualizerAPO / AutoEQ `.txt`.
///
/// Rejects EQs with per-channel (`Left` / `Right`) bands since AutoEQ `.txt` has no per-channel syntax.
pub(super) fn format_autoeq(preamp_db: Decibels, bands: &[EqBand]) -> Result<String, RpcError> {
    if bands
        .iter()
        .any(|b| b.channel != klang_protocol::EqChannel::Both)
    {
        return Err(RpcError::new(
            RpcErrorCode::INVALID_PARAMS,
            "AutoEQ export does not support per-channel (Left/Right) EQ bands",
        ));
    }
    let profile = AutoEqProfile {
        preamp_db: preamp_db.get(),
        bands: bands
            .iter()
            .map(|band| AutoEqBand {
                enabled: band.enabled,
                kind: to_config_kind(band.kind),
                freq_hz: band.freq_hz,
                gain_db: band.gain_db.get(),
                q: band.q,
            })
            .collect(),
    };
    Ok(klang_config::format_autoeq(&profile))
}

const fn from_config_kind(kind: AutoEqFilterKind) -> EqFilterKind {
    match kind {
        AutoEqFilterKind::Peaking => EqFilterKind::Peaking,
        AutoEqFilterKind::LowShelf => EqFilterKind::LowShelf,
        AutoEqFilterKind::HighShelf => EqFilterKind::HighShelf,
        AutoEqFilterKind::LowPass => EqFilterKind::LowPass,
        AutoEqFilterKind::HighPass => EqFilterKind::HighPass,
        AutoEqFilterKind::BandPass => EqFilterKind::BandPass,
        AutoEqFilterKind::Notch => EqFilterKind::Notch,
    }
}

const fn to_config_kind(kind: EqFilterKind) -> AutoEqFilterKind {
    match kind {
        EqFilterKind::Peaking => AutoEqFilterKind::Peaking,
        EqFilterKind::LowShelf => AutoEqFilterKind::LowShelf,
        EqFilterKind::HighShelf => AutoEqFilterKind::HighShelf,
        EqFilterKind::LowPass => AutoEqFilterKind::LowPass,
        EqFilterKind::HighPass => AutoEqFilterKind::HighPass,
        EqFilterKind::BandPass => AutoEqFilterKind::BandPass,
        EqFilterKind::Notch => AutoEqFilterKind::Notch,
    }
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

        let formatted = format_autoeq(preamp_db, &bands).unwrap();
        let reparsed = parse_autoeq(&formatted).unwrap();
        assert_eq!(reparsed, DspEffectParams::ParametricEq { preamp_db, bands });
    }
}
