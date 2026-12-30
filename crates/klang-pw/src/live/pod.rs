//! SPA Props, Profile, and Route pod serialization/deserialization for node volume, mute, and
//! device routing state.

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

pub(super) fn build_route_volume_pod(
    route_index: i32,
    route_device: i32,
    gain_db: Option<f32>,
    muted: Option<bool>,
    channels: usize,
) -> Result<Vec<u8>> {
    let mut props_properties = Vec::new();
    if let Some(m) = muted {
        props_properties.push(Property::new(pw::spa::sys::SPA_PROP_mute, Value::Bool(m)));
    }
    if let Some(db) = gain_db {
        let linear = db_to_linear(db);
        props_properties.push(Property::new(
            pw::spa::sys::SPA_PROP_channelVolumes,
            Value::ValueArray(ValueArray::Float(vec![linear; channels.max(1)])),
        ));
    }
    let props_obj = Object {
        type_: SpaTypes::ObjectParamProps.as_raw(),
        id: ParamType::Props.as_raw(),
        properties: props_properties,
    };
    let obj = Object {
        type_: SpaTypes::ObjectParamRoute.as_raw(),
        id: ParamType::Route.as_raw(),
        properties: vec![
            Property::new(pw::spa::sys::SPA_PARAM_ROUTE_index, Value::Int(route_index)),
            Property::new(
                pw::spa::sys::SPA_PARAM_ROUTE_device,
                Value::Int(route_device),
            ),
            Property::new(
                pw::spa::sys::SPA_PARAM_ROUTE_props,
                Value::Object(props_obj),
            ),
            Property::new(pw::spa::sys::SPA_PARAM_ROUTE_save, Value::Bool(true)),
        ],
    };
    let (cursor, _) = PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(obj))
        .map_err(|err| PwError::Backend(format!("failed to serialize SPA Route Pod: {err}")))?;
    Ok(cursor.into_inner())
}

