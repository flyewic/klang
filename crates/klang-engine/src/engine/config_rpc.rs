//! RPC handlers for the `config.*` namespace (settings export/import & EasyEffects migration).

use std::collections::BTreeMap;
use std::path::PathBuf;

use klang_config::{
    EasyEffectsDirection as CfgEeDirection, EffectPresetConfig, ProfileConfig, SettingsBundle,
    SettingsImportMode as CfgImportMode, convert_easyeffects_preset, discover_easyeffects,
    migrate_easyeffects_dirs, sanitize_slug, validate_slug,
};
use klang_protocol::{
    ClientSource, Decibels, DiscoverEasyEffectsParams, DspEffectParams, DspSlot,
    EasyEffectsAutoloadInfo, EasyEffectsDirection, EasyEffectsDiscoveryResult,
    EasyEffectsPresetInfo, EventNotification, EventTopic, GlobalSettings,
    ImportEasyEffectsPresetParams, ImportEasyEffectsPresetResult, ImportProfileParams,
    MigrateEasyEffectsParams, MigrateEasyEffectsResult, ProfileNameParams, ProfileSummary,
    RpcError, RpcErrorCode, SettingsExportResult, SettingsImportMode, SettingsImportParams,
    SettingsImportResult, SkippedEasyEffectsPluginInfo, UpdateGlobalSettingsParams,
    methods::method,
};
use serde_json::Value;

use super::convert::{
    dsp_slot_from_config, make_event, map_cfg_err, parse_optional_params, parse_params, to_ok,
};
use super::reconcile::GainClampOutcome;
use super::{GainCeilingPolicy, KlangEngine};

type RpcResult = Result<(Value, Vec<EventNotification>), RpcError>;

impl KlangEngine {
    pub(super) fn dispatch_config(
        &mut self,
        source: ClientSource,
        method_name: &str,
        params: Value,
    ) -> RpcResult {
        match method_name {
            method::CONFIG_GET => to_ok(&global_settings_from_config(&self.global), Vec::new()),
            method::CONFIG_UPDATE => {
                let p: UpdateGlobalSettingsParams = parse_params(params)?;
                self.handle_config_update(source, p)
            }
            method::CONFIG_EXPORT => self.handle_config_export(),
            method::CONFIG_IMPORT => {
                let p: SettingsImportParams = parse_params(params)?;
                self.handle_config_import(source, &p)
            }
            method::CONFIG_EXPORT_PROFILE => {
                let p: ProfileNameParams = parse_params(params)?;
                let rendered = self
                    .store
                    .export_profile_toml(&p.name)
                    .map_err(map_cfg_err)?;
                to_ok(&rendered, Vec::new())
            }
            method::CONFIG_IMPORT_PROFILE => {
                let p: ImportProfileParams = parse_params(params)?;
                self.handle_config_import_profile(source, p)
            }
            method::CONFIG_EASYEFFECTS_DISCOVER => {
                let p: DiscoverEasyEffectsParams = parse_optional_params(params)?;
                self.handle_easyeffects_discover(&p)
            }
            method::CONFIG_EASYEFFECTS_IMPORT_PRESET => {
                let p: ImportEasyEffectsPresetParams = parse_params(params)?;
                self.handle_easyeffects_import_preset(source, p)
            }
            method::CONFIG_EASYEFFECTS_MIGRATE => {
                let p: MigrateEasyEffectsParams = parse_optional_params(params)?;
                self.handle_easyeffects_migrate(source, p)
            }
            _ => Err(RpcError::new(
                RpcErrorCode::METHOD_NOT_FOUND,
                format!("unknown method {method_name:?}"),
            )),
        }
    }

