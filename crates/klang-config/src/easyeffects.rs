//! EasyEffects preset discovery, DSP chain conversion, and profile migration.
//!
//! Converts EasyEffects JSON presets (`output/*.json`, `input/*.json`) and autoload device
//! mappings (`autoload/{output,input}/*.json`) into Klang [`DspSlotConfig`] chains,
//! [`EffectPresetConfig`]s, and [`ProfileConfig`] `device_fx` entries.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::autoeq::{AutoEqBand, AutoEqFilterKind, AutoEqProfile, MAX_AUTOEQ_BANDS};
use crate::error::{ConfigError, Result};
use crate::fs::{MAX_EASYEFFECTS_FILE_BYTES, read_bounded_string};
use crate::model::{DeviceFxConfig, DspSlotConfig, EffectPresetConfig, ProfileConfig};

/// EasyEffects signal direction (`output` for playback sinks, `input` for capture sources).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EasyEffectsDirection {
    /// Playback / sink pipeline (`output/*.json`).
    Output,
    /// Capture / source pipeline (`input/*.json`).
    Input,
}

impl EasyEffectsDirection {
    /// Returns the JSON root key and EasyEffects subdirectory name (`"output"` or `"input"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Output => "output",
            Self::Input => "input",
        }
    }
}

/// Discovered EasyEffects preset file on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EasyEffectsPresetRef {
    /// Preset display name (file stem without `.json`).
    pub name: String,
    /// Output (sink) or input (source) preset.
    pub direction: EasyEffectsDirection,
    /// Full path to the `.json` preset file.
    pub path: PathBuf,
}

/// Parsed EasyEffects device autoload mapping (`autoload/{output,input}/*.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EasyEffectsAutoload {
    /// PipeWire `node.name` (e.g. `"alsa_output.usb-headphones"`).
    pub device: String,
    /// Optional human-readable device description.
    pub device_description: Option<String>,
    /// Optional ALSA/PipeWire device profile name.
    pub device_profile: Option<String>,
    /// Name of the EasyEffects preset bound to this device.
    pub preset_name: String,
    /// Output (sink) or input (source) direction.
    pub direction: EasyEffectsDirection,
}

/// Result of scanning the local filesystem for EasyEffects configuration directories.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EasyEffectsDiscovery {
    /// Existing EasyEffects configuration root directories found.
    pub config_dirs: Vec<PathBuf>,
    /// Discovered output and input presets.
    pub presets: Vec<EasyEffectsPresetRef>,
    /// Discovered device autoload rules.
    pub autoloads: Vec<EasyEffectsAutoload>,
    /// Non-fatal warnings encountered while scanning.
    pub warnings: Vec<String>,
}

/// EasyEffects plugin instance that has no built-in Klang equivalent and was skipped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedEasyEffectsPlugin {
    /// Instance key from `plugins_order` (e.g. `"convolver#0"`).
    pub plugin_key: String,
    /// Normalized plugin type without `#<n>` suffix (e.g. `"convolver"`).
    pub plugin_type: String,
    /// Human-readable reason it was skipped.
    pub reason: String,
}

/// Converted Klang DSP chain and diagnostics produced from one EasyEffects preset JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EasyEffectsPresetConversion {
    /// Direction parsed from the preset (`output` or `input`).
    pub direction: EasyEffectsDirection,
    /// Ordered Klang DSP slots converted from supported EasyEffects plugins.
    pub dsp_chain: Vec<DspSlotConfig>,
    /// Unsupported plugins skipped during conversion.
    pub skipped_plugins: Vec<SkippedEasyEffectsPlugin>,
    /// Non-fatal conversion notes (e.g. split-channel EQ fallback, clamped parameter).
    pub warnings: Vec<String>,
}

/// Result of converting an entire EasyEffects config directory into Klang configs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EasyEffectsDirMigration {
    /// Generated Klang [`ProfileConfig`] containing `device_fx` entries for autoloaded devices.
    pub profile: ProfileConfig,
    /// Converted per-effect presets (`(effect, preset_name, preset)`).
    pub effect_presets: Vec<(String, String, EffectPresetConfig)>,
    /// Names of EasyEffects presets processed (`"output/<name>"` or `"input/<name>"`).
    pub migrated_presets: Vec<String>,
    /// PipeWire `node.name`s mapped into `profile.device_fx`.
    pub mapped_devices: Vec<String>,
    /// Unsupported plugins skipped across all converted presets.
    pub skipped_plugins: Vec<SkippedEasyEffectsPlugin>,
    /// Non-fatal migration warnings.
    pub warnings: Vec<String>,
}

/// Returns candidate EasyEffects configuration directories on Linux (EasyEffects v8+ XDG data,
/// legacy XDG config, and Flatpak).
pub fn default_easyeffects_dirs() -> Vec<PathBuf> {
    resolve_easyeffects_dirs(
        std::env::var_os("XDG_DATA_HOME").as_deref(),
        std::env::var_os("XDG_CONFIG_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
}

fn resolve_easyeffects_dirs(
    xdg_data_home: Option<&OsStr>,
    xdg_config_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let home_dir = home.filter(|v| !v.is_empty()).map(PathBuf::from);

    let mut push_unique = |path: PathBuf| {
        if !dirs.contains(&path) {
            dirs.push(path);
        }
    };

    // EasyEffects v8+ (Qt6) stores presets and autoloads in $XDG_DATA_HOME/easyeffects.
    if let Some(xdg) = xdg_data_home
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        push_unique(xdg.join("easyeffects"));
    } else if let Some(ref home_dir) = home_dir {
        push_unique(home_dir.join(".local/share/easyeffects"));
    }

    // Legacy EasyEffects (v7 / GTK4) stores presets in $XDG_CONFIG_HOME/easyeffects.
    if let Some(xdg) = xdg_config_home
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        push_unique(xdg.join("easyeffects"));
    } else if let Some(ref home_dir) = home_dir {
        push_unique(home_dir.join(".config").join("easyeffects"));
    }

    if let Some(ref home_dir) = home_dir {
        push_unique(home_dir.join(".var/app/com.github.wwmm.easyeffects/data/easyeffects"));
        push_unique(home_dir.join(".var/app/com.github.wwmm.easyeffects/config/easyeffects"));
    }
    dirs
}

