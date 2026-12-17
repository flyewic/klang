//! Declarative `$XDG_CONFIG_HOME/klang/desktop.toml` rule schema and stream matcher.

use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context as _, Result};
use klang_protocol::{AppStreamInfo, DEFAULT_PROFILE_LEASE_TTL_SECS};
use serde::{Deserialize, Serialize};

/// Stream metadata field matched by a [`DesktopProfileRule`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DesktopMatchField {
    /// Application binary name (`application.process.binary`).
    Binary,
    /// Application display name (`application.name`).
    AppName,
    /// PipeWire `media.role` (e.g. `"Game"`, `"Music"`, `"Communication"`).
    MediaRole,
    /// Per-stream `media.name`.
    MediaName,
}

/// One context-aware profile override rule evaluated against active audio streams.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DesktopProfileRule {
    /// Stable rule name used as the lease owner (`desktop:<name>`).
    pub(crate) name: String,
    /// Stream field to inspect.
    pub(crate) match_field: DesktopMatchField,
    /// Case-insensitive glob pattern (`*` and `?` wildcards).
    pub(crate) pattern: String,
    /// Saved `klangd` profile to activate while a matching stream is present.
    pub(crate) profile: String,
    /// Lease priority (higher wins when multiple rules match simultaneously).
    #[serde(default)]
    pub(crate) priority: i32,
}

/// Root configuration persisted at `$XDG_CONFIG_HOME/klang/desktop.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DesktopConfig {
    /// Lease TTL in seconds used when acquiring and renewing profile leases.
    #[serde(default = "default_ttl_secs")]
    pub(crate) lease_ttl_secs: u64,
    /// Ordered list of active-stream profile override rules.
    #[serde(default)]
    pub(crate) rules: Vec<DesktopProfileRule>,
}

const fn default_ttl_secs() -> u64 {
    DEFAULT_PROFILE_LEASE_TTL_SECS
}

impl Default for DesktopConfig {
    fn default() -> Self {
        Self {
            lease_ttl_secs: default_ttl_secs(),
            rules: Vec::new(),
        }
    }
}

impl DesktopConfig {
    /// Loads `desktop.toml` if present (bounded to 1 MiB regular file), returning empty defaults
    /// when the file does not exist.
    pub(crate) fn load_or_default(path: &Path) -> Result<Self> {
        const MAX_DESKTOP_CONFIG_BYTES: u64 = 1024 * 1024;

        let raw = match klang_config::read_bounded_string(path, MAX_DESKTOP_CONFIG_BYTES) {
            Ok(raw) => raw,
            Err(klang_config::ConfigError::Io { source, .. })
                if source.kind() == ErrorKind::NotFound =>
            {
                return Ok(Self::default());
            }
            Err(err) => {
                return Err(err).with_context(|| format!("reading {}", path.display()));
            }
        };
        let cfg: Self =
            toml::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?;
        let mut seen = std::collections::HashSet::new();
        for rule in &cfg.rules {
            if rule.name.trim().is_empty() {
                anyhow::bail!("desktop.toml contains a rule with an empty name");
            }
            if !seen.insert(rule.name.as_str()) {
                anyhow::bail!("desktop.toml contains duplicate rule name {:?}", rule.name);
            }
        }
        Ok(cfg)
    }
}

/// Returns `true` when `rule` matches any active stream in `apps`.
pub(crate) fn rule_matches_any_stream(rule: &DesktopProfileRule, apps: &[AppStreamInfo]) -> bool {
    apps.iter().any(|app| {
        let candidate = match rule.match_field {
            DesktopMatchField::Binary => app.binary.as_deref(),
            DesktopMatchField::AppName => Some(app.app_name.as_str()),
            DesktopMatchField::MediaRole => app.media_role.as_deref(),
            DesktopMatchField::MediaName => app.media_name.as_deref(),
        };
        candidate.is_some_and(|val| klang_protocol::glob_matches_ignore_case(&rule.pattern, val))
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use klang_protocol::{NodeId, StreamDirection};

    use super::*;

    #[test]
    fn rule_matching_uses_case_insensitive_globs() {
        let rule = DesktopProfileRule {
            name: "daw".to_owned(),
            match_field: DesktopMatchField::Binary,
            pattern: "*reaper*".to_owned(),
            profile: "studio".to_owned(),
            priority: 40,
        };
        let apps = vec![AppStreamInfo {
            node_id: NodeId(7),
            app_name: "REAPER".to_owned(),
            direction: StreamDirection::StreamOut,
            media_name: None,
            binary: Some("reaper".to_owned()),
            media_role: None,
            gain_db: 0.0,
            muted: false,
            pid: None,
            icon_name: None,
            target_node_id: None,
            target_virtual_id: None,
        }];
        assert!(rule_matches_any_stream(&rule, &apps));

        let question_rule = DesktopProfileRule {
            match_field: DesktopMatchField::AppName,
            pattern: "reaper-?".to_owned(),
            ..rule
        };
        let renamed = AppStreamInfo {
            app_name: "ReAper-1".to_owned(),
            ..apps[0].clone()
        };
        assert!(rule_matches_any_stream(&question_rule, &[renamed]));
        assert!(!rule_matches_any_stream(&question_rule, &apps));

        let unicode_rule = DesktopProfileRule {
            match_field: DesktopMatchField::AppName,
            pattern: "müller*".to_owned(),
            ..question_rule
        };
        let unicode_app = AppStreamInfo {
            app_name: "MÜLLER Studio".to_owned(),
            ..apps[0].clone()
        };
        assert!(rule_matches_any_stream(&unicode_rule, &[unicode_app]));
    }

    #[test]
    fn config_roundtrips_toml_and_defaults_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop.toml");
        let default_cfg = DesktopConfig::load_or_default(&path).unwrap();
        assert_eq!(default_cfg.rules, []);

        let raw = r#"
lease_ttl_secs = 45

[[rules]]
name = "gaming"
match_field = "media_role"
pattern = "Game"
profile = "gaming"
priority = 50
"#;
        fs::write(&path, raw).unwrap();
        let loaded = DesktopConfig::load_or_default(&path).unwrap();
        assert_eq!(loaded.lease_ttl_secs, 45);
        assert_eq!(loaded.rules.len(), 1);
        assert_eq!(loaded.rules[0].profile, "gaming");
    }
}
