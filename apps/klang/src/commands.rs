//! Subcommand execution and output dispatch for `klang`.

use std::fs;
use std::io::Read as _;

use anyhow::{Context as _, Result, bail};
use klang_client::{ClientConfig, KlangClient};
use klang_protocol::{
    AddRuleParams, AssignAppParams, BatchOperation, BatchParams, CreateProfileParams,
    CreateVirtualParams, DaemonInfo, Decibels, DeleteVirtualParams, DiscoverEasyEffectsParams,
    EventNotification, ImportAutoEqParams, ImportEasyEffectsPresetParams, ImportProfileParams,
    LinkId, LinkParams, ListNodesParams, LoadMidiPresetParams, MAX_LINE_BYTES, MidiBindingIdParams,
    MigrateEasyEffectsParams, NodeId, PluginIdParams, PluginInfo, PluginLogsParams,
    ProfileNameParams, RemoveDeviceBindingParams, RemoveRuleParams, Revision, SavePresetParams,
    ScriptCheckParams, ScriptInfo, SetDefaultParams, SetDeviceBindingParams, SetGainParams,
    SetMidiConfigParams, SetMidiPortParams, SettingsImportParams, TargetNodeParams, ToggleAction,
    ToggleTargetParams, UndoRedoParams, UnlinkParams, UpdateGlobalSettingsParams, UpdateState,
    UpdateVirtualParams, VirtualNodeKind,
};
use serde::Serialize;
use tokio::sync::broadcast::{self, error::RecvError};

use crate::args::{ToggleArg, all_topics};
use crate::cli::{
    Command, ConfigCommand, DevicesCommand, DspCommand, EasyEffectsMigrateCommand, EngineCommand,
    MidiCommand, MigrateCommand, PluginCommand, ProfileCommand, RouteCommand, RulesCommand,
    ScriptCommand, VirtualCommand,
};
use crate::output;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputMode {
    Human,
    Json,
}

impl OutputMode {
    const fn is_json(self) -> bool {
        matches!(self, Self::Json)
    }

    fn emit<T: Serialize>(self, value: &T, human: impl FnOnce(&T)) -> Result<()> {
        if self.is_json() {
            output::print_json(value)?;
        } else {
            human(value);
        }
        Ok(())
    }
}

fn read_stdin_text(stdin: &mut impl std::io::Read) -> Result<String> {
    let max_bytes = u64::try_from(MAX_LINE_BYTES).unwrap_or(u64::MAX);
    let mut bytes = Vec::new();
    std::io::Read::take(stdin, max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .context("reading batch operations JSON from stdin")?;
    if bytes.len() > MAX_LINE_BYTES {
        bail!("batch operations JSON from stdin exceeds {MAX_LINE_BYTES} byte limit");
    }
    String::from_utf8(bytes).context("reading batch operations JSON from stdin")
}

fn read_batch_operations_from(
    file: Option<&std::path::Path>,
    operations: Option<&str>,
    stdin: &mut impl std::io::Read,
) -> Result<Vec<BatchOperation>> {
    let raw = if let Some(path) = file {
        if path == std::path::Path::new("-") {
            read_stdin_text(stdin)?
        } else {
            fs::read_to_string(path)
                .with_context(|| format!("reading batch operations from {}", path.display()))?
        }
    } else if let Some(inline) = operations {
        if inline == "-" {
            read_stdin_text(stdin)?
        } else {
            inline.to_owned()
        }
    } else {
        read_stdin_text(stdin)?
    };
    serde_json::from_str(&raw).context("parsing batch operations JSON array")
}

pub(crate) fn read_batch_operations(
    file: Option<&std::path::Path>,
    operations: Option<&str>,
) -> Result<Vec<BatchOperation>> {
    read_batch_operations_from(file, operations, &mut std::io::stdin())
}

/// `klang engine info` output: the daemon's view plus how it compares with this CLI build.
#[derive(Debug, Serialize)]
pub(crate) struct EngineReport {
    pub(crate) cli_version: &'static str,
    /// `true` when a newer engine is installed than the one running.
    pub(crate) restart_pending: bool,
    /// `true` when the engine is newer than this CLI (the shell found an old `klang`).
    pub(crate) cli_outdated: bool,
    pub(crate) daemon: DaemonInfo,
}

impl EngineReport {
    fn new(daemon: DaemonInfo) -> Self {
        let cli_version = env!("CARGO_PKG_VERSION");
        let state = daemon.update_state(cli_version);
        Self {
            cli_version,
            restart_pending: state == UpdateState::EngineOutdated,
            cli_outdated: state == UpdateState::ClientOutdated,
            daemon,
        }
    }
}

/// `klang engine restart --json` output once the new daemon answers.
#[derive(Debug, Serialize)]
pub(crate) struct RestartReport {
    pub(crate) mode: klang_protocol::RestartMode,
    pub(crate) previous_version: String,
    pub(crate) daemon: DaemonInfo,
}

/// How long `klang engine restart` waits for the new daemon (systemd waits `RestartSec=2` first).
const RESTART_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

/// Whether `klang engine restart` waits for the replacement daemon to answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RestartWait {
    Wait,
    NoWait,
}