/// Scans `dirs` (or [`default_easyeffects_dirs`] when `dirs` is empty) for EasyEffects presets
/// and autoload mappings.
pub fn discover_easyeffects(dirs: &[PathBuf]) -> EasyEffectsDiscovery {
    let candidates = if dirs.is_empty() {
        default_easyeffects_dirs()
    } else {
        dirs.to_vec()
    };

    let mut discovery = EasyEffectsDiscovery::default();
    for root in candidates {
        if !root.is_dir() {
            continue;
        }
        discovery.config_dirs.push(root.clone());
        scan_preset_dir(&root, EasyEffectsDirection::Output, &mut discovery);
        scan_preset_dir(&root, EasyEffectsDirection::Input, &mut discovery);
        scan_autoload_dir(&root, EasyEffectsDirection::Output, &mut discovery);
        scan_autoload_dir(&root, EasyEffectsDirection::Input, &mut discovery);
    }

    // Deduplicate preserving first-seen priority (v8+ data dirs precede legacy v7 config dirs).
    let mut seen_presets = std::collections::HashSet::new();
    discovery
        .presets
        .retain(|p| seen_presets.insert((p.direction, p.name.clone())));
    let mut seen_autoloads = std::collections::HashSet::new();
    discovery
        .autoloads
        .retain(|a| seen_autoloads.insert((a.direction, a.device.clone())));

    discovery
        .presets
        .sort_by(|a, b| (a.direction.as_str(), &a.name).cmp(&(b.direction.as_str(), &b.name)));
    discovery
        .autoloads
        .sort_by(|a, b| (a.direction.as_str(), &a.device).cmp(&(b.direction.as_str(), &b.device)));
    discovery
}

fn scan_preset_dir(
    root: &Path,
    direction: EasyEffectsDirection,
    discovery: &mut EasyEffectsDiscovery,
) {
    let dir = root.join(direction.as_str());
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return,
        Err(err) => {
            discovery
                .warnings
                .push(format!("failed to read {}: {err}", dir.display()));
            return;
        }
    };
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if !fs::metadata(&path).is_ok_and(|meta| meta.is_file()) {
            continue;
        }
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            discovery.presets.push(EasyEffectsPresetRef {
                name: stem.to_owned(),
                direction,
                path,
            });
        }
    }
}

fn scan_autoload_dir(
    root: &Path,
    direction: EasyEffectsDirection,
    discovery: &mut EasyEffectsDiscovery,
) {
    let dir = root.join("autoload").join(direction.as_str());
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return,
        Err(err) => {
            discovery
                .warnings
                .push(format!("failed to read {}: {err}", dir.display()));
            return;
        }
    };
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        match read_bounded_string(&path, MAX_EASYEFFECTS_FILE_BYTES) {
            Ok(raw) => match parse_easyeffects_autoload(&raw, direction) {
                Ok(autoload) => discovery.autoloads.push(autoload),
                Err(err) => discovery.warnings.push(format!(
                    "skipped malformed autoload {}: {err}",
                    path.display()
                )),
            },
            Err(err) => discovery
                .warnings
                .push(format!("failed to read {}: {err}", path.display())),
        }
    }
}

/// Parses an EasyEffects autoload `.json` file into an [`EasyEffectsAutoload`].
///
/// # Errors
/// Returns [`ConfigError::Validation`] if the JSON is invalid or missing `device` / `preset-name`.
pub fn parse_easyeffects_autoload(
    raw_json: &str,
    direction: EasyEffectsDirection,
) -> Result<EasyEffectsAutoload> {
    let root: Value = serde_json::from_str(raw_json).map_err(|err| {
        ConfigError::Validation(format!("invalid EasyEffects autoload JSON: {err}"))
    })?;
    let obj = root.as_object().ok_or_else(|| {
        ConfigError::Validation("EasyEffects autoload JSON must be an object".to_owned())
    })?;
    let device = obj
        .get("device")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ConfigError::Validation("EasyEffects autoload missing non-empty \"device\"".to_owned())
        })?
        .to_owned();
    let preset_name = obj
        .get("preset-name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ConfigError::Validation(
                "EasyEffects autoload missing non-empty \"preset-name\"".to_owned(),
            )
        })?
        .to_owned();
    let device_description = obj
        .get("device-description")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let device_profile = obj
        .get("device-profile")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);

    Ok(EasyEffectsAutoload {
        device,
        device_description,
        device_profile,
        preset_name,
        direction,
    })
}

