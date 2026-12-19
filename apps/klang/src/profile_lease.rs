//! Profile override lease helpers for `klang profile hold` and `klang profile watch`.
//!
//! `watch` evaluates declarative rules in `$XDG_CONFIG_HOME/klang/rules.toml` against active
//! audio streams and acquires, renews, and releases TTL-bounded `profile.leases.*` overrides.
//! `hold` acquires a lease for the lifetime of a wrapped command and propagates its exit status.

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context as _, Result};
use klang_client::{ClientConfig, KlangClient};
use klang_config::resolve_config_dir;
use klang_protocol::{
    AcquireProfileLeaseParams, AppStreamInfo, ClientSource, DEFAULT_PROFILE_LEASE_TTL_SECS,
    EventTopic, MAX_PROFILE_LEASE_TTL_SECS, MIN_PROFILE_LEASE_TTL_SECS, ProfileLeaseTokenParams,
};
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use tokio::signal::unix::{SignalKind, signal};
use tokio::time::MissedTickBehavior;
use tracing::{info, warn};
use tracing_subscriber::{
    filter::Targets, layer::SubscriberExt as _, util::SubscriberInitExt as _,
};

/// Cap lease heartbeat intervals below `klangd`'s 300 s `CONNECTION_IDLE_TIMEOUT`.
const MAX_HEARTBEAT_INTERVAL_SECS: u64 = 120;

/// Stream metadata field matched by a [`ProfileRule`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RuleMatchField {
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
pub(crate) struct ProfileRule {
    /// Stable rule name used as the lease owner (`rule:<name>`).
    pub(crate) name: String,
    /// Stream field to inspect.
    pub(crate) match_field: RuleMatchField,
    /// Case-insensitive glob pattern (`*` and `?` wildcards).
    pub(crate) pattern: String,
    /// Saved `klangd` profile to activate while a matching stream is present.
    pub(crate) profile: String,
    /// Lease priority (higher wins when multiple rules match simultaneously).
    #[serde(default)]
    pub(crate) priority: i32,
}

/// Root configuration persisted at `$XDG_CONFIG_HOME/klang/rules.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ProfileRulesConfig {
    /// Lease TTL in seconds used when acquiring and renewing profile leases.
    #[serde(default = "default_ttl_secs")]
    pub(crate) lease_ttl_secs: u64,
    /// Ordered list of active-stream profile override rules.
    #[serde(default)]
    pub(crate) rules: Vec<ProfileRule>,
}

const fn default_ttl_secs() -> u64 {
    DEFAULT_PROFILE_LEASE_TTL_SECS
}

impl Default for ProfileRulesConfig {
    fn default() -> Self {
        Self {
            lease_ttl_secs: default_ttl_secs(),
            rules: Vec::new(),
        }
    }
}

impl ProfileRulesConfig {
    /// Loads `rules.toml` if present (bounded to 1 MiB regular file), returning empty defaults
    /// when the file does not exist.
    pub(crate) fn load_or_default(path: &Path) -> Result<Self> {
        const MAX_RULES_CONFIG_BYTES: u64 = 1024 * 1024;

        let raw = match klang_config::read_bounded_string(path, MAX_RULES_CONFIG_BYTES) {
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
        let mut seen = HashSet::new();
        for rule in &cfg.rules {
            if rule.name.trim().is_empty() {
                anyhow::bail!("rules.toml contains a rule with an empty name");
            }
            if !seen.insert(rule.name.as_str()) {
                anyhow::bail!("rules.toml contains duplicate rule name {:?}", rule.name);
            }
        }
        Ok(cfg)
    }
}

/// Returns `true` when `rule` matches any active stream in `apps`.
pub(crate) fn rule_matches_any_stream(rule: &ProfileRule, apps: &[AppStreamInfo]) -> bool {
    apps.iter().any(|app| {
        let candidate = match rule.match_field {
            RuleMatchField::Binary => app.binary.as_deref(),
            RuleMatchField::AppName => Some(app.app_name.as_str()),
            RuleMatchField::MediaRole => app.media_role.as_deref(),
            RuleMatchField::MediaName => app.media_name.as_deref(),
        };
        candidate.is_some_and(|val| klang_protocol::glob_matches_ignore_case(&rule.pattern, val))
    })
}

fn init_tracing(default_level: tracing::Level) {
    let filter = std::env::var("RUST_LOG")
        .ok()
        .and_then(|raw| raw.parse::<Targets>().ok())
        .unwrap_or_else(|| Targets::new().with_default(default_level));
    drop(
        tracing_subscriber::registry()
            .with(filter)
            .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
            .try_init(),
    );
}

fn heartbeat_interval_for_ttl(ttl_secs: u64) -> Duration {
    Duration::from_secs((ttl_secs / 2).clamp(2, MAX_HEARTBEAT_INTERVAL_SECS))
}

async fn shutdown_signal() {
    let mut sigterm = signal(SignalKind::terminate()).ok();
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        () = async {
            if let Some(ref mut s) = sigterm {
                s.recv().await;
            } else {
                std::future::pending::<()>().await;
            }
        } => {}
    }
}