/// Asks `klangd` to restart and, unless `RestartWait::NoWait`, waits for the old daemon to
/// disconnect and the replacement process to answer.
pub(crate) async fn restart_engine(
    client: KlangClient,
    config: ClientConfig,
    wait: RestartWait,
    mode: OutputMode,
) -> Result<()> {
    let before = client.daemon_info().await?;
    let mut old_events = client.events();
    let result = client.restart_daemon().await?;
    if wait == RestartWait::NoWait {
        drop(client);
        return mode.emit(&result, |r| output::print_restart_requested(*r));
    }
    if !mode.is_json() {
        output::print_restart_requested(result);
    }

    let deadline = tokio::time::Instant::now() + RESTART_WAIT;
    // Wait until the old daemon closes this connection so we cannot reconnect to the outgoing
    // process (important under `RestartMode::Exec`, where the PID stays the same and uptime
    // before the restart can be 0s).
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            bail!(
                "klangd did not shut down within {}s",
                RESTART_WAIT.as_secs()
            );
        }
        match tokio::time::timeout(remaining, old_events.recv()).await {
            Ok(Err(RecvError::Closed)) => break,
            Ok(Ok(_) | Err(RecvError::Lagged(_))) => {}
            Err(_) => {
                bail!(
                    "klangd did not shut down within {}s",
                    RESTART_WAIT.as_secs()
                );
            }
        }
    }
    drop(client);

    loop {
        if let Ok(next) = KlangClient::connect(config.clone()).await
            && let Ok(info) = next.daemon_info().await
        {
            let report = RestartReport {
                mode: result.mode,
                previous_version: before.version,
                daemon: info,
            };
            return mode.emit(&report, output::print_restart_report);
        }
        if tokio::time::Instant::now() >= deadline {
            let hint = match result.mode {
                klang_protocol::RestartMode::Systemd => "check `journalctl --user -u klangd`",
                klang_protocol::RestartMode::Exec => "start `klangd` again manually",
            };
            bail!(
                "klangd did not come back within {}s; {hint}",
                RESTART_WAIT.as_secs()
            );
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
}

pub(crate) async fn dispatch(
    client: &KlangClient,
    command: Command,
    preloaded_batch: Option<Vec<BatchOperation>>,
    mode: OutputMode,
) -> Result<()> {
    match command {
        Command::Status => {
            let status = client.status().await?;
            mode.emit(&status, output::print_status)?;
        }
        Command::Engine { action } => match action {
            EngineCommand::Info => {
                let report = EngineReport::new(client.daemon_info().await?);
                mode.emit(&report, output::print_engine_report)?;
            }
            EngineCommand::Restart { .. } => {
                let result = client.restart_daemon().await?;
                mode.emit(&result, |r| output::print_restart_requested(*r))?;
            }
        },
        Command::Nodes { kind, managed } => {
            let nodes = client
                .list_nodes(&ListNodesParams {
                    kind: kind.map(Into::into),
                    klang_managed_only: managed.then_some(true),
                })
                .await?;
            mode.emit(&nodes, |n| output::print_nodes(n))?;
        }
        Command::Virtual { action } => handle_virtual(client, action, mode).await?,
        Command::Link {
            output_node,
            input_node,
        } => handle_link(client, output_node, input_node, mode).await?,
        Command::Unlink {
            id,
            output_node,
            input_node,
        } => handle_unlink(client, id, output_node, input_node, mode).await?,
        Command::Default { kind, node_id } => {
            handle_default(client, kind.into(), node_id, mode).await?;
        }
        Command::Rules { action } => handle_rules(client, action, mode).await?,
        Command::Route { action } => handle_route(client, action, mode).await?,
        Command::Gain { target, db } => handle_gain(client, target, db, mode).await?,
        Command::Mute { target, action } => {
            handle_toggle(client, "mute", target, action, mode).await?;
        }
        Command::Solo { target, action } => {
            handle_toggle(client, "solo", target, action, mode).await?;
        }
        Command::Mono { target, action } => {
            handle_toggle(client, "mono", target, action, mode).await?;
        }
        Command::Profile { action } => handle_profile(client, action, mode).await?,
        Command::Config { action } => handle_config(client, action, mode).await?,
        Command::Migrate { action } => handle_migrate(client, action, mode).await?,
        Command::Devices { action } => handle_devices(client, action, mode).await?,
        Command::Undo { count } => {
            let entries = client.undo(&UndoRedoParams { count }).await?;
            mode.emit(&entries, |e| output::print_history(e))?;
        }
        Command::Redo { count } => {
            let entries = client.redo(&UndoRedoParams { count }).await?;
            mode.emit(&entries, |e| output::print_history(e))?;
        }
        Command::History => {
            let entries = client.history().await?;
            mode.emit(&entries, |e| output::print_history(e))?;
        }
        Command::Batch {
            label,
            expected_revision,
            file,
            operations,
        } => {
            handle_batch(
                client,
                label,
                expected_revision,
                file.as_deref(),
                operations.as_deref(),
                preloaded_batch,
                mode,
            )
            .await?;
        }
        Command::Plugin { action } => handle_plugin(client, action, mode).await?,
        Command::Script { action } => handle_script(client, action, mode).await?,
        Command::Dsp { action } => handle_dsp(client, action, mode).await?,
        Command::Midi { action } => handle_midi(client, action, mode).await?,
        Command::Services => handle_services(client, mode).await?,
        Command::Watch { topics } => handle_watch(client, topics, mode).await?,
        Command::Schema => {
            let schema = client.schema().await?;
            output::print_json(&schema)?;
        }
    }
    Ok(())
}

async fn handle_default(
    client: &KlangClient,
    kind: VirtualNodeKind,
    node_id: u32,
    mode: OutputMode,
) -> Result<()> {
    client
        .set_default(&SetDefaultParams {
            kind,
            node_id: NodeId(node_id),
        })
        .await?;
    mode.emit(
        &serde_json::json!({ "kind": kind, "node_id": node_id }),
        |_| println!("set default {kind:?} to node {node_id}"),
    )
}

async fn handle_gain(
    client: &KlangClient,
    target: String,
    db: f32,
    mode: OutputMode,
) -> Result<()> {
    let gain_db = Decibels::new(db)?;
    client
        .set_gain(&SetGainParams {
            target: target.clone(),
            gain_db,
        })
        .await?;
    mode.emit(
        &serde_json::json!({ "target": target, "gain_db": gain_db }),
        |_| println!("{target}: {gain_db}"),
    )
}

async fn handle_link(
    client: &KlangClient,
    output_node: u32,
    input_node: u32,
    mode: OutputMode,
) -> Result<()> {
    let links = client
        .link(&LinkParams {
            output_node: NodeId(output_node),
            input_node: NodeId(input_node),
            port_pairs: Vec::new(),
        })
        .await?;
    mode.emit(&links, |l| {
        println!(
            "linked node {output_node} -> {input_node} ({} link(s))",
            l.len()
        );
    })
}

async fn handle_batch(
    client: &KlangClient,
    label: String,
    expected_revision: Option<u64>,
    file: Option<&std::path::Path>,
    operations: Option<&str>,
    preloaded_batch: Option<Vec<BatchOperation>>,
    mode: OutputMode,
) -> Result<()> {
    let ops = match preloaded_batch {
        Some(ops) => ops,
        None => read_batch_operations(file, operations)?,
    };
    let entry = client
        .batch(&BatchParams {
            label,
            expected_revision: expected_revision.map(Revision),
            operations: ops,
        })
        .await?;
    mode.emit(&entry, |e| {
        println!(
            "batch committed (rev {}): {}",
            e.revision.0,
            output::sanitize_terminal(&e.label)
        );
    })
}

async fn handle_services(client: &KlangClient, mode: OutputMode) -> Result<()> {
    let services = client.list_services().await?;
    mode.emit(&services, |list| {
        if list.is_empty() {
            println!("(no external services registered)");
            return;
        }
        for svc in list {
            let caps = if svc.capabilities.is_empty() {
                "-".to_owned()
            } else {
                svc.capabilities
                    .iter()
                    .map(|c| output::sanitize_terminal(c))
                    .collect::<Vec<_>>()
                    .join(",")
            };
            let methods = if svc.methods.is_empty() {
                "-".to_owned()
            } else {
                svc.methods
                    .iter()
                    .map(|m| output::sanitize_terminal(m))
                    .collect::<Vec<_>>()
                    .join(",")
            };
            println!(
                "{:<16} id={:<18} caps=[{}] methods=[{}]",
                output::sanitize_terminal(&svc.namespace),
                output::sanitize_terminal(&svc.id),
                caps,
                methods,
            );
        }
    })
}

async fn handle_watch(
    client: &KlangClient,
    topics: Vec<crate::args::TopicArg>,
    mode: OutputMode,
) -> Result<()> {
    let topics = if topics.is_empty() {
        all_topics()
    } else {
        topics.into_iter().map(Into::into).collect()
    };
    let mut rx = client.events();
    client.subscribe(topics).await?;
    pump_watch_events(&mut rx, mode).await
}

async fn handle_virtual(
    client: &KlangClient,
    action: VirtualCommand,
    mode: OutputMode,
) -> Result<()> {
    match action {
        VirtualCommand::List => {
            let nodes = client.list_virtual().await?;
            mode.emit(&nodes, |n| output::print_virtual_nodes(n))?;
        }
        VirtualCommand::Create {
            id,
            label,
            kind,
            channels,
            color,
        } => {
            let created = client
                .create_virtual(&CreateVirtualParams {
                    id,
                    label,
                    kind: kind.into(),
                    channels,
                    color,
                    dsp: Vec::new(),
                })
                .await?;
            mode.emit(&created, |c| {
                println!(
                    "created virtual {:?} ({})",
                    c.id,
                    output::sanitize_terminal(&c.label)
                );
            })?;
        }
        VirtualCommand::Update {
            id,
            label,
            color,
            position,
        } => {
            let updated = client
                .update_virtual(&UpdateVirtualParams {
                    id,
                    label,
                    color,
                    position,
                })
                .await?;
            mode.emit(&updated, |u| {
                println!(
                    "updated virtual {:?} ({})",
                    u.id,
                    output::sanitize_terminal(&u.label)
                );
            })?;
        }
        VirtualCommand::Delete { id } => {
            client
                .delete_virtual(&DeleteVirtualParams { id: id.clone() })
                .await?;
            mode.emit(&serde_json::json!({ "deleted": id }), |_| {
                println!("deleted virtual {id:?}");
            })?;
        }
    }
    Ok(())
}

async fn handle_unlink(
    client: &KlangClient,
    id: Option<u32>,
    output_node: Option<u32>,
    input_node: Option<u32>,
    mode: OutputMode,
) -> Result<()> {
    let params = match (id, output_node, input_node) {
        (Some(link_id), None, None) => UnlinkParams::ById {
            link_id: LinkId(link_id),
        },
        (None, Some(out_id), Some(in_id)) => UnlinkParams::ByNodes {
            output_node: NodeId(out_id),
            input_node: NodeId(in_id),
        },
        _ => bail!("specify either `--id <link_id>` or `<output_node> <input_node>`"),
    };
    client.unlink(&params).await?;
    mode.emit(
        &serde_json::json!({ "unlinked": params }),
        |_| match params {
            UnlinkParams::ById { link_id } => println!("removed link {}", link_id.0),
            UnlinkParams::ByNodes {
                output_node: out_id,
                input_node: in_id,
            } => println!("unlinked node {} -> {}", out_id.0, in_id.0),
        },
    )
}

async fn handle_rules(client: &KlangClient, action: RulesCommand, mode: OutputMode) -> Result<()> {
    match action {
        RulesCommand::List => {
            let rules = client.list_rules().await?;
            mode.emit(&rules, |r| output::print_rules(r))?;
        }
        RulesCommand::Add {
            field,
            pattern,
            target,
        } => {
            let rule = client
                .add_rule(&AddRuleParams {
                    match_field: field.into(),
                    pattern,
                    target,
                })
                .await?;
            mode.emit(&rule, |r| println!("added rule {}", r.id))?;
        }
        RulesCommand::Remove { id } => {
            client
                .remove_rule(&RemoveRuleParams { id: id.clone() })
                .await?;
            mode.emit(&serde_json::json!({ "removed": id }), |_| {
                println!("removed rule {id}");
            })?;
        }
    }
    Ok(())
}

async fn handle_route(client: &KlangClient, action: RouteCommand, mode: OutputMode) -> Result<()> {
    match action {
        RouteCommand::List => {
            let apps = client.list_apps().await?;
            mode.emit(&apps, |a| output::print_apps(a))?;
        }
        RouteCommand::Assign {
            app_node_id,
            target,
            remember,
        } => {
            client
                .assign_app(&AssignAppParams {
                    app_node_id: NodeId(app_node_id),
                    target: target.clone(),
                    remember: Some(remember),
                })
                .await?;
            mode.emit(
                &serde_json::json!({
                    "app_node_id": app_node_id,
                    "target": target,
                    "remember": remember,
                }),
                |_| println!("routed app {app_node_id} -> {target}"),
            )?;
        }
        RouteCommand::Rules { action } => {
            handle_rules(client, action.unwrap_or(RulesCommand::List), mode).await?;
        }
        RouteCommand::AddRule {
            field,
            pattern,
            target,
        } => {
            handle_rules(
                client,
                RulesCommand::Add {
                    field,
                    pattern,
                    target,
                },
                mode,
            )
            .await?;
        }
        RouteCommand::RemoveRule { id } => {
            handle_rules(client, RulesCommand::Remove { id }, mode).await?;
        }
    }
    Ok(())
}

async fn handle_toggle(
    client: &KlangClient,
    control: &str,
    target: String,
    action: ToggleArg,
    mode: OutputMode,
) -> Result<()> {
    let toggle_action = ToggleAction::from(action);
    let params = ToggleTargetParams {
        target: target.clone(),
        action: toggle_action,
    };
    match control {
        "mute" => client.set_mute(&params).await?,
        "solo" => client.set_solo(&params).await?,
        "mono" => client.set_mono(&params).await?,
        other => bail!("unknown toggle control {other:?}"),
    }
    mode.emit(&toggle_json(control, &target, toggle_action), |_| {
        println!("{target}: {control} updated");
    })
}

async fn handle_profile(
    client: &KlangClient,
    action: ProfileCommand,
    mode: OutputMode,
) -> Result<()> {
    match action {
        ProfileCommand::List => {
            let profiles = client.list_profiles().await?;
            mode.emit(&profiles, |p| output::print_profiles(p))?;
        }
        ProfileCommand::Create {
            name,
            empty,
            no_load,
        } => {
            let summary = client
                .create_profile(&CreateProfileParams {
                    name,
                    copy_current: !empty,
                    load: !no_load,
                })
                .await?;
            mode.emit(&summary, |s| {
                let state = if s.active { " (active)" } else { "" };
                println!("created profile {:?}{state}", s.name);
            })?;
        }
        ProfileCommand::Load { name } => {
            client
                .load_profile(&ProfileNameParams { name: name.clone() })
                .await?;
            mode.emit(&serde_json::json!({ "loaded": name }), |_| {
                println!("loaded profile {name:?}");
            })?;
        }
        ProfileCommand::Save { name } => {
            client
                .save_profile(&ProfileNameParams { name: name.clone() })
                .await?;
            mode.emit(&serde_json::json!({ "saved": name }), |_| {
                println!("saved profile {name:?}");
            })?;
        }
        ProfileCommand::Delete { name } => {
            client
                .delete_profile(&ProfileNameParams { name: name.clone() })
                .await?;
            mode.emit(&serde_json::json!({ "deleted": name }), |_| {
                println!("deleted profile {name:?}");
            })?;
        }
        ProfileCommand::Export { name, out } => {
            let toml = client
                .export_profile(&ProfileNameParams { name: name.clone() })
                .await?;
            write_or_print_text(
                out.as_deref(),
                &toml,
                &serde_json::json!({ "name": name, "toml": toml }),
                mode,
            )?;
        }
        ProfileCommand::Import { name, file, load } => {
            let toml = fs::read_to_string(&file)
                .with_context(|| format!("reading profile TOML {}", file.display()))?;
            let summary = client
                .import_profile(&ImportProfileParams { name, toml, load })
                .await?;
            mode.emit(&summary, |s| {
                let state = if s.active { " (active)" } else { "" };
                println!("imported profile {:?}{state}", s.name);
            })?;
        }
        ProfileCommand::Hold { .. } | ProfileCommand::Watch { .. } => {
            bail!("profile hold/watch is handled before command dispatch");
        }
    }
    Ok(())
}

async fn handle_config(
    client: &KlangClient,
    action: ConfigCommand,
    mode: OutputMode,
) -> Result<()> {
    match action {
        ConfigCommand::Show => {
            let cfg = client.get_config().await?;
            mode.emit(&cfg, |c| {
                println!(
                    "default_profile={}  auto_save={}  max_gain_db={:.1}  undo_limit={}  telemetry_fps={}  remember_app_routes={}",
                    output::sanitize_terminal(&c.default_profile),
                    c.auto_save,
                    c.max_gain_db,
                    c.undo_limit,
                    c.telemetry_fps,
                    c.remember_app_routes,
                );
            })?;
        }
        ConfigCommand::Set {
            auto_save,
            default_profile,
            max_gain_db,
            remember_app_routes,
        } => {
            let cfg = client
                .update_config(&UpdateGlobalSettingsParams {
                    default_profile,
                    max_gain_db,
                    undo_limit: None,
                    telemetry_fps: None,
                    remember_app_routes,
                    auto_save,
                })
                .await?;
            mode.emit(&cfg, |c| {
                println!(
                    "updated settings: default_profile={}  auto_save={}  max_gain_db={:.1}  remember_app_routes={}",
                    output::sanitize_terminal(&c.default_profile),
                    c.auto_save,
                    c.max_gain_db,
                    c.remember_app_routes,
                );
            })?;
        }
        ConfigCommand::Export { out } => {
            let exported = client.export_settings().await?;
            write_or_print_text(out.as_deref(), &exported.toml, &exported, mode)?;
        }
        ConfigCommand::Import {
            file,
            mode: import_mode,
            no_reload,
        } => {
            let toml = fs::read_to_string(&file)
                .with_context(|| format!("reading settings bundle {}", file.display()))?;
            let result = client
                .import_settings(&SettingsImportParams {
                    toml,
                    mode: import_mode.into(),
                    reload_active_profile: !no_reload,
                })
                .await?;
            mode.emit(&result, |res| {
                println!(
                    "imported settings (global={}, midi={}, profiles={}, presets={})",
                    res.global_updated,
                    res.midi_updated,
                    res.profiles_imported.len(),
                    res.presets_imported.len(),
                );
                for w in &res.warnings {
                    println!("warning: {}", output::sanitize_terminal(w));
                }
            })?;
        }
    }
    Ok(())
}

async fn handle_migrate(
    client: &KlangClient,
    action: MigrateCommand,
    mode: OutputMode,
) -> Result<()> {
    match action {
        MigrateCommand::Easyeffects { action } => match action {
            EasyEffectsMigrateCommand::Discover { path } => {
                let found = client
                    .discover_easyeffects(&DiscoverEasyEffectsParams {
                        path: path.map(|p| p.display().to_string()),
                    })
                    .await?;
                mode.emit(&found, print_easyeffects_discovery)?;
            }
            EasyEffectsMigrateCommand::Preset {
                file,
                target,
                direction,
                save_presets,
                replace,
            } => {
                let contents = fs::read_to_string(&file)
                    .with_context(|| format!("reading EasyEffects preset {}", file.display()))?;
                let res = client
                    .import_easyeffects_preset(&ImportEasyEffectsPresetParams {
                        contents,
                        direction: direction.map(Into::into),
                        target,
                        save_presets_prefix: save_presets,
                        replace_chain: replace,
                    })
                    .await?;
                mode.emit(&res, |r| {
                    println!(
                        "converted {:?} EasyEffects preset: {} effect(s), {} saved preset(s), {} skipped",
                        r.direction,
                        r.slots.len(),
                        r.saved_presets.len(),
                        r.skipped_plugins.len(),
                    );
                    print_easyeffects_diagnostics(&r.skipped_plugins, &r.warnings);
                })?;
            }
            EasyEffectsMigrateCommand::All {
                path,
                profile,
                no_presets,
                load,
            } => {
                let res = client
                    .migrate_easyeffects(&MigrateEasyEffectsParams {
                        path: path.map(|p| p.display().to_string()),
                        profile_name: profile,
                        save_presets: !no_presets,
                        load_profile: load,
                    })
                    .await?;
                mode.emit(&res, |r| {
                    println!(
                        "migrated EasyEffects into profile {:?} (loaded={}): {} preset(s), {} device(s) mapped, {} saved preset(s), {} skipped plugin(s)",
                        r.profile_name,
                        r.profile_loaded,
                        r.migrated_presets.len(),
                        r.mapped_devices.len(),
                        r.saved_presets.len(),
                        r.skipped_plugins.len(),
                    );
                    for dev in &r.mapped_devices {
                        println!("  device_fx: {}", output::sanitize_terminal(dev));
                    }
                    print_easyeffects_diagnostics(&r.skipped_plugins, &r.warnings);
                })?;
            }
        },
    }
    Ok(())
}

fn print_easyeffects_discovery(d: &klang_protocol::EasyEffectsDiscoveryResult) {
    if d.config_dirs.is_empty() {
        println!("no EasyEffects config directories found");
        return;
    }
    println!("dirs: {}", d.config_dirs.join(", "));
    println!(
        "presets: {}  autoloads: {}",
        d.presets.len(),
        d.autoloads.len()
    );
    for p in &d.presets {
        println!(
            "  [{:?}] {}\t{}",
            p.direction,
            output::sanitize_terminal(&p.name),
            output::sanitize_terminal(&p.path),
        );
    }
    for a in &d.autoloads {
        println!(
            "  autoload [{:?}] {} -> {}",
            a.direction,
            output::sanitize_terminal(&a.device),
            output::sanitize_terminal(&a.preset_name),
        );
    }
    for w in &d.warnings {
        println!("warning: {}", output::sanitize_terminal(w));
    }
}

fn print_easyeffects_diagnostics(
    skipped: &[klang_protocol::SkippedEasyEffectsPluginInfo],
    warnings: &[String],
) {
    for item in skipped {
        println!(
            "  skipped {}: {}",
            output::sanitize_terminal(&item.plugin_key),
            output::sanitize_terminal(&item.reason),
        );
    }
    for w in warnings {
        println!("  warning: {}", output::sanitize_terminal(w));
    }
}

async fn handle_devices(
    client: &KlangClient,
    action: DevicesCommand,
    mode: OutputMode,
) -> Result<()> {
    match action {
        DevicesCommand::List => {
            let devices = client.list_devices().await?;
            mode.emit(&devices, |list| {
                if list.is_empty() {
                    println!("no hardware device bindings configured");
                    return;
                }
                for d in list {
                    let target = d.resolved_node_name.as_deref().unwrap_or("(disconnected)");
                    let fb = if d.using_fallback { " [fallback]" } else { "" };
                    println!(
                        "{:<16} -> {}{fb}  fx={}",
                        output::sanitize_terminal(&d.alias),
                        output::sanitize_terminal(target),
                        d.dsp_chain.len(),
                    );
                }
            })?;
        }
        DevicesCommand::Set {
            alias,
            kind,
            node_name,
            serial,
            bluetooth,
            description,
            fallback,
        } => {
            let info = client
                .set_device_binding(&SetDeviceBindingParams {
                    alias,
                    kind: kind.map(Into::into),
                    node_name,
                    device_serial: serial,
                    bluetooth_address: bluetooth,
                    description,
                    fallback,
                    dsp_chain: None,
                })
                .await?;
            mode.emit(&info, |d| {
                let target = d.resolved_node_name.as_deref().unwrap_or("(disconnected)");
                println!(
                    "saved device binding {:?} -> {}",
                    output::sanitize_terminal(&d.alias),
                    output::sanitize_terminal(target),
                );
            })?;
        }
        DevicesCommand::Remove { alias } => {
            client
                .remove_device_binding(&RemoveDeviceBindingParams {
                    alias: alias.clone(),
                })
                .await?;
            mode.emit(&serde_json::json!({ "removed": alias }), |_| {
                println!(
                    "removed device binding {:?}",
                    output::sanitize_terminal(&alias)
                );
            })?;
        }
    }
    Ok(())
}

fn write_or_print_text<T: Serialize>(
    out: Option<&std::path::Path>,
    text: &str,
    json_value: &T,
    mode: OutputMode,
) -> Result<()> {
    if let Some(path) = out {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, text).with_context(|| format!("writing {}", path.display()))?;
        mode.emit(
            &serde_json::json!({ "written": path.display().to_string() }),
            |_| println!("wrote {}", path.display()),
        )
    } else {
        mode.emit(json_value, |_| print!("{text}"))
    }
}