/// Parses an EasyEffects preset `.json` string into a Klang DSP chain and migration report.
///
/// When `preferred_direction` is `None`, auto-detects `"output"` or `"input"` from the JSON root.
///
/// # Errors
/// Returns [`ConfigError::Validation`] if the JSON is malformed or contains neither `"output"`
/// nor `"input"`.
pub fn convert_easyeffects_preset(
    raw_json: &str,
    preferred_direction: Option<EasyEffectsDirection>,
) -> Result<EasyEffectsPresetConversion> {
    let root: Value = serde_json::from_str(raw_json).map_err(|err| {
        ConfigError::Validation(format!("invalid EasyEffects preset JSON: {err}"))
    })?;
    let root_obj = root.as_object().ok_or_else(|| {
        ConfigError::Validation("EasyEffects preset JSON root must be an object".to_owned())
    })?;

    let (direction, section) = select_preset_section(root_obj, preferred_direction)?;
    let order = extract_plugin_order(section);

    let mut dsp_chain = Vec::new();
    let mut skipped_plugins = Vec::new();
    let mut warnings = Vec::new();
    let mut slot_seq = 0_usize;

    for plugin_key in order {
        let plugin_type = normalize_plugin_type(&plugin_key);
        let Some(plugin_cfg) = section.get(&plugin_key).and_then(Value::as_object) else {
            warnings.push(format!(
                "plugin {plugin_key:?} listed in plugins_order has no settings object; skipped"
            ));
            continue;
        };

        let bypassed = json_flag(plugin_cfg, "bypass").unwrap_or(false);
        slot_seq += 1;
        let slot_id = format!("ee-{plugin_type}-{slot_seq}");

        let converted = match plugin_type {
            "equalizer" => convert_equalizer(plugin_cfg, &slot_id, &mut warnings).or_else(|| {
                skipped_plugins.push(SkippedEasyEffectsPlugin {
                    plugin_type: "equalizer".to_owned(),
                    plugin_key,
                    reason: "equalizer contained no convertible filter bands".to_owned(),
                });
                None
            }),
            "filter" => convert_single_filter(plugin_cfg, &slot_id, &mut warnings).or_else(|| {
                skipped_plugins.push(SkippedEasyEffectsPlugin {
                    plugin_type: "filter".to_owned(),
                    plugin_key,
                    reason: "unsupported EasyEffects filter mode".to_owned(),
                });
                None
            }),
            "compressor" => Some(convert_compressor(plugin_cfg, &slot_id)),
            "limiter" => Some(convert_limiter(plugin_cfg, &slot_id)),
            "gate" => Some(convert_gate(plugin_cfg, &slot_id)),
            "expander" => convert_expander(plugin_cfg, &slot_id, &mut warnings).or_else(|| {
                skipped_plugins.push(SkippedEasyEffectsPlugin {
                    plugin_type: "expander".to_owned(),
                    plugin_key,
                    reason: "upward expander mode is not supported (only downward mode maps to noise_gate)".to_owned(),
                });
                None
            }),
            "rnnoise" => Some(convert_rnnoise(plugin_cfg, &slot_id)),
            "deesser" => Some(convert_deesser(plugin_cfg, &slot_id)),
            "crossfeed" => Some(convert_crossfeed(plugin_cfg, &slot_id)),
            "level_meter" => {
                // Klang meters all nodes natively via telemetry.sock; skip silently with a note.
                warnings.push(format!(
                    "skipped {plugin_key:?}: Klang provides native metering on every node"
                ));
                None
            }
            other => {
                skipped_plugins.push(SkippedEasyEffectsPlugin {
                    plugin_key: plugin_key.clone(),
                    plugin_type: other.to_owned(),
                    reason: format!(
                        "no built-in Klang effect for EasyEffects plugin {other:?} (consider a CLAP/LV2 plugin)"
                    ),
                });
                None
            }
        };
        if let Some(mut slot) = converted {
            slot.bypassed = bypassed;
            dsp_chain.push(slot);
        }
    }

    Ok(EasyEffectsPresetConversion {
        direction,
        dsp_chain,
        skipped_plugins,
        warnings,
    })
}

/// Migrates all discovered EasyEffects presets and autoload device mappings from `dirs`
/// (or [`default_easyeffects_dirs`] when `dirs` is empty).
///
/// # Errors
/// Returns [`ConfigError::NotFound`] if no EasyEffects directories exist.
#[expect(
    clippy::too_many_lines,
    reason = "single migration pass collects warnings, presets, autoloads, and profile"
)]
pub fn migrate_easyeffects_dirs(dirs: &[PathBuf]) -> Result<EasyEffectsDirMigration> {
    let discovery = discover_easyeffects(dirs);
    if discovery.config_dirs.is_empty() {
        return Err(ConfigError::NotFound {
            kind: "easyeffects",
            name: dirs.first().map_or_else(
                || "default EasyEffects config directory".to_owned(),
                |p| p.display().to_string(),
            ),
        });
    }

    let mut warnings = discovery.warnings;
    let mut skipped_plugins = Vec::new();
    let mut migrated_presets = Vec::new();
    let mut effect_presets = Vec::new();
    let mut used_preset_names: BTreeSet<(String, String)> = BTreeSet::new();
    let mut converted_by_key: BTreeMap<(EasyEffectsDirection, String), Vec<DspSlotConfig>> =
        BTreeMap::new();

    for preset_ref in &discovery.presets {
        let raw = match read_bounded_string(&preset_ref.path, MAX_EASYEFFECTS_FILE_BYTES) {
            Ok(raw) => raw,
            Err(err) => {
                warnings.push(format!(
                    "failed to read preset {}: {err}",
                    preset_ref.path.display()
                ));
                continue;
            }
        };
        let converted = match convert_easyeffects_preset(&raw, Some(preset_ref.direction)) {
            Ok(c) => c,
            Err(err) => {
                warnings.push(format!(
                    "failed to convert preset {}/{}: {err}",
                    preset_ref.direction.as_str(),
                    preset_ref.name
                ));
                continue;
            }
        };

        migrated_presets.push(format!(
            "{}/{}",
            preset_ref.direction.as_str(),
            preset_ref.name
        ));
        for w in converted.warnings {
            warnings.push(format!("[{}] {w}", preset_ref.name));
        }
        skipped_plugins.extend(converted.skipped_plugins);

        let base_slug = format!(
            "ee-{}-{}",
            preset_ref.direction.as_str(),
            sanitize_slug(&preset_ref.name)
        );
        let mut per_effect_counts: BTreeMap<String, usize> = BTreeMap::new();
        for slot in &converted.dsp_chain {
            let count = per_effect_counts.entry(slot.effect.clone()).or_insert(0);
            *count += 1;
            let base_candidate = if *count == 1 {
                base_slug.clone()
            } else {
                format!("{base_slug}-{count}")
            };
            let mut preset_slug = base_candidate.clone();
            let mut collision = 1_usize;
            while !used_preset_names.insert((slot.effect.clone(), preset_slug.clone())) {
                collision += 1;
                preset_slug = format!("{base_candidate}-{collision}");
            }
            effect_presets.push((
                slot.effect.clone(),
                preset_slug,
                EffectPresetConfig {
                    effect: slot.effect.clone(),
                    description: Some(format!(
                        "Migrated from EasyEffects {} preset {:?}",
                        preset_ref.direction.as_str(),
                        preset_ref.name
                    )),
                    params: slot.params.clone(),
                },
            ));
        }

        converted_by_key.insert(
            (preset_ref.direction, preset_ref.name.clone()),
            converted.dsp_chain,
        );
    }

    let (device_fx, mapped_devices) =
        build_autoload_device_fx(&discovery.autoloads, &converted_by_key, &mut warnings);

    let profile = ProfileConfig {
        virtual_nodes: Vec::new(),
        rules: Vec::new(),
        patchbay_rules: Vec::new(),
        device_fx,
    };

    Ok(EasyEffectsDirMigration {
        profile,
        effect_presets,
        migrated_presets,
        mapped_devices,
        skipped_plugins,
        warnings,
    })
}