/// Runs `klang profile hold <profile> -- <command...>`.
pub(crate) async fn run_hold(
    client: &KlangClient,
    profile: &str,
    owner: &str,
    priority: i32,
    ttl_secs: u64,
    command: &[String],
) -> Result<ExitCode> {
    init_tracing(tracing::Level::WARN);
    let Some((program, rest)) = command.split_first() else {
        anyhow::bail!("`klang profile hold` requires a command after `--`");
    };
    let ttl = ttl_secs.clamp(MIN_PROFILE_LEASE_TTL_SECS, MAX_PROFILE_LEASE_TTL_SECS);
    let lease = client
        .acquire_profile_lease(&AcquireProfileLeaseParams {
            profile: profile.to_owned(),
            owner: owner.to_owned(),
            priority,
            ttl_secs: Some(ttl),
        })
        .await
        .context("acquiring profile lease")?;

    let mut child = match Command::new(program).args(rest).spawn() {
        Ok(child) => child,
        Err(err) => {
            drop(
                client
                    .release_profile_lease(&ProfileLeaseTokenParams {
                        token: lease.token,
                        ttl_secs: None,
                    })
                    .await,
            );
            return Err(err).with_context(|| format!("spawning {program:?}"));
        }
    };

    let heartbeat_interval = heartbeat_interval_for_ttl(ttl);
    let mut ticker = tokio::time::interval(heartbeat_interval);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    ticker.tick().await;

    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    let status = loop {
        tokio::select! {
            res = child.wait() => break Some(res.context("waiting for wrapped command")?),
            () = &mut shutdown => {
                drop(child.start_kill());
                break child.wait().await.ok();
            }
            _ = ticker.tick() => {
                if let Err(err) = client
                    .heartbeat_profile_lease(&ProfileLeaseTokenParams {
                        token: lease.token.clone(),
                        ttl_secs: Some(ttl),
                    })
                    .await
                {
                    warn!(error = %err, "profile lease heartbeat failed");
                }
            }
        }
    };

    if let Err(err) = client
        .release_profile_lease(&ProfileLeaseTokenParams {
            token: lease.token,
            ttl_secs: None,
        })
        .await
    {
        warn!(error = %err, "failed to release profile lease");
    }

    let code = match status {
        Some(st) => {
            if let Some(c) = st.code().and_then(|c| u8::try_from(c).ok()) {
                ExitCode::from(c)
            } else if let Some(sig) = st.signal().and_then(|s| u8::try_from(s).ok()) {
                ExitCode::from(128_u8.saturating_add(sig))
            } else {
                ExitCode::FAILURE
            }
        }
        None => ExitCode::FAILURE,
    };
    Ok(code)
}

/// Runs `klang profile watch`, reconnecting automatically across `klangd` restarts.
pub(crate) async fn run_watch(
    socket_path: &Path,
    config_dir: Option<PathBuf>,
    source: ClientSource,
) -> Result<()> {
    init_tracing(tracing::Level::INFO);
    let config_dir = resolve_config_dir(config_dir);
    let rules_path = config_dir.join("rules.toml");
    let cfg = ProfileRulesConfig::load_or_default(&rules_path)?;
    info!(
        config = %rules_path.display(),
        rules = cfg.rules.len(),
        "starting klang profile watch"
    );
    run_watch_loop(socket_path, &cfg, source).await
}