async fn handle_plugin(
    client: &KlangClient,
    action: PluginCommand,
    mode: OutputMode,
) -> Result<()> {
    match action {
        PluginCommand::List => {
            let plugins = client.list_plugins().await?;
            mode.emit(&plugins, |list| {
                if list.is_empty() {
                    println!("no plugins discovered");
                    return;
                }
                for p in list {
                    print_plugin_line(p);
                }
            })?;
        }
        PluginCommand::Status { id } => {
            let info = client.plugin_status(&PluginIdParams { id }).await?;
            mode.emit(&info, print_plugin_line)?;
        }
        PluginCommand::Enable { id } => {
            let info = client.enable_plugin(&PluginIdParams { id }).await?;
            mode.emit(&info, print_plugin_line)?;
        }
        PluginCommand::Disable { id } => {
            let info = client.disable_plugin(&PluginIdParams { id }).await?;
            mode.emit(&info, print_plugin_line)?;
        }
        PluginCommand::Reload { id } => {
            let info = client.reload_plugin(&PluginIdParams { id }).await?;
            mode.emit(&info, print_plugin_line)?;
        }
        PluginCommand::Logs { id, lines } => {
            let logs = client
                .plugin_logs(&PluginLogsParams {
                    id,
                    lines: Some(lines),
                })
                .await?;
            mode.emit(&logs, |res| {
                for line in &res.lines {
                    println!("{}", output::sanitize_terminal(line));
                }
            })?;
        }
    }
    Ok(())
}