fn build_autoload_device_fx(
    autoloads: &[EasyEffectsAutoload],
    converted_by_key: &BTreeMap<(EasyEffectsDirection, String), Vec<DspSlotConfig>>,
    warnings: &mut Vec<String>,
) -> (Vec<DeviceFxConfig>, Vec<String>) {
    let mut device_fx = Vec::new();
    let mut mapped_devices = Vec::new();
    let mut seen_devices = std::collections::HashSet::new();

    for autoload in autoloads {
        if !seen_devices.insert(autoload.device.clone()) {
            warnings.push(format!(
                "duplicate EasyEffects autoload for device {:?}; keeping first mapping",
                autoload.device
            ));
            continue;
        }
        let Some(chain) = converted_by_key.get(&(autoload.direction, autoload.preset_name.clone()))
        else {
            warnings.push(format!(
                "autoload for device {:?} references missing preset {}/{}",
                autoload.device,
                autoload.direction.as_str(),
                autoload.preset_name
            ));
            continue;
        };
        if chain.is_empty() {
            warnings.push(format!(
                "autoload for device {:?} (preset {:?}) had no convertible Klang effects; skipped device_fx",
                autoload.device, autoload.preset_name
            ));
            continue;
        }
        mapped_devices.push(autoload.device.clone());
        device_fx.push(DeviceFxConfig {
            node_name: autoload.device.clone(),
            dsp_chain: chain.clone(),
        });
    }

    (device_fx, mapped_devices)
}

/// Converts an arbitrary preset name into a safe Klang slug (`[a-z0-9_-]+`).
pub fn sanitize_slug(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_dash = false;
    for ch in raw.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() || lower == '_' {
            out.push(lower);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "preset".to_owned()
    } else {
        out
    }
}

fn select_preset_section(
    root: &Map<String, Value>,
    preferred: Option<EasyEffectsDirection>,
) -> Result<(EasyEffectsDirection, &Map<String, Value>)> {
    if let Some(dir) = preferred {
        let key = dir.as_str();
        let section = root.get(key).and_then(Value::as_object).ok_or_else(|| {
            ConfigError::Validation(format!(
                "EasyEffects preset JSON does not contain an {key:?} object"
            ))
        })?;
        return Ok((dir, section));
    }
    if let Some(section) = root.get("output").and_then(Value::as_object) {
        return Ok((EasyEffectsDirection::Output, section));
    }
    if let Some(section) = root.get("input").and_then(Value::as_object) {
        return Ok((EasyEffectsDirection::Input, section));
    }
    Err(ConfigError::Validation(
        "EasyEffects preset JSON must contain an \"output\" or \"input\" object".to_owned(),
    ))
}

fn extract_plugin_order(section: &Map<String, Value>) -> Vec<String> {
    if let Some(arr) = section.get("plugins_order").and_then(Value::as_array) {
        let ordered: Vec<String> = arr
            .iter()
            .filter_map(Value::as_str)
            .map(ToOwned::to_owned)
            .collect();
        if !ordered.is_empty() {
            return ordered;
        }
    }
    // Fallback if plugins_order is omitted: iterate object keys that look like plugin configs.
    section
        .iter()
        .filter(|(k, v)| *k != "blocklist" && *k != "plugins_order" && v.is_object())
        .map(|(k, _)| k.clone())
        .collect()
}

fn normalize_plugin_type(plugin_key: &str) -> &str {
    plugin_key.split('#').next().unwrap_or(plugin_key)
}