    fn handle_config_update(
        &mut self,
        source: ClientSource,
        p: UpdateGlobalSettingsParams,
    ) -> RpcResult {
        let mut next = self.global.clone();
        if let Some(default_profile) = p.default_profile {
            validate_slug("profile", &default_profile).map_err(map_cfg_err)?;
            next.default_profile = default_profile;
        }
        if let Some(max_gain_db) = p.max_gain_db {
            next.max_gain_db = max_gain_db;
        }
        if let Some(undo_limit) = p.undo_limit {
            next.undo_limit = undo_limit;
        }
        if let Some(telemetry_fps) = p.telemetry_fps {
            next.telemetry_fps = telemetry_fps;
        }
        if let Some(remember_app_routes) = p.remember_app_routes {
            next.remember_app_routes = remember_app_routes;
        }
        if let Some(auto_save) = p.auto_save {
            next.auto_save = auto_save;
        }
        next.validate().map_err(map_cfg_err)?;
        let old_max_gain_db = self.global.max_gain_db;
        let old_undo_limit = self.global.undo_limit;
        self.store.save_global(&next).map_err(map_cfg_err)?;
        self.global = next;
        self.dirty_global = false;
        if self.global.undo_limit != old_undo_limit {
            self.history.set_limit(self.global.undo_limit);
        }
        let ceiling_changed = self.global.max_gain_db.to_bits() != old_max_gain_db.to_bits();
        let lowered_ceiling = self.global.max_gain_db < old_max_gain_db;
        let clamp_outcome = if ceiling_changed {
            self.clamp_state_to_gain_ceiling()
        } else {
            GainClampOutcome::default()
        };
        if lowered_ceiling || clamp_outcome.any_changed() {
            self.mark_profile_dirty();
        }
        let settings = global_settings_from_config(&self.global);
        let rev = self.bump_revision();
        let mut events = vec![make_event(
            rev,
            EventTopic::Status,
            source,
            serde_json::to_value(&settings).unwrap_or(Value::Null),
        )];
        events.extend(gain_clamp_events(source, rev, clamp_outcome));
        to_ok(&settings, events)
    }