async fn handle_dsp(client: &KlangClient, action: DspCommand, mode: OutputMode) -> Result<()> {
    match action {
        DspCommand::Plugins => {
            let plugins = client.list_dsp_plugins().await?;
            mode.emit(&plugins, |list| {
                if list.is_empty() {
                    println!("no CLAP or LV2 plugins discovered");
                    return;
                }
                for p in list {
                    let fmt_str = match p.format {
                        klang_protocol::DspPluginFormat::Clap => "clap",
                        klang_protocol::DspPluginFormat::Lv2 => "lv2",
                    };
                    println!(
                        "{fmt_str}\t{}\t{}\t{}",
                        output::sanitize_terminal(&p.id),
                        output::sanitize_terminal(&p.name),
                        output::sanitize_terminal(&p.bundle_path),
                    );
                }
            })?;
        }
        DspCommand::PluginParams { format, plugin } => {
            let params = client
                .dsp_plugin_params(&klang_protocol::DspPluginParamsRequest {
                    format: format.into(),
                    plugin_id: plugin,
                })
                .await?;
            mode.emit(&params, |list| {
                if list.is_empty() {
                    println!("no parameters exposed");
                    return;
                }
                for p in list {
                    let unit = p.unit.as_deref().unwrap_or("");
                    println!(
                        "{}\t{}\t[{}, {}]\tdefault={}\tcurrent={}{}",
                        output::sanitize_terminal(&p.id),
                        output::sanitize_terminal(&p.name),
                        p.min,
                        p.max,
                        p.default,
                        p.current,
                        output::sanitize_terminal(unit),
                    );
                }
            })?;
        }
        DspCommand::ImportAutoeq {
            target,
            file,
            save_preset,
        } => {
            let contents = fs::read_to_string(&file)
                .with_context(|| format!("reading AutoEQ profile {}", file.display()))?;
            let slot = client
                .import_autoeq(&ImportAutoEqParams {
                    target: target.clone(),
                    contents,
                })
                .await?;
            if let Some(preset_name) = save_preset {
                client
                    .save_preset(&SavePresetParams {
                        effect: "parametric_eq".to_owned(),
                        name: preset_name,
                        params: slot.effect.clone(),
                    })
                    .await?;
            }
            mode.emit(&slot, |s| {
                println!(
                    "imported AutoEQ onto {} (slot {})",
                    output::sanitize_terminal(&target),
                    output::sanitize_terminal(&s.slot_id),
                );
            })?;
        }
        DspCommand::ExportAutoeq { target, out } => {
            let text = client
                .export_autoeq(&TargetNodeParams {
                    target: target.clone(),
                })
                .await?;
            write_or_print_text(
                out.as_deref(),
                &text,
                &serde_json::json!({ "target": target, "autoeq": text }),
                mode,
            )?;
        }
    }
    Ok(())
}