fn convert_equalizer(
    cfg: &Map<String, Value>,
    slot_id: &str,
    warnings: &mut Vec<String>,
) -> Option<DspSlotConfig> {
    let input_gain = json_f32(cfg, "input-gain", 0.0);
    let output_gain = json_f32(cfg, "output-gain", 0.0);
    let preamp_db = (input_gain + output_gain).clamp(-24.0, 24.0);

    if json_flag(cfg, "split-channels").unwrap_or(false) {
        warnings.push(
            "equalizer has split-channels=true; Klang Parametric EQ is stereo-linked, using left channel bands"
                .to_owned(),
        );
    }

    let channel_obj = cfg
        .get("left")
        .and_then(Value::as_object)
        .or_else(|| cfg.get("right").and_then(Value::as_object))?;

    let mut indexed_bands: Vec<(usize, &Map<String, Value>)> = channel_obj
        .iter()
        .filter_map(|(key, val)| {
            let idx_str = key.strip_prefix("band")?;
            let idx = idx_str.parse::<usize>().ok()?;
            Some((idx, val.as_object()?))
        })
        .collect();
    indexed_bands.sort_by_key(|(idx, _)| *idx);

    let any_solo = indexed_bands
        .iter()
        .any(|(_, band)| json_flag(band, "solo").unwrap_or(false));
    if any_solo {
        warnings.push(
            "equalizer had soloed bands; only soloed bands were enabled in Klang Parametric EQ"
                .to_owned(),
        );
    }

    let mut bands = Vec::new();
    for (idx, band_obj) in indexed_bands {
        if bands.len() >= MAX_AUTOEQ_BANDS {
            warnings.push(format!(
                "equalizer exceeded {MAX_AUTOEQ_BANDS} bands; remaining bands truncated"
            ));
            break;
        }
        let raw_type = band_obj
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("Off");
        let kind = match raw_type {
            "Off" => continue,
            "Bell" => AutoEqFilterKind::Peaking,
            "Lo-shelf" | "Low-shelf" => AutoEqFilterKind::LowShelf,
            "Hi-shelf" | "High-shelf" => AutoEqFilterKind::HighShelf,
            "Lo-pass" | "Low-pass" => AutoEqFilterKind::LowPass,
            "Hi-pass" | "High-pass" => AutoEqFilterKind::HighPass,
            "Bandpass" => AutoEqFilterKind::BandPass,
            "Notch" => AutoEqFilterKind::Notch,
            other => {
                warnings.push(format!(
                    "equalizer band{idx} uses unsupported filter type {other:?}; skipped"
                ));
                continue;
            }
        };

        let freq_hz = json_f32(band_obj, "frequency", 1000.0).clamp(10.0, 22_000.0);
        let gain_db = json_f32(band_obj, "gain", 0.0).clamp(-30.0, 30.0);
        let q = json_f32(band_obj, "q", 0.707).clamp(0.05, 30.0);
        let muted = json_flag(band_obj, "mute").unwrap_or(false);
        let solo = json_flag(band_obj, "solo").unwrap_or(false);
        let enabled = if any_solo { solo && !muted } else { !muted };

        bands.push(AutoEqBand {
            enabled,
            kind,
            freq_hz,
            gain_db,
            q,
        });
    }

    if bands.is_empty() {
        return None;
    }

    let profile = AutoEqProfile { preamp_db, bands };
    let params = profile.to_params_table().ok()?;
    Some(DspSlotConfig {
        slot_id: slot_id.to_owned(),
        effect: "parametric_eq".to_owned(),
        bypassed: false,
        params,
    })
}

fn convert_single_filter(
    cfg: &Map<String, Value>,
    slot_id: &str,
    warnings: &mut Vec<String>,
) -> Option<DspSlotConfig> {
    let raw_mode = cfg
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("12dB/oct Lowpass");
    let mode_lower = raw_mode.to_ascii_lowercase();
    let kind = if mode_lower.contains("highpass") || mode_lower.contains("hi-pass") {
        AutoEqFilterKind::HighPass
    } else if mode_lower.contains("lowpass") || mode_lower.contains("lo-pass") {
        AutoEqFilterKind::LowPass
    } else if mode_lower.contains("bandpass") {
        AutoEqFilterKind::BandPass
    } else if mode_lower.contains("notch") || mode_lower.contains("bandreject") {
        AutoEqFilterKind::Notch
    } else {
        warnings.push(format!(
            "EasyEffects filter mode {raw_mode:?} has no direct Klang biquad mapping"
        ));
        return None;
    };

    let freq_hz = json_f32(cfg, "frequency", 100.0).clamp(10.0, 22_000.0);
    let q = json_f32(cfg, "resonance", 0.707).clamp(0.05, 30.0);
    let preamp_db =
        (json_f32(cfg, "input-gain", 0.0) + json_f32(cfg, "output-gain", 0.0)).clamp(-24.0, 24.0);

    let profile = AutoEqProfile {
        preamp_db,
        bands: vec![AutoEqBand {
            enabled: true,
            kind,
            freq_hz,
            gain_db: 0.0,
            q,
        }],
    };
    let params = profile.to_params_table().ok()?;
    Some(DspSlotConfig {
        slot_id: slot_id.to_owned(),
        effect: "parametric_eq".to_owned(),
        bypassed: false,
        params,
    })
}