async fn run_watch_loop(
    socket_path: &Path,
    cfg: &ProfileRulesConfig,
    source: ClientSource,
) -> Result<()> {
    let mut backoff = Duration::from_secs(1);
    let mut held: HashMap<String, String> = HashMap::new();
    loop {
        let client = match KlangClient::connect(
            ClientConfig::new("klang-profile-watch", source)
                .with_socket_path(socket_path.to_path_buf()),
        )
        .await
        {
            Ok(client) => {
                backoff = Duration::from_secs(1);
                client
            }
            Err(err) => {
                warn!(
                    error = %err,
                    retry_secs = backoff.as_secs(),
                    "failed to connect to klangd; retrying"
                );
                tokio::select! {
                    () = shutdown_signal() => return Ok(()),
                    () = tokio::time::sleep(backoff) => {}
                }
                backoff = (backoff * 2).min(Duration::from_secs(15));
                continue;
            }
        };

        match run_watch_session(&client, cfg, &mut held).await {
            Ok(WatchExit::Shutdown) => return Ok(()),
            Ok(WatchExit::Disconnected) => {
                warn!("klangd disconnected; reconnecting");
            }
            Err(err) => {
                warn!(error = %err, "profile watch error; reconnecting");
            }
        }
        tokio::select! {
            () = shutdown_signal() => return Ok(()),
            () = tokio::time::sleep(backoff) => {}
        }
        backoff = (backoff * 2).min(Duration::from_secs(15));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchExit {
    Shutdown,
    Disconnected,
}

async fn renew_held_leases(client: &KlangClient, ttl: u64, held: &mut HashMap<String, String>) {
    let mut expired_rules = Vec::new();
    for (rule_name, token) in &*held {
        if let Err(err) = client
            .heartbeat_profile_lease(&ProfileLeaseTokenParams {
                token: token.clone(),
                ttl_secs: Some(ttl),
            })
            .await
        {
            warn!(error = %err, rule = %rule_name, token, "failed to renew profile lease; evicting");
            expired_rules.push(rule_name.clone());
        }
    }
    for rule_name in expired_rules {
        held.remove(&rule_name);
    }
}

async fn run_watch_session(
    client: &KlangClient,
    cfg: &ProfileRulesConfig,
    held: &mut HashMap<String, String>,
) -> Result<WatchExit> {
    client
        .subscribe(vec![
            EventTopic::Graph,
            EventTopic::Route,
            EventTopic::Profile,
        ])
        .await
        .context("subscribing to klangd events")?;
    let mut events = client.events();

    let ttl = cfg
        .lease_ttl_secs
        .clamp(MIN_PROFILE_LEASE_TTL_SECS, MAX_PROFILE_LEASE_TTL_SECS);
    let mut heartbeat = tokio::time::interval(heartbeat_interval_for_ttl(ttl));
    heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
    heartbeat.tick().await;

    // Validate any leases carried over from a prior connection (evicting stale tokens if klangd
    // restarted) so `reconcile_rules` can release unmatched ones or reuse still-valid ones.
    if !held.is_empty() {
        renew_held_leases(client, ttl, held).await;
    }
    reconcile_rules(client, cfg, ttl, held).await;

    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    let exit = loop {
        tokio::select! {
            () = &mut shutdown => break WatchExit::Shutdown,
            _ = heartbeat.tick() => {
                renew_held_leases(client, ttl, held).await;
                reconcile_rules(client, cfg, ttl, held).await;
            }
            evt = events.recv() => {
                match evt {
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        while matches!(
                            events.try_recv(),
                            Ok(_) | Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_))
                        ) {
                            // Drain queued burst events before reconciling once.
                        }
                        reconcile_rules(client, cfg, ttl, held).await;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break WatchExit::Disconnected,
                }
            }
        }
    };

    if exit == WatchExit::Shutdown {
        for (_, token) in held.drain() {
            drop(
                client
                    .release_profile_lease(&ProfileLeaseTokenParams {
                        token,
                        ttl_secs: None,
                    })
                    .await,
            );
        }
    }
    Ok(exit)
}