async fn handle_script(
    client: &KlangClient,
    action: ScriptCommand,
    mode: OutputMode,
) -> Result<()> {
    match action {
        ScriptCommand::List => {
            let scripts = client.list_scripts().await?;
            mode.emit(&scripts, |list| {
                if list.is_empty() {
                    println!("no Luau scripts discovered");
                    return;
                }
                for s in list {
                    print_script_line(s);
                }
            })?;
        }
        ScriptCommand::Reload => {
            let scripts = client.reload_scripts().await?;
            mode.emit(&scripts, |list| {
                println!("reloaded {} Luau script(s)", list.len());
                for s in list {
                    print_script_line(s);
                }
            })?;
        }
        ScriptCommand::Check { file } => {
            let source = fs::read_to_string(&file)
                .with_context(|| format!("reading Luau script {}", file.display()))?;
            let result = client
                .check_script(&ScriptCheckParams {
                    path: Some(file.display().to_string()),
                    source: Some(source),
                })
                .await?;
            mode.emit(&result, |res| {
                for w in &res.warnings {
                    println!("warning: {}", output::sanitize_terminal(w));
                }
                for e in &res.errors {
                    println!("error: {}", output::sanitize_terminal(e));
                }
                if res.ok {
                    let hooks = if res.hooks.is_empty() {
                        "none".to_owned()
                    } else {
                        res.hooks.join(", ")
                    };
                    let path_str = file.display().to_string();
                    println!(
                        "ok: {} (hooks: {})",
                        output::sanitize_terminal(&path_str),
                        output::sanitize_terminal(&hooks),
                    );
                }
            })?;
            if !result.ok {
                bail!("script check failed for {}", file.display());
            }
        }
        ScriptCommand::Types { out } => {
            let types = client.script_types().await?;
            if let Some(path) = out {
                if let Some(parent) = path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    fs::create_dir_all(parent)?;
                }
                fs::write(&path, &types.content)
                    .with_context(|| format!("writing {}", path.display()))?;
                mode.emit(
                    &serde_json::json!({ "written": path.display().to_string() }),
                    |_| println!("wrote {}", path.display()),
                )?;
            } else {
                mode.emit(&types, |t| print!("{}", t.content))?;
            }
        }
    }
    Ok(())
}