fn convert_compressor(cfg: &Map<String, Value>, slot_id: &str) -> DspSlotConfig {
    let mut params = toml::Table::new();
    params.insert(
        "threshold_db".to_owned(),
        toml::Value::Float(f64::from(
            json_f32(cfg, "threshold", -18.0).clamp(-60.0, 0.0),
        )),
    );
    params.insert(
        "ratio".to_owned(),
        toml::Value::Float(f64::from(json_f32(cfg, "ratio", 4.0).clamp(1.0, 20.0))),
    );
    // EasyEffects stores knee in dB (sometimes negative, e.g. -6.0 dB); Klang expects [0.0, 24.0].
    let knee_db = json_f32(cfg, "knee", 6.0).abs().clamp(0.0, 24.0);
    params.insert("knee_db".to_owned(), toml::Value::Float(f64::from(knee_db)));
    params.insert(
        "attack_ms".to_owned(),
        toml::Value::Float(f64::from(json_f32(cfg, "attack", 10.0).clamp(0.1, 200.0))),
    );
    params.insert(
        "release_ms".to_owned(),
        toml::Value::Float(f64::from(
            json_f32(cfg, "release", 100.0).clamp(5.0, 2000.0),
        )),
    );
    params.insert(
        "makeup_db".to_owned(),
        toml::Value::Float(f64::from(json_f32(cfg, "makeup", 0.0).clamp(-12.0, 24.0))),
    );
    DspSlotConfig {
        slot_id: slot_id.to_owned(),
        effect: "compressor".to_owned(),
        bypassed: false,
        params,
    }
}

fn convert_limiter(cfg: &Map<String, Value>, slot_id: &str) -> DspSlotConfig {
    let ceiling_db = cfg
        .get("threshold")
        .or_else(|| cfg.get("limit"))
        .and_then(Value::as_f64)
        .map(f64_to_f32)
        .filter(|v| v.is_finite())
        .unwrap_or(-1.0)
        .clamp(-24.0, 0.0);
    let mut params = toml::Table::new();
    params.insert(
        "ceiling_db".to_owned(),
        toml::Value::Float(f64::from(ceiling_db)),
    );
    params.insert(
        "release_ms".to_owned(),
        toml::Value::Float(f64::from(json_f32(cfg, "release", 50.0).clamp(1.0, 500.0))),
    );
    DspSlotConfig {
        slot_id: slot_id.to_owned(),
        effect: "limiter".to_owned(),
        bypassed: false,
        params,
    }
}

fn convert_gate(cfg: &Map<String, Value>, slot_id: &str) -> DspSlotConfig {
    let threshold_db = cfg
        .get("attack-threshold")
        .or_else(|| cfg.get("curve-threshold"))
        .or_else(|| cfg.get("threshold"))
        .and_then(Value::as_f64)
        .map_or(-40.0_f32, f64_to_f32)
        .clamp(-80.0, 0.0);
    let attack_ms = json_f32(cfg, "attack", 2.0).clamp(0.1, 100.0);
    let hold_ms = json_f32(cfg, "hold", 40.0).clamp(0.0, 500.0);
    let release_ms = json_f32(cfg, "release", 120.0).clamp(5.0, 2000.0);
    let ratio = json_f32(cfg, "ratio", 6.0).clamp(1.0, 20.0);

    let mut params = toml::Table::new();
    params.insert(
        "threshold_db".to_owned(),
        toml::Value::Float(f64::from(threshold_db)),
    );
    params.insert("ratio".to_owned(), toml::Value::Float(f64::from(ratio)));
    params.insert(
        "attack_ms".to_owned(),
        toml::Value::Float(f64::from(attack_ms)),
    );
    params.insert("hold_ms".to_owned(), toml::Value::Float(f64::from(hold_ms)));
    params.insert(
        "release_ms".to_owned(),
        toml::Value::Float(f64::from(release_ms)),
    );
    DspSlotConfig {
        slot_id: slot_id.to_owned(),
        effect: "noise_gate".to_owned(),
        bypassed: false,
        params,
    }
}

fn convert_expander(
    cfg: &Map<String, Value>,
    slot_id: &str,
    warnings: &mut Vec<String>,
) -> Option<DspSlotConfig> {
    let mode = cfg
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("Downward");
    if !mode.eq_ignore_ascii_case("downward") {
        warnings.push(format!(
            "skipped {slot_id}: EasyEffects expander in {mode:?} mode has no built-in equivalent"
        ));
        return None;
    }
    Some(convert_gate(cfg, slot_id))
}

fn convert_rnnoise(cfg: &Map<String, Value>, slot_id: &str) -> DspSlotConfig {
    let vad_enabled = json_flag(cfg, "enable-vad").unwrap_or(true);
    let vad_threshold = if vad_enabled {
        // EasyEffects stores vad-thres in [0, 100] percent (or normalized [0, 1] in some presets).
        let raw = json_f32(cfg, "vad-thres", 50.0);
        if raw > 1.0 {
            (raw / 100.0).clamp(0.0, 1.0)
        } else {
            raw.clamp(0.0, 1.0)
        }
    } else {
        0.0
    };
    let mix = cfg
        .get("wet")
        .and_then(Value::as_f64)
        .filter(|db| db.is_finite())
        .map_or(1.0_f32, |db| {
            f64_to_f32(10.0_f64.powf(db / 20.0)).clamp(0.0, 1.0)
        });
    let mut params = toml::Table::new();
    params.insert(
        "vad_threshold".to_owned(),
        toml::Value::Float(f64::from(vad_threshold)),
    );
    params.insert("mix".to_owned(), toml::Value::Float(f64::from(mix)));
    DspSlotConfig {
        slot_id: slot_id.to_owned(),
        effect: "noise_suppression".to_owned(),
        bypassed: false,
        params,
    }
}

