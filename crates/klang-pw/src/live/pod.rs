//! SPA Props pod serialization/deserialization for node volume and mute state.

use std::io::Cursor;

use pipewire as pw;
use pw::spa::param::ParamType;
use pw::spa::pod::deserialize::PodDeserializer;
use pw::spa::pod::serialize::PodSerializer;
use pw::spa::pod::{Object, Pod, Property, Value, ValueArray};
use pw::spa::utils::SpaTypes;

use crate::error::{PwError, Result};

/// Floor in dB used when converting a silent linear gain (`<= 0.0`) back to dB.
const MIN_GAIN_DB: f32 = -120.0;

/// Hard ceiling in dB applied to PipeWire node volume updates.
const MAX_GAIN_DB: f32 = 18.0;

fn db_to_linear(gain_db: f32) -> f32 {
    if gain_db <= MIN_GAIN_DB {
        0.0
    } else {
        10.0_f32.powf(gain_db.min(MAX_GAIN_DB) / 20.0)
    }
}

fn linear_to_db(linear: f32) -> f32 {
    if !linear.is_finite() || linear <= 0.0 {
        MIN_GAIN_DB
    } else {
        (20.0 * linear.log10()).max(MIN_GAIN_DB)
    }
}

pub(super) fn build_volume_pod(
    gain_db: Option<f32>,
    muted: Option<bool>,
    channels: usize,
) -> Result<Vec<u8>> {
    let mut properties = Vec::new();
    if let Some(m) = muted {
        properties.push(Property::new(pw::spa::sys::SPA_PROP_mute, Value::Bool(m)));
    }
    if let Some(db) = gain_db {
        let linear = db_to_linear(db);
        properties.push(Property::new(
            pw::spa::sys::SPA_PROP_volume,
            Value::Float(linear),
        ));
        properties.push(Property::new(
            pw::spa::sys::SPA_PROP_channelVolumes,
            Value::ValueArray(ValueArray::Float(vec![linear; channels.max(1)])),
        ));
    }
    let obj = Object {
        type_: SpaTypes::ObjectParamProps.as_raw(),
        id: ParamType::Props.as_raw(),
        properties,
    };
    let (cursor, _) = PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(obj))
        .map_err(|err| PwError::Backend(format!("failed to serialize SPA Props Pod: {err}")))?;
    Ok(cursor.into_inner())
}

pub(super) fn parse_props_pod(pod: &Pod) -> (Option<f32>, Option<bool>) {
    let Ok((_, Value::Object(obj))) = PodDeserializer::deserialize_any_from(pod.as_bytes()) else {
        return (None, None);
    };
    let mut gain_db = None;
    let mut muted = None;
    for prop in obj.properties {
        match prop.key {
            pw::spa::sys::SPA_PROP_mute => {
                if let Value::Bool(m) = prop.value {
                    muted = Some(m);
                }
            }
            pw::spa::sys::SPA_PROP_channelVolumes => {
                if let Value::ValueArray(ValueArray::Float(vols)) = prop.value
                    && let Some(&first) = vols.first()
                {
                    gain_db = Some(linear_to_db(first));
                }
            }
            pw::spa::sys::SPA_PROP_volume if gain_db.is_none() => {
                if let Value::Float(vol) = prop.value {
                    gain_db = Some(linear_to_db(vol));
                }
            }
            _ => {}
        }
    }
    (gain_db, muted)
}

pub(super) fn build_profile_pod(profile_index: u32) -> Result<Vec<u8>> {
    let idx = i32::try_from(profile_index).map_err(|_err| {
        PwError::InvalidSpec(format!("profile index {profile_index} out of range"))
    })?;
    let obj = Object {
        type_: SpaTypes::ObjectParamProfile.as_raw(),
        id: ParamType::Profile.as_raw(),
        properties: vec![
            Property::new(pw::spa::sys::SPA_PARAM_PROFILE_index, Value::Int(idx)),
            Property::new(pw::spa::sys::SPA_PARAM_PROFILE_save, Value::Bool(true)),
        ],
    };
    let (cursor, _) = PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(obj))
        .map_err(|err| PwError::Backend(format!("failed to serialize SPA Profile Pod: {err}")))?;
    Ok(cursor.into_inner())
}