fn print_script_line(info: &ScriptInfo) {
    let status = if info.loaded { "loaded" } else { "error" };
    let hooks = if info.hooks.is_empty() {
        "-".to_owned()
    } else {
        info.hooks.join(",")
    };
    println!(
        "{}\t{status}\thooks=[{}]\t{}",
        output::sanitize_terminal(&info.name),
        output::sanitize_terminal(&hooks),
        output::sanitize_terminal(&info.path),
    );
}

fn print_plugin_line(info: &PluginInfo) {
    let pid_str = info.pid.map_or_else(|| "-".to_owned(), |p| p.to_string());
    let enabled = if info.enabled { "enabled" } else { "disabled" };
    println!(
        "{}\t{}\t{:?}\tpid={pid_str}\trestarts={}\tv{}",
        output::sanitize_terminal(&info.id),
        enabled,
        info.state,
        info.restarts,
        output::sanitize_terminal(&info.version),
    );
}

fn toggle_json(control: &str, target: &str, action: ToggleAction) -> serde_json::Value {
    serde_json::json!({
        "target": target,
        control: action,
    })
}

async fn pump_watch_events(
    rx: &mut broadcast::Receiver<EventNotification>,
    mode: OutputMode,
) -> Result<()> {
    let json = mode.is_json();
    loop {
        match rx.recv().await {
            Ok(event) => {
                if json {
                    output::print_json_line(&event)?;
                } else {
                    output::print_event(&event);
                }
            }
            Err(RecvError::Lagged(skipped)) => {
                anyhow::bail!(
                    "event stream lagged and dropped {skipped} events; restart `klang watch` to resynchronize"
                );
            }
            Err(RecvError::Closed) => {
                anyhow::bail!("disconnected from klangd");
            }
        }
    }
}

