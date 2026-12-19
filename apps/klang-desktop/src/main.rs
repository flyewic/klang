//! `klang-desktop`: optional Tier 1 desktop session & active-app profile-lease daemon.
//!
//! Connects to `klangd` over `control.sock` (`ClientSource::Control`), evaluates declarative
//! rules in `$XDG_CONFIG_HOME/klang/desktop.toml` against active audio streams, and acquires,
//! renews, and releases TTL-bounded `profile.leases.*` overrides. Also supports one-shot
//! `--hold <profile> -- <command...>` wrapping for GameMode or launcher hooks.

#[global_allocator]
static GLOBAL: klang_alloc::MiMalloc = klang_alloc::MiMalloc;

mod config;

use std::collections::HashMap;
use std::os::unix::process::ExitStatusExt as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context as _, Result};
use clap::Parser;
use klang_client::{ClientConfig, KlangClient};
use klang_config::resolve_config_dir;
use klang_protocol::{
    AcquireProfileLeaseParams, ClientSource, DEFAULT_PROFILE_LEASE_TTL_SECS, EventTopic,
    MAX_PROFILE_LEASE_TTL_SECS, MIN_PROFILE_LEASE_TTL_SECS, ProfileLeaseTokenParams,
    resolve_control_socket_path,
};
use tokio::process::Command;
use tokio::signal::unix::{SignalKind, signal};
use tokio::time::MissedTickBehavior;
use tracing::{info, warn};
use tracing_subscriber::{
    filter::Targets, layer::SubscriberExt as _, util::SubscriberInitExt as _,
};

use crate::config::{DesktopConfig, rule_matches_any_stream};

/// Cap lease heartbeat intervals below `klangd`'s 300 s `CONNECTION_IDLE_TIMEOUT`.
const MAX_HEARTBEAT_INTERVAL_SECS: u64 = 120;

fn heartbeat_interval_for_ttl(ttl_secs: u64) -> Duration {
    Duration::from_secs((ttl_secs / 2).clamp(2, MAX_HEARTBEAT_INTERVAL_SECS))
}

/// Optional Tier 1 desktop session bridge for `klangd` profile override leases.
#[derive(Debug, Parser)]
#[command(
    name = "klang-desktop",
    version,
    about = "Desktop session & app-triggered profile lease bridge for klangd"
)]
struct Args {
    /// Override `klangd` control socket path.
    #[arg(long)]
    socket: Option<PathBuf>,

    /// Override Klang config directory (defaults to `$XDG_CONFIG_HOME/klang`).
    #[arg(long)]
    config_dir: Option<PathBuf>,

    /// One-shot mode: hold a profile override lease while running COMMAND, then release it.
    #[arg(long, value_name = "PROFILE")]
    hold: Option<String>,

    /// Lease owner tag for `--hold` mode (defaults to `"klang-desktop"`).
    #[arg(long, default_value = "klang-desktop")]
    owner: String,

    /// Lease priority for `--hold` mode (higher wins).
    #[arg(long, default_value_t = 50)]
    priority: i32,

    /// Lease TTL in seconds for `--hold` mode.
    #[arg(long, default_value_t = DEFAULT_PROFILE_LEASE_TTL_SECS)]
    ttl_secs: u64,

    /// Command and arguments to execute while holding `--hold <PROFILE>`.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    command: Vec<String>,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<ExitCode> {
    klang_alloc::tune_for_low_rss();
    let filter = std::env::var("RUST_LOG")
        .ok()
        .and_then(|raw| raw.parse::<Targets>().ok())
        .unwrap_or_else(|| Targets::new().with_default(tracing::Level::INFO));
    tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer())
        .init();

    let args = Args::parse();
    let socket_path = resolve_control_socket_path(args.socket);

    if let Some(profile) = args.hold {
        let client = KlangClient::connect(
            ClientConfig::new("klang-desktop", ClientSource::Control).with_socket_path(socket_path),
        )
        .await
        .context("connecting to klangd control socket")?;
        return run_hold_command(
            &client,
            &profile,
            &args.owner,
            args.priority,
            args.ttl_secs,
            &args.command,
        )
        .await;
    }

    let config_dir = resolve_config_dir(args.config_dir);
    let desktop_cfg_path = config_dir.join("desktop.toml");
    let cfg = DesktopConfig::load_or_default(&desktop_cfg_path)?;
    info!(
        config = %desktop_cfg_path.display(),
        rules = cfg.rules.len(),
        "starting klang-desktop daemon"
    );

    run_daemon_loop(&socket_path, &cfg).await?;
    Ok(ExitCode::SUCCESS)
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

