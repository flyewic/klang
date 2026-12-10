//! Declarative `$XDG_CONFIG_HOME/klang/desktop.toml` rule schema and stream matcher.

use std::fs;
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
        use std::io::Read as _;
        const MAX_DESKTOP_CONFIG_BYTES: u64 = 1024 * 1024;

        let file = match fs::File::open(path) {
            Ok(file) => file,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => {
                return Err(err).with_context(|| format!("opening {}", path.display()));
            }
        };
        let meta = file
            .metadata()
            .with_context(|| format!("stat {}", path.display()))?;
        if !meta.is_file() {
            anyhow::bail!("{} is not a regular file", path.display());
        }
        let mut raw = String::new();
        file.take(MAX_DESKTOP_CONFIG_BYTES + 1)
            .read_to_string(&mut raw)
            .with_context(|| format!("reading {}", path.display()))?;
        if u64::try_from(raw.len()).unwrap_or(u64::MAX) > MAX_DESKTOP_CONFIG_BYTES {
            anyhow::bail!("{} exceeds 1 MiB size limit", path.display());
        }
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
        candidate.is_some_and(|val| glob_match_ci(&rule.pattern, val))
    })
}

/// Case-insensitive glob matcher supporting `*` and `?` wildcards.
pub(crate) fn glob_match_ci(pattern: &str, text: &str) -> bool {
    let pat: Vec<char> = pattern.chars().map(|c| c.to_ascii_lowercase()).collect();
    let chars: Vec<char> = text.chars().map(|c| c.to_ascii_lowercase()).collect();
    let (mut pi, mut ti) = (0_usize, 0_usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0_usize;

    while ti < chars.len() {
        if pi < pat.len() && (pat.get(pi) == Some(&'?') || pat.get(pi) == chars.get(ti)) {
            pi += 1;
            ti += 1;
        } else if pi < pat.len() && pat.get(pi) == Some(&'*') {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(star) = star_idx {
            pi = star + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat.get(pi) == Some(&'*') {
        pi += 1;
    }
    pi == pat.len()
}

#[cfg(test)]
mod tests {
    use klang_protocol::{NodeId, StreamDirection};

    use super::*;

    #[test]
    fn glob_matcher_and_rule_matching_work() {
        assert!(glob_match_ci("*reaper*", "REAPER"));
        assert!(glob_match_ci("game?", "Games"));
        assert!(!glob_match_ci("firefox", "chromium"));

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