    fn handle_config_export(&self) -> RpcResult {
        let toml = self.store.export_bundle_toml().map_err(map_cfg_err)?;
        to_ok(&SettingsExportResult { toml }, Vec::new())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "imports global/devices config, reapplies gain ceiling and undo limit, and reloads active profile"
    )]
    fn handle_config_import(
        &mut self,
        source: ClientSource,
        p: &SettingsImportParams,
    ) -> RpcResult {
        let mode = match p.mode {
            SettingsImportMode::Merge => CfgImportMode::Merge,
            SettingsImportMode::Replace => CfgImportMode::Replace,
        };
        let bundle = SettingsBundle::from_toml_str(&p.toml).map_err(map_cfg_err)?;
        let old_global = self.global.clone();
        let target_max_gain_db = bundle
            .global
            .as_ref()
            .map_or(old_global.max_gain_db, |g| g.max_gain_db);
        let will_lower_ceiling = target_max_gain_db < old_global.max_gain_db;
        if p.reload_active_profile
            && !will_lower_ceiling
            && let Some(active) = &self.state.active_profile
            && let Some(profile) = bundle.profiles.get(active)
        {
            let target_ceiling = target_max_gain_db.min(Decibels::HARD_MAX_GAIN.get());
            validate_profile_against_ceiling(profile, target_ceiling)?;
        }

        let report = self
            .store
            .import_bundle(&bundle, mode)
            .map_err(map_cfg_err)?;

        if report.global_updated {
            self.global = self.store.load_global().map_err(map_cfg_err)?;
        }
        if report.devices_updated {
            self.devices = self.store.load_devices().map_err(map_cfg_err)?;
            drop(self.apply_routing_rules());
        }
        let global_changed = report.global_updated && self.global != old_global;
        if self.global.undo_limit != old_global.undo_limit {
            self.history.set_limit(self.global.undo_limit);
        }
        let lowered_ceiling = self.global.max_gain_db < old_global.max_gain_db;
        let ceiling_changed = self.global.max_gain_db.to_bits() != old_global.max_gain_db.to_bits();

        if p.mode == SettingsImportMode::Replace {
            if let Some(active) = &self.state.active_profile
                && !report.profiles_imported.contains(active)
            {
                self.state.active_profile = None;
            }
            self.profile_leases
                .retain(|l| report.profiles_imported.contains(&l.profile));
            if let Some(base) = &mut self.lease_base_state
                && let Some(base_active) = &base.active_profile
                && !report.profiles_imported.contains(base_active)
            {
                base.active_profile = None;
            }
        }

        let mut events = Vec::new();
        if p.reload_active_profile
            && let Some(active) = self.state.active_profile.clone()
            && report.profiles_imported.contains(&active)
        {
            let profile = self.store.load_profile(&active).map_err(map_cfg_err)?;
            let policy = if lowered_ceiling {
                GainCeilingPolicy::Clamp
            } else {
                GainCeilingPolicy::Reject
            };
            let mut clamp_outcome = if ceiling_changed {
                self.clamp_state_to_gain_ceiling()
            } else {
                GainClampOutcome::default()
            };
            let (_, mut reload_events) = self.mutate(
                source,
                format!("Reload imported profile {active:?}"),
                None,
                EventTopic::Profile,
                |engine| {
                    engine.apply_profile_config(Some(active.clone()), &profile, policy)?;
                    Ok(Value::Null)
                },
            )?;
            events.append(&mut reload_events);
            if ceiling_changed {
                let post = self.clamp_state_to_gain_ceiling();
                clamp_outcome.mixer_changed |= post.mixer_changed;
                clamp_outcome.dsp_changed |= post.dsp_changed;
            }
            if lowered_ceiling || clamp_outcome.any_changed() {
                self.mark_profile_dirty();
            }
            let rev = self.revision();
            if global_changed {
                let settings = global_settings_from_config(&self.global);
                events.push(make_event(
                    rev,
                    EventTopic::Status,
                    source,
                    serde_json::to_value(&settings).unwrap_or(Value::Null),
                ));
            }
            events.extend(gain_clamp_events(source, rev, clamp_outcome));
        } else {
            let clamp_outcome = if ceiling_changed {
                self.clamp_state_to_gain_ceiling()
            } else {
                GainClampOutcome::default()
            };
            if lowered_ceiling || clamp_outcome.any_changed() {
                self.mark_profile_dirty();
            }
            let rev = self.bump_revision();
            if global_changed {
                let settings = global_settings_from_config(&self.global);
                events.push(make_event(
                    rev,
                    EventTopic::Status,
                    source,
                    serde_json::to_value(&settings).unwrap_or(Value::Null),
                ));
            }
            events.extend(gain_clamp_events(source, rev, clamp_outcome));
            events.push(make_event(
                rev,
                EventTopic::Profile,
                source,
                serde_json::json!({
                    "imported_profiles": report.profiles_imported,
                    "imported_presets": report.presets_imported,
                }),
            ));
        }
        let result = SettingsImportResult {
            global_updated: report.global_updated,
            midi_updated: report.midi_updated,
            devices_updated: report.devices_updated,
            profiles_imported: report.profiles_imported,
            presets_imported: report.presets_imported,
            warnings: report.warnings,
        };
        to_ok(&result, events)
    }

    fn handle_config_import_profile(
        &mut self,
        source: ClientSource,
        p: ImportProfileParams,
    ) -> RpcResult {
        let profile = self
            .store
            .import_profile_toml(&p.name, &p.toml)
            .map_err(map_cfg_err)?;

        let events = if p.load {
            if self.global.auto_save && self.dirty_profile {
                self.flush_autosave();
            }
            let (_, evts) = self.mutate(
                source,
                format!("Import and load profile {:?}", p.name),
                None,
                EventTopic::Profile,
                |engine| {
                    engine.apply_profile_config(
                        Some(p.name.clone()),
                        &profile,
                        GainCeilingPolicy::Reject,
                    )?;
                    Ok(Value::Null)
                },
            )?;
            self.dirty_profile = false;
            self.remember_active_profile(&p.name);
            evts
        } else {
            let rev = self.bump_revision();
            vec![make_event(
                rev,
                EventTopic::Profile,
                source,
                serde_json::json!({ "imported_profile": p.name }),
            )]
        };

        let summary = ProfileSummary {
            active: self.state.active_profile.as_deref() == Some(p.name.as_str()),
            name: p.name,
        };
        to_ok(&summary, events)
    }

    fn handle_easyeffects_import_preset(
        &mut self,
        source: ClientSource,
        p: ImportEasyEffectsPresetParams,
    ) -> RpcResult {
        let preferred = p.direction.map(to_cfg_ee_dir);
        let converted = convert_easyeffects_preset(&p.contents, preferred).map_err(map_cfg_err)?;

        let mut slots = Vec::with_capacity(converted.dsp_chain.len());
        for slot_cfg in &converted.dsp_chain {
            let slot = dsp_slot_from_config(slot_cfg)?;
            if p.target.is_some()
                && let DspEffectParams::ParametricEq { preamp_db, .. } = &slot.effect
            {
                self.check_gain_ceiling(*preamp_db)?;
            }
            slots.push(slot);
        }

        let mut saved_presets = Vec::new();
        if let Some(prefix) = p.save_presets_prefix.as_deref() {
            let base_slug = sanitize_slug(prefix);
            let mut per_effect_counts: BTreeMap<&str, usize> = BTreeMap::new();
            for slot_cfg in &converted.dsp_chain {
                let count = per_effect_counts
                    .entry(slot_cfg.effect.as_str())
                    .or_insert(0);
                *count += 1;
                let preset_name = if *count == 1 {
                    base_slug.clone()
                } else {
                    format!("{base_slug}-{count}")
                };
                let preset = EffectPresetConfig {
                    effect: slot_cfg.effect.clone(),
                    description: Some(format!("Imported from EasyEffects ({prefix})")),
                    params: slot_cfg.params.clone(),
                };
                self.store
                    .save_preset(&slot_cfg.effect, &preset_name, &preset)
                    .map_err(map_cfg_err)?;
                saved_presets.push(format!("{}/{preset_name}", slot_cfg.effect));
            }
        }

        let mut events = Vec::new();
        let applied_slots = if let Some(target) = p.target {
            let replace_chain = p.replace_chain;
            let slots_to_apply = slots;
            let (val, mut mut_events) = self.mutate(
                source,
                format!("Import EasyEffects preset on {target}"),
                None,
                EventTopic::Dsp,
                |engine| engine.op_apply_imported_slots(&target, slots_to_apply, replace_chain),
            )?;
            events.append(&mut mut_events);
            serde_json::from_value::<Vec<DspSlot>>(val).unwrap_or_default()
        } else {
            if !saved_presets.is_empty() {
                let rev = self.bump_revision();
                events.push(make_event(
                    rev,
                    EventTopic::Dsp,
                    source,
                    serde_json::json!({ "saved_presets": saved_presets }),
                ));
            }
            slots
        };

        let result = ImportEasyEffectsPresetResult {
            direction: from_cfg_ee_dir(converted.direction),
            slots: applied_slots,
            saved_presets,
            skipped_plugins: converted
                .skipped_plugins
                .into_iter()
                .map(map_skipped_plugin)
                .collect(),
            warnings: converted.warnings,
        };
        to_ok(&result, events)
    }

    fn handle_easyeffects_migrate(
        &mut self,
        source: ClientSource,
        p: MigrateEasyEffectsParams,
    ) -> RpcResult {
        let profile_name = p.profile_name.unwrap_or_else(|| "easyeffects".to_owned());
        validate_slug("profile", &profile_name).map_err(map_cfg_err)?;

        let dirs = self.resolve_easyeffects_dirs(p.path.as_deref())?;
        let migrated = migrate_easyeffects_dirs(&dirs).map_err(map_cfg_err)?;

        let mut saved_presets = Vec::new();
        if p.save_presets {
            for (effect, name, preset) in &migrated.effect_presets {
                self.store
                    .save_preset(effect, name, preset)
                    .map_err(map_cfg_err)?;
                saved_presets.push(format!("{effect}/{name}"));
            }
        }

        self.store
            .save_profile(&profile_name, &migrated.profile)
            .map_err(map_cfg_err)?;

        let mut events = Vec::new();
        let mut profile_loaded = false;
        if p.load_profile {
            if self.global.auto_save && self.dirty_profile {
                self.flush_autosave();
            }
            let (_, mut load_events) = self.mutate(
                source,
                format!("Load migrated EasyEffects profile {profile_name:?}"),
                None,
                EventTopic::Profile,
                |engine| {
                    engine.apply_profile_config(
                        Some(profile_name.clone()),
                        &migrated.profile,
                        GainCeilingPolicy::Reject,
                    )?;
                    Ok(Value::Null)
                },
            )?;
            self.dirty_profile = false;
            self.remember_active_profile(&profile_name);
            events.append(&mut load_events);
            profile_loaded = true;
        } else {
            let rev = self.bump_revision();
            events.push(make_event(
                rev,
                EventTopic::Profile,
                source,
                serde_json::json!({
                    "migrated_easyeffects_profile": profile_name,
                    "saved_presets": saved_presets.len(),
                }),
            ));
        }

        let result = MigrateEasyEffectsResult {
            profile_name,
            profile_saved: true,
            profile_loaded,
            migrated_presets: migrated.migrated_presets,
            mapped_devices: migrated.mapped_devices,
            saved_presets,
            skipped_plugins: migrated
                .skipped_plugins
                .into_iter()
                .map(map_skipped_plugin)
                .collect(),
            warnings: migrated.warnings,
        };
        to_ok(&result, events)
    }

    fn handle_easyeffects_discover(&self, p: &DiscoverEasyEffectsParams) -> RpcResult {
        let dirs = self.resolve_easyeffects_dirs(p.path.as_deref())?;
        let found = discover_easyeffects(&dirs);
        let result = EasyEffectsDiscoveryResult {
            config_dirs: found
                .config_dirs
                .into_iter()
                .map(|d| d.display().to_string())
                .collect(),
            presets: found
                .presets
                .into_iter()
                .map(|item| EasyEffectsPresetInfo {
                    name: item.name,
                    direction: from_cfg_ee_dir(item.direction),
                    path: item.path.display().to_string(),
                })
                .collect(),
            autoloads: found
                .autoloads
                .into_iter()
                .map(|rule| EasyEffectsAutoloadInfo {
                    device: rule.device,
                    device_description: rule.device_description,
                    device_profile: rule.device_profile,
                    preset_name: rule.preset_name,
                    direction: from_cfg_ee_dir(rule.direction),
                })
                .collect(),
            warnings: found.warnings,
        };
        to_ok(&result, Vec::new())
    }

    fn resolve_easyeffects_dirs(&self, path: Option<&str>) -> Result<Vec<PathBuf>, RpcError> {
        let Some(raw) = path else {
            return Ok(Vec::new());
        };
        if raw.trim().is_empty() {
            return Err(RpcError::new(
                RpcErrorCode::INVALID_PARAMS,
                "EasyEffects path must not be empty",
            ));
        }
        let canonical = std::fs::canonicalize(raw).map_err(|err| {
            RpcError::new(
                RpcErrorCode::INVALID_PARAMS,
                format!("EasyEffects path {raw:?} is not accessible: {err}"),
            )
        })?;
        let metadata = std::fs::metadata(&canonical).map_err(|err| {
            RpcError::new(
                RpcErrorCode::INVALID_PARAMS,
                format!(
                    "EasyEffects path {} is not accessible: {err}",
                    canonical.display()
                ),
            )
        })?;
        if !metadata.is_dir() {
            return Err(RpcError::new(
                RpcErrorCode::INVALID_PARAMS,
                format!(
                    "EasyEffects path {} must be a directory",
                    canonical.display()
                ),
            ));
        }
        let roots = self.easyeffects_roots();
        let allowed = roots
            .iter()
            .any(|root| std::fs::canonicalize(root).is_ok_and(|root| canonical.starts_with(root)));
        if !allowed {
            return Err(RpcError::new(
                RpcErrorCode::INVALID_PARAMS,
                format!(
                    "EasyEffects path {} must be inside a standard EasyEffects directory",
                    canonical.display()
                ),
            ));
        }
        Ok(vec![canonical])
    }

    #[cfg_attr(
        not(test),
        expect(
            clippy::unused_self,
            reason = "reads test-only root overrides stored on the engine"
        )
    )]
    fn easyeffects_roots(&self) -> Vec<PathBuf> {
        #[cfg(test)]
        if let Some(roots) = &self.easyeffects_roots_override {
            return roots.clone();
        }
        klang_config::default_easyeffects_dirs()
    }

    /// Overrides the allowed EasyEffects roots for headless tests.
    #[cfg(test)]
    pub(crate) fn set_easyeffects_roots_for_test(&mut self, roots: Vec<PathBuf>) {
        self.easyeffects_roots_override = Some(roots);
    }

    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "replace_chain mirrors ImportEasyEffectsPresetParams.replace_chain"
    )]
    fn op_apply_imported_slots(
        &mut self,
        target: &str,
        slots: Vec<DspSlot>,
        replace_chain: bool,
    ) -> Result<Value, RpcError> {
        let mut allocated = Vec::with_capacity(slots.len());
        for mut slot in slots {
            self.check_dsp_effect_gain_ceiling(&slot.effect)?;
            slot.slot_id = self.alloc_slot_id();
            allocated.push(slot);
        }
        let chain = self.dsp_chain_mut(target)?;
        if replace_chain {
            chain.clone_from(&allocated);
        } else {
            chain.extend(allocated.iter().cloned());
        }
        serde_json::to_value(&allocated)
            .map_err(|err| RpcError::new(RpcErrorCode::INTERNAL_ERROR, err.to_string()))
    }
}