async fn run_daemon_loop(socket_path: &std::path::Path, cfg: &DesktopConfig) -> Result<()> {
    let mut backoff = Duration::from_secs(1);
    loop {
        let client = match KlangClient::connect(
            ClientConfig::new("klang-desktop", ClientSource::Control)
                .with_socket_path(socket_path.to_path_buf()),
        )
        .await
        {
            Ok(client) => {
                backoff = Duration::from_secs(1);
                client
            }
            Err(err) => {
                warn!(error = %err, retry_secs = backoff.as_secs(), "failed to connect to klangd; retrying");
                tokio::select! {
                    () = shutdown_signal() => return Ok(()),
                    () = tokio::time::sleep(backoff) => {}
                }
                backoff = (backoff * 2).min(Duration::from_secs(15));
                continue;
            }
        };

        match run_daemon(&client, cfg).await {
            Ok(DaemonExit::Shutdown) => return Ok(()),
            Ok(DaemonExit::Disconnected) => {
                warn!("klangd disconnected; reconnecting");
            }
            Err(err) => {
                warn!(error = %err, "daemon loop error; reconnecting");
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
enum DaemonExit {
    Shutdown,
    Disconnected,
}

async fn run_hold_command(
    client: &KlangClient,
    profile: &str,
    owner: &str,
    priority: i32,
    ttl_secs: u64,
    command: &[String],
) -> Result<ExitCode> {
    let Some((program, rest)) = command.split_first() else {
        anyhow::bail!("--hold requires a command after `--`");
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

async fn run_daemon(client: &KlangClient, cfg: &DesktopConfig) -> Result<DaemonExit> {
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

    let mut held: HashMap<String, String> = HashMap::new();
    reconcile_rules(client, cfg, ttl, &mut held).await;

    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    let exit = loop {
        tokio::select! {
            () = &mut shutdown => break DaemonExit::Shutdown,
            _ = heartbeat.tick() => {
                let mut expired_rules = Vec::new();
                for (rule_name, token) in &held {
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
                reconcile_rules(client, cfg, ttl, &mut held).await;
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
                        reconcile_rules(client, cfg, ttl, &mut held).await;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break DaemonExit::Disconnected,
                }
            }
        }
    };

    if exit == DaemonExit::Shutdown {
        for token in held.into_values() {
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
    cfg: &DesktopConfig,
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
                    owner: format!("desktop:{}", rule.name),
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
    use super::*;

    #[test]
    fn parses_desktop_cli_flags() {
        let args = Args::try_parse_from([
            "klang-desktop",
            "--hold",
            "gaming",
            "--priority",
            "80",
            "--",
            "gamemoderun",
            "echo",
            "hi",
        ])
        .unwrap();
        assert_eq!(args.hold.as_deref(), Some("gaming"));
        assert_eq!(args.priority, 80);
        assert_eq!(args.command, vec!["gamemoderun", "echo", "hi"]);
    }

    #[test]
    fn heartbeat_interval_is_clamped_below_idle_timeout() {
        assert_eq!(heartbeat_interval_for_ttl(2), Duration::from_secs(2));
        assert_eq!(heartbeat_interval_for_ttl(60), Duration::from_secs(30));
        assert_eq!(
            heartbeat_interval_for_ttl(1000),
            Duration::from_secs(MAX_HEARTBEAT_INTERVAL_SECS)
        );
    }
}