fn convert_deesser(cfg: &Map<String, Value>, slot_id: &str) -> DspSlotConfig {
    let freq_hz = cfg
        .get("f2-freq")
        .or_else(|| cfg.get("f1-freq"))
        .or_else(|| cfg.get("split-freq"))
        .and_then(Value::as_f64)
        .map(f64_to_f32)
        .filter(|v| v.is_finite())
        .unwrap_or(6500.0)
        .clamp(2000.0, 12_000.0);
    let threshold_db = json_f32(cfg, "threshold", -24.0).clamp(-60.0, 0.0);
    let ratio = json_f32(cfg, "ratio", 4.0).clamp(1.0, 12.0);
    let mut params = toml::Table::new();
    params.insert("freq_hz".to_owned(), toml::Value::Float(f64::from(freq_hz)));
    params.insert(
        "threshold_db".to_owned(),
        toml::Value::Float(f64::from(threshold_db)),
    );
    params.insert("ratio".to_owned(), toml::Value::Float(f64::from(ratio)));
    params.insert("max_reduction_db".to_owned(), toml::Value::Float(10.0));
    DspSlotConfig {
        slot_id: slot_id.to_owned(),
        effect: "de_esser".to_owned(),
        bypassed: false,
        params,
    }
}

fn convert_crossfeed(cfg: &Map<String, Value>, slot_id: &str) -> DspSlotConfig {
    let fcut_hz = json_f32(cfg, "fcut", 700.0).clamp(300.0, 2_000.0);
    let feed_db = json_f32(cfg, "feed", 4.5).clamp(1.0, 15.0);
    let mut params = toml::Table::new();
    params.insert("fcut_hz".to_owned(), toml::Value::Float(f64::from(fcut_hz)));
    params.insert("feed_db".to_owned(), toml::Value::Float(f64::from(feed_db)));
    DspSlotConfig {
        slot_id: slot_id.to_owned(),
        effect: "crossfeed".to_owned(),
        bypassed: false,
        params,
    }
}

fn json_f32(map: &Map<String, Value>, key: &str, default: f32) -> f32 {
    map.get(key)
        .and_then(Value::as_f64)
        .map(f64_to_f32)
        .filter(|v| v.is_finite())
        .unwrap_or(default)
}

#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "JSON numbers are parsed as f64 and converted to f32 audio DSP parameters"
)]
const fn f64_to_f32(v: f64) -> f32 {
    v as f32
}