fn parse_props_object(obj: &Object) -> (Option<f32>, Option<bool>) {
    let mut gain_db = None;
    let mut muted = None;
    for prop in &obj.properties {
        match prop.key {
            pw::spa::sys::SPA_PROP_mute => {
                if let Value::Bool(m) = prop.value {
                    muted = Some(m);
                }
            }
            pw::spa::sys::SPA_PROP_channelVolumes => {
                if let Value::ValueArray(ValueArray::Float(ref vols)) = prop.value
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

/// Parsed fields from a PipeWire `ParamType::Route` pod.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct ParsedRoute {
    pub(super) index: i32,
    pub(super) device: i32,
    pub(super) gain_db: Option<f32>,
    pub(super) muted: Option<bool>,
}

/// Parses route index, profile device index, and nested volume/mute props from a
/// `ParamType::Route` pod.
pub(super) fn parse_route_pod(pod: &Pod) -> Option<ParsedRoute> {
    let Ok((_, Value::Object(obj))) = PodDeserializer::deserialize_any_from(pod.as_bytes()) else {
        return None;
    };
    let mut index = None;
    let mut device = None;
    let mut gain_db = None;
    let mut muted = None;
    for prop in obj.properties {
        match prop.key {
            pw::spa::sys::SPA_PARAM_ROUTE_index => {
                if let Value::Int(i) = prop.value {
                    index = Some(i);
                }
            }
            pw::spa::sys::SPA_PARAM_ROUTE_device => {
                if let Value::Int(d) = prop.value {
                    device = Some(d);
                }
            }
            pw::spa::sys::SPA_PARAM_ROUTE_props => {
                if let Value::Object(ref props_obj) = prop.value {
                    (gain_db, muted) = parse_props_object(props_obj);
                }
            }
            _ => {}
        }
    }
    let (index, device) = (index?, device?);
    (index >= 0 && device >= 0).then_some(ParsedRoute {
        index,
        device,
        gain_db,
        muted,
    })
}

pub(super) fn parse_props_pod(pod: &Pod) -> (Option<f32>, Option<bool>) {
    let Ok((_, Value::Object(obj))) = PodDeserializer::deserialize_any_from(pod.as_bytes()) else {
        return (None, None);
    };
    parse_props_object(&obj)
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

    #[test]
    fn route_volume_pod_roundtrips_route_fields_and_props() {
        let bytes = build_route_volume_pod(3, 10, Some(-12.0), Some(true), 2).unwrap();
        let pod = Pod::from_bytes(&bytes).unwrap();
        let parsed = parse_route_pod(pod).expect("parsed route pod");
        assert_eq!(parsed.index, 3);
        assert_eq!(parsed.device, 10);
        assert_eq!(parsed.muted, Some(true));
        let db = parsed.gain_db.expect("route gain_db parsed");
        assert!((db - (-12.0)).abs() < 0.01, "expected ~-12.0 dB, got {db}");

        let (_, Value::Object(obj)) = PodDeserializer::deserialize_any_from(&bytes).unwrap() else {
            panic!("expected SPA Route object");
        };
        assert_eq!(obj.type_, SpaTypes::ObjectParamRoute.as_raw());
        assert_eq!(obj.id, ParamType::Route.as_raw());

        let mut saw_save = false;
        let mut saw_props = false;
        for prop in obj.properties {
            match prop.key {
                pw::spa::sys::SPA_PARAM_ROUTE_save => {
                    assert_eq!(prop.value, Value::Bool(true));
                    saw_save = true;
                }
                pw::spa::sys::SPA_PARAM_ROUTE_props => {
                    let Value::Object(props_obj) = prop.value else {
                        panic!("expected nested SPA Props object");
                    };
                    assert_eq!(props_obj.type_, SpaTypes::ObjectParamProps.as_raw());
                    assert_eq!(props_obj.id, ParamType::Props.as_raw());
                    let (mut mute, mut vols) = (None, None);
                    for p in props_obj.properties {
                        match p.key {
                            pw::spa::sys::SPA_PROP_mute => {
                                if let Value::Bool(m) = p.value {
                                    mute = Some(m);
                                }
                            }
                            pw::spa::sys::SPA_PROP_channelVolumes => {
                                if let Value::ValueArray(ValueArray::Float(v)) = p.value {
                                    vols = Some(v);
                                }
                            }
                            other => panic!("unexpected route prop key {other}"),
                        }
                    }
                    assert_eq!(mute, Some(true));
                    let vols = vols.expect("channelVolumes present");
                    assert_eq!(vols.len(), 2);
                    assert!((linear_to_db(vols[0]) - (-12.0)).abs() < 0.01);
                    assert!((linear_to_db(vols[1]) - (-12.0)).abs() < 0.01);
                    saw_props = true;
                }
                _ => {}
            }
        }
        assert!(saw_save, "expected SPA_PARAM_ROUTE_save = true");
        assert!(saw_props, "expected SPA_PARAM_ROUTE_props object");
    }

    #[test]
    fn route_volume_pod_handles_mute_only_update() {
        let bytes = build_route_volume_pod(0, 5, None, Some(false), 2).unwrap();
        let pod = Pod::from_bytes(&bytes).unwrap();
        assert_eq!(
            parse_route_pod(pod),
            Some(ParsedRoute {
                index: 0,
                device: 5,
                gain_db: None,
                muted: Some(false),
            })
        );

        let (_, Value::Object(obj)) = PodDeserializer::deserialize_any_from(&bytes).unwrap() else {
            panic!("expected SPA Route object");
        };
        let props_obj = obj
            .properties
            .into_iter()
            .find_map(|p| {
                if p.key == pw::spa::sys::SPA_PARAM_ROUTE_props
                    && let Value::Object(o) = p.value
                {
                    Some(o)
                } else {
                    None
                }
            })
            .expect("nested props object");
        assert_eq!(props_obj.properties.len(), 1);
        assert_eq!(props_obj.properties[0].key, pw::spa::sys::SPA_PROP_mute);
        assert_eq!(props_obj.properties[0].value, Value::Bool(false));
    }

    #[test]
    fn parse_route_pod_rejects_non_route_pod() {
        let bytes = build_profile_pod(1).unwrap();
        let pod = Pod::from_bytes(&bytes).unwrap();
        assert_eq!(parse_route_pod(pod), None);
    }

    #[test]
    fn parse_route_pod_rejects_negative_indices() {
        let bytes = build_route_volume_pod(-1, 0, None, Some(true), 2).unwrap();
        let pod = Pod::from_bytes(&bytes).unwrap();
        assert_eq!(parse_route_pod(pod), None);
    }

    #[test]
    fn parse_route_pod_handles_full_pipewire_route_object() {
        let props_obj = Object {
            type_: SpaTypes::ObjectParamProps.as_raw(),
            id: ParamType::Props.as_raw(),
            properties: vec![
                Property::new(pw::spa::sys::SPA_PROP_mute, Value::Bool(true)),
                Property::new(
                    pw::spa::sys::SPA_PROP_channelVolumes,
                    Value::ValueArray(ValueArray::Float(vec![0.5, 0.5])),
                ),
                Property::new(
                    pw::spa::sys::SPA_PROP_channelMap,
                    Value::ValueArray(ValueArray::Id(vec![
                        pw::spa::utils::Id(pw::spa::sys::SPA_AUDIO_CHANNEL_FL),
                        pw::spa::utils::Id(pw::spa::sys::SPA_AUDIO_CHANNEL_FR),
                    ])),
                ),
                Property::new(pw::spa::sys::SPA_PROP_latencyOffsetNsec, Value::Long(0)),
            ],
        };
        let route_obj = Object {
            type_: SpaTypes::ObjectParamRoute.as_raw(),
            id: ParamType::Route.as_raw(),
            properties: vec![
                Property::new(pw::spa::sys::SPA_PARAM_ROUTE_index, Value::Int(1)),
                Property::new(
                    pw::spa::sys::SPA_PARAM_ROUTE_direction,
                    Value::Id(pw::spa::utils::Id(pw::spa::sys::SPA_DIRECTION_OUTPUT)),
                ),
                Property::new(
                    pw::spa::sys::SPA_PARAM_ROUTE_name,
                    Value::String("analog-output".to_owned()),
                ),
                Property::new(
                    pw::spa::sys::SPA_PARAM_ROUTE_description,
                    Value::String("Analog Output".to_owned()),
                ),
                Property::new(pw::spa::sys::SPA_PARAM_ROUTE_priority, Value::Int(100)),
                Property::new(
                    pw::spa::sys::SPA_PARAM_ROUTE_available,
                    Value::Id(pw::spa::utils::Id(pw::spa::sys::SPA_PARAM_AVAILABILITY_yes)),
                ),
                Property::new(
                    pw::spa::sys::SPA_PARAM_ROUTE_info,
                    Value::Struct(vec![
                        Value::Int(1),
                        Value::String("route.hw-mute".to_owned()),
                        Value::String("true".to_owned()),
                    ]),
                ),
                Property::new(
                    pw::spa::sys::SPA_PARAM_ROUTE_profiles,
                    Value::ValueArray(ValueArray::Int(vec![2])),
                ),
                Property::new(pw::spa::sys::SPA_PARAM_ROUTE_device, Value::Int(5)),
                Property::new(
                    pw::spa::sys::SPA_PARAM_ROUTE_props,
                    Value::Object(props_obj),
                ),
                Property::new(
                    pw::spa::sys::SPA_PARAM_ROUTE_devices,
                    Value::ValueArray(ValueArray::Int(vec![5])),
                ),
                Property::new(pw::spa::sys::SPA_PARAM_ROUTE_save, Value::Bool(false)),
            ],
        };
        let (cursor, _) =
            PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(route_obj)).unwrap();
        let bytes = cursor.into_inner();
        let pod = Pod::from_bytes(&bytes).unwrap();
        let parsed = parse_route_pod(pod).expect("full route pod parsed");
        assert_eq!(parsed.index, 1);
        assert_eq!(parsed.device, 5);
        assert_eq!(parsed.muted, Some(true));
        let db = parsed.gain_db.expect("gain_db parsed");
        assert!((db - (-6.02)).abs() < 0.05, "expected ~-6.02 dB, got {db}");
    }
}