pub(super) fn parse_profile_pod(pod: &Pod) -> Option<crate::model::PwCardProfile> {
    let Ok((_, Value::Object(obj))) = PodDeserializer::deserialize_any_from(pod.as_bytes()) else {
        return None;
    };
    let mut index = None;
    let mut name = String::new();
    let mut description = String::new();
    let mut available = true;
    for prop in obj.properties {
        match prop.key {
            pw::spa::sys::SPA_PARAM_PROFILE_index => {
                if let Value::Int(i) = prop.value {
                    index = u32::try_from(i).ok();
                }
            }
            pw::spa::sys::SPA_PARAM_PROFILE_name => {
                if let Value::String(s) = prop.value {
                    name = s;
                }
            }
            pw::spa::sys::SPA_PARAM_PROFILE_description => {
                if let Value::String(s) = prop.value {
                    description = s;
                }
            }
            pw::spa::sys::SPA_PARAM_PROFILE_available => {
                if let Value::Id(id) = prop.value {
                    available = id.0 != pw::spa::sys::SPA_PARAM_AVAILABILITY_no;
                }
            }
            _ => {}
        }
    }
    let index = index?;
    if description.is_empty() {
        description.clone_from(&name);
    }
    Some(crate::model::PwCardProfile {
        index,
        name,
        description,
        available,
    })
}

/// Result of parsing `SPA_PARAM_PROFILE_index` from a `ParamType::Profile` pod.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ActiveProfileIndex {
    /// No active profile (`-1`).
    None,
    /// Active profile index (`>= 0`).
    Index(u32),
}

/// Parses `SPA_PARAM_PROFILE_index` from a `ParamType::Profile` pod.
pub(super) fn parse_active_profile_index(pod: &Pod) -> Option<ActiveProfileIndex> {
    let Ok((_, Value::Object(obj))) = PodDeserializer::deserialize_any_from(pod.as_bytes()) else {
        return None;
    };
    for prop in obj.properties {
        if prop.key == pw::spa::sys::SPA_PARAM_PROFILE_index
            && let Value::Int(i) = prop.value
        {
            return Some(
                u32::try_from(i).map_or(ActiveProfileIndex::None, ActiveProfileIndex::Index),
            );
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_pod_roundtrips_gain_and_mute() {
        let bytes = build_volume_pod(Some(-6.0), Some(true), 2).unwrap();
        let pod = Pod::from_bytes(&bytes).unwrap();
        let (gain_db, muted) = parse_props_pod(pod);
        assert_eq!(muted, Some(true));
        let db = gain_db.unwrap();
        assert!((db - (-6.0)).abs() < 0.01, "expected ~-6.0 dB, got {db}");
    }

    #[test]
    fn volume_pod_handles_mute_only_update() {
        let bytes = build_volume_pod(None, Some(false), 2).unwrap();
        let pod = Pod::from_bytes(&bytes).unwrap();
        let (gain_db, muted) = parse_props_pod(pod);
        assert_eq!(gain_db, None);
        assert_eq!(muted, Some(false));
    }

    #[test]
    fn volume_pod_clamps_gain_to_max_ceiling() {
        let bytes = build_volume_pod(Some(1_000.0), None, 2).unwrap();
        let pod = Pod::from_bytes(&bytes).unwrap();
        let (gain_db, muted) = parse_props_pod(pod);
        assert_eq!(muted, None);
        let db = gain_db.unwrap();
        assert!(db.is_finite());
        assert!(
            (db - MAX_GAIN_DB).abs() < 0.01,
            "expected ~{MAX_GAIN_DB} dB, got {db}"
        );
    }
}