fn gain_clamp_events(
    source: ClientSource,
    rev: klang_protocol::Revision,
    outcome: GainClampOutcome,
) -> Vec<EventNotification> {
    let mut events = Vec::new();
    if outcome.mixer_changed {
        events.push(make_event(
            rev,
            EventTopic::Mixer,
            source,
            serde_json::json!({ "clamped_to_gain_ceiling": true }),
        ));
    }
    if outcome.dsp_changed {
        events.push(make_event(
            rev,
            EventTopic::Dsp,
            source,
            serde_json::json!({ "clamped_to_gain_ceiling": true }),
        ));
    }
    events
}

const fn from_cfg_ee_dir(dir: CfgEeDirection) -> EasyEffectsDirection {
    match dir {
        CfgEeDirection::Output => EasyEffectsDirection::Output,
        CfgEeDirection::Input => EasyEffectsDirection::Input,
    }
}

const fn to_cfg_ee_dir(dir: EasyEffectsDirection) -> CfgEeDirection {
    match dir {
        EasyEffectsDirection::Output => CfgEeDirection::Output,
        EasyEffectsDirection::Input => CfgEeDirection::Input,
    }
}

fn map_skipped_plugin(
    skipped: klang_config::SkippedEasyEffectsPlugin,
) -> SkippedEasyEffectsPluginInfo {
    SkippedEasyEffectsPluginInfo {
        plugin_key: skipped.plugin_key,
        plugin_type: skipped.plugin_type,
        reason: skipped.reason,
    }
}