fn json_flag(map: &Map<String, Value>, key: &str) -> Option<bool> {
    map.get(key).and_then(Value::as_bool)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_OUTPUT_PRESET: &str = r#"{
        "output": {
            "blocklist": [],
            "plugins_order": [
                "equalizer#0",
                "compressor#0",
                "convolver#0",
                "limiter#0"
            ],
            "equalizer#0": {
                "bypass": false,
                "input-gain": -4.5,
                "output-gain": 0.0,
                "split-channels": false,
                "left": {
                    "band0": {
                        "frequency": 105.0,
                        "gain": 5.5,
                        "mute": false,
                        "q": 0.71,
                        "solo": false,
                        "type": "Lo-shelf"
                    },
                    "band1": {
                        "frequency": 3200.0,
                        "gain": -2.4,
                        "mute": false,
                        "q": 1.8,
                        "solo": false,
                        "type": "Bell"
                    },
                    "band2": {
                        "frequency": 10000.0,
                        "gain": 0.0,
                        "mute": false,
                        "q": 0.7,
                        "solo": false,
                        "type": "Off"
                    }
                }
            },
            "compressor#0": {
                "bypass": true,
                "threshold": -20.0,
                "ratio": 3.5,
                "knee": -6.0,
                "attack": 15.0,
                "release": 150.0,
                "makeup": 2.0
            },
            "convolver#0": {
                "bypass": false
            },
            "limiter#0": {
                "bypass": false,
                "threshold": -1.5,
                "release": 40.0
            }
        }
    }"#;

    const SAMPLE_INPUT_PRESET: &str = r#"{
        "input": {
            "plugins_order": ["rnnoise#0", "filter#0", "gate#0", "deesser#0"],
            "rnnoise#0": {
                "bypass": false,
                "enable-vad": true,
                "vad-thres": 65.0
            },
            "filter#0": {
                "bypass": false,
                "mode": "12dB/oct Highpass",
                "frequency": 80.0,
                "resonance": 0.707
            },
            "gate#0": {
                "bypass": false,
                "curve-threshold": -42.0,
                "attack": 3.0,
                "hold": 50.0,
                "release": 140.0
            },
            "deesser#0": {
                "bypass": false,
                "f2-freq": 6800.0,
                "threshold": -22.0,
                "ratio": 4.5
            }
        }
    }"#;

    #[test]
    fn converts_output_and_input_easyeffects_presets() {
        let out = convert_easyeffects_preset(SAMPLE_OUTPUT_PRESET, None).unwrap();
        assert_eq!(out.direction, EasyEffectsDirection::Output);
        assert_eq!(out.dsp_chain.len(), 3);
        assert_eq!(out.dsp_chain[0].effect, "parametric_eq");
        assert!(!out.dsp_chain[0].bypassed);
        assert_eq!(out.dsp_chain[1].effect, "compressor");
        assert!(out.dsp_chain[1].bypassed);
        assert_eq!(out.dsp_chain[2].effect, "limiter");
        assert_eq!(out.skipped_plugins.len(), 1);
        assert_eq!(out.skipped_plugins[0].plugin_type, "convolver");

        let inp = convert_easyeffects_preset(SAMPLE_INPUT_PRESET, None).unwrap();
        assert_eq!(inp.direction, EasyEffectsDirection::Input);
        assert_eq!(inp.dsp_chain.len(), 4);
        assert_eq!(inp.dsp_chain[0].effect, "noise_suppression");
        assert_eq!(inp.dsp_chain[1].effect, "parametric_eq");
        assert_eq!(inp.dsp_chain[2].effect, "noise_gate");
        assert_eq!(inp.dsp_chain[3].effect, "de_esser");
        assert_eq!(inp.skipped_plugins.len(), 0);
    }

    #[test]
    fn migrates_easyeffects_directory_with_autoloads() {
        let dir = tempfile::tempdir().unwrap();
        let ee_root = dir.path().join("easyeffects");
        fs::create_dir_all(ee_root.join("output")).unwrap();
        fs::create_dir_all(ee_root.join("input")).unwrap();
        fs::create_dir_all(ee_root.join("autoload/output")).unwrap();
        fs::create_dir_all(ee_root.join("autoload/input")).unwrap();

        fs::write(ee_root.join("output/HD 650.json"), SAMPLE_OUTPUT_PRESET).unwrap();
        fs::write(
            ee_root.join("input/Broadcast Mic.json"),
            SAMPLE_INPUT_PRESET,
        )
        .unwrap();
        fs::write(
            ee_root.join("autoload/output/alsa_output.usb-dac.json"),
            r#"{"device":"alsa_output.usb-dac","preset-name":"HD 650"}"#,
        )
        .unwrap();
        fs::write(
            ee_root.join("autoload/input/alsa_input.usb-mic.json"),
            r#"{"device":"alsa_input.usb-mic","preset-name":"Broadcast Mic"}"#,
        )
        .unwrap();

        let migrated = migrate_easyeffects_dirs(&[ee_root]).unwrap();
        assert_eq!(migrated.migrated_presets.len(), 2);
        assert_eq!(migrated.profile.device_fx.len(), 2);
        assert!(migrated.profile.validate().is_ok());
        assert_eq!(migrated.mapped_devices.len(), 2);
        assert_ne!(migrated.effect_presets.len(), 0);
    }

    #[test]
    fn migrate_generates_unique_direction_scoped_preset_names() {
        let dir = tempfile::tempdir().unwrap();
        let ee_root = dir.path().join("easyeffects");
        fs::create_dir_all(ee_root.join("output")).unwrap();
        fs::create_dir_all(ee_root.join("input")).unwrap();
        fs::write(ee_root.join("output/HD 650.json"), SAMPLE_OUTPUT_PRESET).unwrap();
        fs::write(ee_root.join("output/HD-650.json"), SAMPLE_OUTPUT_PRESET).unwrap();
        fs::write(ee_root.join("output/Shared.json"), SAMPLE_OUTPUT_PRESET).unwrap();
        fs::write(ee_root.join("input/Shared.json"), SAMPLE_INPUT_PRESET).unwrap();

        let migrated = migrate_easyeffects_dirs(&[ee_root]).unwrap();
        let mut keys = BTreeSet::new();
        for (effect, name, _) in &migrated.effect_presets {
            assert!(
                keys.insert((effect.clone(), name.clone())),
                "duplicate migrated preset {effect}/{name}"
            );
        }
        let parametric_names: BTreeSet<&str> = migrated
            .effect_presets
            .iter()
            .filter(|(effect, _, _)| effect.as_str() == "parametric_eq")
            .map(|(_, name, _)| name.as_str())
            .collect();
        for expected in [
            "ee-output-hd-650",
            "ee-output-hd-650-2",
            "ee-output-shared",
            "ee-input-shared",
        ] {
            assert!(
                parametric_names.contains(expected),
                "missing {expected}; got {parametric_names:?}"
            );
        }
    }

    #[test]
    fn sanitize_slug_handles_spaces_and_symbols() {
        assert_eq!(sanitize_slug("HD 650 (Harman)"), "hd-650-harman");
        assert_eq!(sanitize_slug("  ---  "), "preset");
    }

    #[test]
    fn resolve_easyeffects_dirs_includes_xdg_data_and_config_and_flatpak() {
        let custom = resolve_easyeffects_dirs(
            Some(OsStr::new("/data")),
            Some(OsStr::new("/cfg")),
            Some(OsStr::new("/home/alice")),
        );
        assert_eq!(
            custom,
            vec![
                PathBuf::from("/data/easyeffects"),
                PathBuf::from("/cfg/easyeffects"),
                PathBuf::from("/home/alice/.var/app/com.github.wwmm.easyeffects/data/easyeffects"),
                PathBuf::from(
                    "/home/alice/.var/app/com.github.wwmm.easyeffects/config/easyeffects"
                ),
            ]
        );

        let fallback = resolve_easyeffects_dirs(None, None, Some(OsStr::new("/home/alice")));
        assert_eq!(
            fallback,
            vec![
                PathBuf::from("/home/alice/.local/share/easyeffects"),
                PathBuf::from("/home/alice/.config/easyeffects"),
                PathBuf::from("/home/alice/.var/app/com.github.wwmm.easyeffects/data/easyeffects"),
                PathBuf::from(
                    "/home/alice/.var/app/com.github.wwmm.easyeffects/config/easyeffects"
                ),
            ]
        );
    }

    #[test]
    fn converts_downward_expander_and_warns_on_upward() {
        let raw = r#"{
            "input": {
                "plugins_order": ["expander#0", "expander#1"],
                "expander#0": {
                    "bypass": false,
                    "mode": "Downward",
                    "threshold": -36.0,
                    "ratio": 3.0,
                    "attack": 5.0,
                    "release": 100.0
                },
                "expander#1": {
                    "bypass": false,
                    "mode": "Upward",
                    "threshold": -24.0,
                    "ratio": 2.0
                }
            }
        }"#;
        let converted = convert_easyeffects_preset(raw, None).unwrap();
        assert_eq!(converted.dsp_chain.len(), 1);
        assert_eq!(converted.dsp_chain[0].effect, "noise_gate");
        assert_eq!(converted.skipped_plugins.len(), 1);
        assert_eq!(converted.skipped_plugins[0].plugin_type, "expander");
        assert_eq!(converted.warnings.len(), 1);
    }
}