async fn handle_midi(client: &KlangClient, action: MidiCommand, mode: OutputMode) -> Result<()> {
    match action {
        MidiCommand::Status => {
            let state = client.midi_state().await?;
            mode.emit(&state, output::print_midi_state)?;
        }
        MidiCommand::Enable { port } => {
            let state = client
                .set_midi_port_enabled(&SetMidiPortParams {
                    port_id: port,
                    enabled: true,
                })
                .await?;
            mode.emit(&state, output::print_midi_state)?;
        }
        MidiCommand::Disable { port } => {
            let state = client
                .set_midi_port_enabled(&SetMidiPortParams {
                    port_id: port,
                    enabled: false,
                })
                .await?;
            mode.emit(&state, output::print_midi_state)?;
        }
        MidiCommand::Remove { id } => {
            client
                .remove_midi_binding(&MidiBindingIdParams { id: id.clone() })
                .await?;
            mode.emit(&serde_json::json!({ "removed": id }), |_| {
                println!("Removed MIDI binding {}", output::sanitize_terminal(&id));
            })?;
        }
        MidiCommand::Deadband { ticks } => {
            let state = client
                .set_midi_config(&SetMidiConfigParams {
                    idle_deadband: Some(ticks),
                })
                .await?;
            mode.emit(&state, output::print_midi_state)?;
        }
        MidiCommand::Preset { name } => {
            let state = client
                .load_midi_preset(&LoadMidiPresetParams { preset: name })
                .await?;
            mode.emit(&state, output::print_midi_state)?;
        }
        MidiCommand::CancelLearn => {
            let state = client.cancel_midi_learn().await?;
            mode.emit(&state, output::print_midi_state)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use klang_protocol::{ClientSource, EventTopic, Revision};

    use super::*;

    fn sample_event(rev: u64) -> EventNotification {
        EventNotification {
            topic: EventTopic::Mixer,
            revision: Revision(rev),
            source: ClientSource::Cli,
            payload: serde_json::json!({ "rev": rev }),
        }
    }

    #[test]
    fn batch_stdin_contract_accepts_dash_file_and_positional() {
        let json = r#"[{"method":"mixer.set_mute","params":{"target":"mic","action":"disable"}}]"#;

        let mut stdin_file = std::io::Cursor::new(json.as_bytes());
        let from_file =
            read_batch_operations_from(Some(std::path::Path::new("-")), None, &mut stdin_file)
                .unwrap();
        assert_eq!(from_file.len(), 1);
        assert_eq!(
            from_file.first().map(|op| op.method.as_str()),
            Some("mixer.set_mute")
        );

        let mut stdin_positional = std::io::Cursor::new(json.as_bytes());
        let from_positional =
            read_batch_operations_from(None, Some("-"), &mut stdin_positional).unwrap();
        assert_eq!(from_positional, from_file);

        let mut stdin_default = std::io::Cursor::new(json.as_bytes());
        let from_default = read_batch_operations_from(None, None, &mut stdin_default).unwrap();
        assert_eq!(from_default, from_file);

        let mut stdin_unused = std::io::Cursor::new(Vec::new());
        assert!(
            read_batch_operations_from(
                Some(std::path::Path::new("/definitely/not/a/batch.json")),
                None,
                &mut stdin_unused,
            )
            .is_err()
        );
    }

    #[test]
    fn toggle_json_emits_requested_action() {
        assert_eq!(
            toggle_json("mute", "mic", ToggleAction::Disable),
            serde_json::json!({ "target": "mic", "mute": "disable" })
        );
        assert_eq!(
            toggle_json("solo", "comms", ToggleAction::Enable),
            serde_json::json!({ "target": "comms", "solo": "enable" })
        );
        assert_eq!(
            toggle_json("mono", "comms", ToggleAction::Toggle),
            serde_json::json!({ "target": "comms", "mono": "toggle" })
        );
    }

    #[tokio::test]
    async fn pump_watch_events_fails_on_lagged_receiver() {
        let (tx, mut rx) = broadcast::channel(1);
        tx.send(sample_event(1)).unwrap();
        tx.send(sample_event(2)).unwrap();
        tx.send(sample_event(3)).unwrap();

        let err = pump_watch_events(&mut rx, OutputMode::Json)
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("dropped 2 events"), "unexpected error: {msg}");
    }

    #[tokio::test]
    async fn pump_watch_events_returns_error_on_closed_channel() {
        let (tx, mut rx) = broadcast::channel(4);
        drop(tx);

        let err = pump_watch_events(&mut rx, OutputMode::Json)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("disconnected from klangd"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn read_stdin_text_rejects_oversized_input() {
        let oversized = vec![b' '; MAX_LINE_BYTES + 1];
        let mut cursor = std::io::Cursor::new(oversized);
        let err = read_stdin_text(&mut cursor).unwrap_err();
        assert!(
            err.to_string().contains("exceeds"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn read_stdin_text_reports_size_limit_when_multibyte_utf8_straddles_boundary() {
        let mut straddling = vec![b' '; MAX_LINE_BYTES];
        straddling.extend_from_slice("é".as_bytes());
        let mut cursor = std::io::Cursor::new(straddling);
        let err = read_stdin_text(&mut cursor).unwrap_err();
        assert!(
            err.to_string().contains("exceeds"),
            "unexpected error: {err}"
        );
    }
}