fn global_settings_from_config(cfg: &klang_config::GlobalConfig) -> GlobalSettings {
    GlobalSettings {
        default_profile: cfg.default_profile.clone(),
        max_gain_db: cfg.max_gain_db,
        undo_limit: cfg.undo_limit,
        telemetry_fps: cfg.telemetry_fps,
        remember_app_routes: cfg.remember_app_routes,
        auto_save: cfg.auto_save,
    }
}

fn check_gain_against_ceiling(gain: Decibels, ceiling: f32) -> Result<(), RpcError> {
    if gain.get() > ceiling {
        return Err(RpcError::new(
            RpcErrorCode::SAFETY_LIMIT,
            format!("gain {gain} exceeds safety ceiling +{ceiling:.1} dB"),
        ));
    }
    Ok(())
}

fn validate_profile_against_ceiling(profile: &ProfileConfig, ceiling: f32) -> Result<(), RpcError> {
    for device in &profile.device_fx {
        for slot_cfg in &device.dsp_chain {
            let slot = dsp_slot_from_config(slot_cfg)?;
            if let DspEffectParams::ParametricEq { preamp_db, .. } = slot.effect {
                check_gain_against_ceiling(preamp_db, ceiling)?;
            }
        }
    }
    for v in &profile.virtual_nodes {
        super::ops::validate_virtual_label_length(&v.label)?;
        let raw_gain = Decibels::new(v.gain_db).unwrap_or(Decibels::ZERO);
        check_gain_against_ceiling(raw_gain, ceiling)?;
        for &db in v.sends.values() {
            if let Ok(raw_send) = Decibels::new(db) {
                check_gain_against_ceiling(raw_send, ceiling)?;
            }
        }
        for slot_cfg in &v.dsp_chain {
            let slot = dsp_slot_from_config(slot_cfg)?;
            if let DspEffectParams::ParametricEq { preamp_db, .. } = slot.effect {
                check_gain_against_ceiling(preamp_db, ceiling)?;
            }
        }
    }
    Ok(())
}