async fn reconcile_rules(
    client: &KlangClient,
    cfg: &ProfileRulesConfig,
    ttl: u64,
    held: &mut HashMap<String, String>,
) {
    let Ok(apps) = client.list_apps().await else {
        return;
    };
    for rule in &cfg.rules {
        let matched = rule_matches_any_stream(rule, &apps);
        if matched && !held.contains_key(&rule.name) {
            match client
                .acquire_profile_lease(&AcquireProfileLeaseParams {
                    profile: rule.profile.clone(),
                    owner: format!("rule:{}", rule.name),
                    priority: rule.priority,
                    ttl_secs: Some(ttl),
                })
                .await
            {
                Ok(lease) => {
                    info!(rule = %rule.name, profile = %rule.profile, token = %lease.token, "acquired profile lease");
                    held.insert(rule.name.clone(), lease.token);
                }
                Err(err) => {
                    warn!(rule = %rule.name, error = %err, "failed to acquire profile lease");
                }
            }
        } else if !matched && let Some(token) = held.remove(&rule.name) {
            info!(rule = %rule.name, token = %token, "releasing profile lease");
            if let Err(err) = client
                .release_profile_lease(&ProfileLeaseTokenParams {
                    token,
                    ttl_secs: None,
                })
                .await
            {
                warn!(rule = %rule.name, error = %err, "failed to release profile lease");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use klang_protocol::{NodeId, StreamDirection};

    use super::*;

    #[test]
    fn heartbeat_interval_is_clamped_below_idle_timeout() {
        assert_eq!(heartbeat_interval_for_ttl(2), Duration::from_secs(2));
        assert_eq!(heartbeat_interval_for_ttl(60), Duration::from_secs(30));
        assert_eq!(
            heartbeat_interval_for_ttl(1000),
            Duration::from_secs(MAX_HEARTBEAT_INTERVAL_SECS)
        );
    }

    #[test]
    fn rule_matching_uses_case_insensitive_globs() {
        let rule = ProfileRule {
            name: "daw".to_owned(),
            match_field: RuleMatchField::Binary,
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

        let question_rule = ProfileRule {
            match_field: RuleMatchField::AppName,
            pattern: "reaper-?".to_owned(),
            ..rule
        };
        let renamed = AppStreamInfo {
            app_name: "ReAper-1".to_owned(),
            ..apps[0].clone()
        };
        assert!(rule_matches_any_stream(&question_rule, &[renamed]));
        assert!(!rule_matches_any_stream(&question_rule, &apps));

        let unicode_rule = ProfileRule {
            match_field: RuleMatchField::AppName,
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
        let path = dir.path().join("rules.toml");
        let default_cfg = ProfileRulesConfig::load_or_default(&path).unwrap();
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
        let loaded = ProfileRulesConfig::load_or_default(&path).unwrap();
        assert_eq!(loaded.lease_ttl_secs, 45);
        assert_eq!(loaded.rules.len(), 1);
        assert_eq!(loaded.rules[0].profile, "gaming");
    }

    #[test]
    fn config_rejects_empty_and_duplicate_rule_names() {
        let dir = tempfile::tempdir().unwrap();
        let empty_path = dir.path().join("empty-name.toml");
        fs::write(
            &empty_path,
            "[[rules]]\nname = \"  \"\nmatch_field = \"binary\"\npattern = \"*\"\nprofile = \"p\"\n",
        )
        .unwrap();
        assert!(ProfileRulesConfig::load_or_default(&empty_path).is_err());

        let dup_path = dir.path().join("dup-name.toml");
        fs::write(
            &dup_path,
            "[[rules]]\nname = \"dup\"\nmatch_field = \"binary\"\npattern = \"a\"\nprofile = \"p\"\n\
             [[rules]]\nname = \"dup\"\nmatch_field = \"binary\"\npattern = \"b\"\nprofile = \"p\"\n",
        )
        .unwrap();
        assert!(ProfileRulesConfig::load_or_default(&dup_path).is_err());
    }
}
