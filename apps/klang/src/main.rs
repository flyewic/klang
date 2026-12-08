//! `klang` CLI client for `klangd`.
#![expect(clippy::print_stdout, reason = "CLI stdout output")]

mod cli;
mod output;
mod skill;

use std::fs;
use std::io::Read as _;

use anyhow::{Context as _, Result, bail};
use clap::{CommandFactory as _, Parser as _};
use klang_client::{ClientConfig, KlangClient};
use klang_protocol::{
    AddRuleParams, AssignAppParams, BatchOperation, BatchParams, ClientSource, CreateVirtualParams,
    Decibels, DeleteVirtualParams, EventNotification, LinkId, LinkParams, ListNodesParams, NodeId,
    ProfileNameParams, RemoveRuleParams, Revision, SetDefaultParams, SetGainParams, ToggleAction,
    ToggleTargetParams, UndoRedoParams, UnlinkParams, UpdateVirtualParams,
};
use tokio::sync::broadcast::{self, error::RecvError};

use crate::cli::{
    Cli, Command, ProfileCommand, RouteCommand, RulesCommand, VirtualCommand, all_topics,
    parse_source_env,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputMode {
    Human,
    Json,
}

impl OutputMode {
    const fn is_json(self) -> bool {
        matches!(self, Self::Json)
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    cli.validate()?;

    if cli.skill {
        print!("{}", skill::SKILL_MANUAL);
        return Ok(());
    }

    let Some(command) = cli.command else {
        let mut cmd = Cli::command();
        cmd.print_help()?;
        println!();
        bail!("a subcommand (or `--skill`) is required");
    };

    // Parse batch input before opening a socket so invalid JSON/files fail fast
    // and reading stdin never blocks the Tokio client reader task.
    let preloaded_batch = if let Command::Batch {
        file, operations, ..
    } = &command
    {
        Some(read_batch_operations(
            file.as_deref(),
            operations.as_deref(),
        )?)
    } else {
        None
    };

    let source = resolve_source(cli.source)?;
    let mut config = ClientConfig::new("klang-cli", source);
    if let Some(socket) = cli.socket {
        config = config.with_socket_path(socket);
    }
    let client = KlangClient::connect(config)
        .await
        .context("connecting to klangd (is klangd running?)")?;

    let mode = if cli.json {
        OutputMode::Json
    } else {
        OutputMode::Human
    };
    dispatch(&client, command, preloaded_batch, mode).await
}

fn read_batch_operations(
    file: Option<&std::path::Path>,
    operations: Option<&str>,
) -> Result<Vec<BatchOperation>> {
    let raw = if let Some(path) = file {
        fs::read_to_string(path)
            .with_context(|| format!("reading batch operations from {}", path.display()))?
    } else if let Some(inline) = operations {
        inline.to_owned()
    } else {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .context("reading batch operations JSON from stdin")?;
        buf
    };
    serde_json::from_str(&raw).context("parsing batch operations JSON array")
}

fn resolve_source(cli_source: Option<cli::SourceArg>) -> Result<ClientSource> {
    if let Some(source) = cli_source {
        return Ok(source.into());
    }
    if let Ok(raw) = std::env::var("KLANG_SOURCE")
        && !raw.trim().is_empty()
    {
        return parse_source_env(&raw);
    }
    Ok(ClientSource::Cli)
}

#[expect(clippy::too_many_lines, reason = "top-level CLI subcommand dispatcher")]
async fn dispatch(
    client: &KlangClient,
    command: Command,
    preloaded_batch: Option<Vec<BatchOperation>>,
    mode: OutputMode,
) -> Result<()> {
    let json = mode.is_json();
    match command {
        Command::Status => {
            let status = client.status().await?;
            if json {
                output::print_json(&status)?;
            } else {
                output::print_status(&status);
            }
        }
        Command::Nodes { kind, managed } => {
            let nodes = client
                .list_nodes(&ListNodesParams {
                    kind: kind.map(Into::into),
                    klang_managed_only: managed.then_some(true),
                })
                .await?;
            if json {
                output::print_json(&nodes)?;
            } else {
                output::print_nodes(&nodes);
            }
        }
        Command::Virtual { action } => match action {
            VirtualCommand::List => {
                let nodes = client.list_virtual().await?;
                if json {
                    output::print_json(&nodes)?;
                } else {
                    output::print_virtual_nodes(&nodes);
                }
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
                if json {
                    output::print_json(&created)?;
                } else {
                    println!(
                        "created virtual {:?} ({})",
                        created.id,
                        output::sanitize_terminal(&created.label)
                    );
                }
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
                if json {
                    output::print_json(&updated)?;
                } else {
                    println!(
                        "updated virtual {:?} ({})",
                        updated.id,
                        output::sanitize_terminal(&updated.label)
                    );
                }
            }
            VirtualCommand::Delete { id } => {
                client
                    .delete_virtual(&DeleteVirtualParams { id: id.clone() })
                    .await?;
                if json {
                    output::print_json(&serde_json::json!({ "deleted": id }))?;
                } else {
                    println!("deleted virtual {id:?}");
                }
            }
        },
        Command::Link {
            output_node,
            input_node,
        } => {
            let links = client
                .link(&LinkParams {
                    output_node: NodeId(output_node),
                    input_node: NodeId(input_node),
                    port_pairs: Vec::new(),
                })
                .await?;
            if json {
                output::print_json(&links)?;
            } else {
                println!(
                    "linked node {output_node} -> {input_node} ({} link(s))",
                    links.len()
                );
            }
        }
        Command::Unlink {
            id,
            output_node,
            input_node,
        } => {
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
            if json {
                output::print_json(&serde_json::json!({ "unlinked": params }))?;
            } else {
                match params {
                    UnlinkParams::ById { link_id } => println!("removed link {}", link_id.0),
                    UnlinkParams::ByNodes {
                        output_node: out_id,
                        input_node: in_id,
                    } => println!("unlinked node {} -> {}", out_id.0, in_id.0),
                }
            }
        }
        Command::Default { kind, node_id } => {
            let kind = klang_protocol::VirtualNodeKind::from(kind);
            client
                .set_default(&SetDefaultParams {
                    kind,
                    node_id: NodeId(node_id),
                })
                .await?;
            if json {
                output::print_json(&serde_json::json!({
                    "kind": kind,
                    "node_id": node_id,
                }))?;
            } else {
                println!("set default {kind:?} to node {node_id}");
            }
        }
        Command::Rules { action } => match action {
            RulesCommand::List => {
                let rules = client.list_rules().await?;
                if json {
                    output::print_json(&rules)?;
                } else {
                    output::print_rules(&rules);
                }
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
                if json {
                    output::print_json(&rule)?;
                } else {
                    println!("added rule {}", rule.id);
                }
            }
            RulesCommand::Remove { id } => {
                client
                    .remove_rule(&RemoveRuleParams { id: id.clone() })
                    .await?;
                if json {
                    output::print_json(&serde_json::json!({ "removed": id }))?;
                } else {
                    println!("removed rule {id}");
                }
            }
        },
        Command::Route { action } => match action {
            RouteCommand::List => {
                let apps = client.list_apps().await?;
                if json {
                    output::print_json(&apps)?;
                } else {
                    output::print_apps(&apps);
                }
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
                        remember,
                    })
                    .await?;
                if json {
                    output::print_json(&serde_json::json!({
                        "app_node_id": app_node_id,
                        "target": target,
                        "remember": remember,
                    }))?;
                } else {
                    println!("routed app {app_node_id} -> {target}");
                }
            }
            RouteCommand::Rules => {
                let rules = client.list_rules().await?;
                if json {
                    output::print_json(&rules)?;
                } else {
                    output::print_rules(&rules);
                }
            }
            RouteCommand::AddRule {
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
                if json {
                    output::print_json(&rule)?;
                } else {
                    println!("added rule {}", rule.id);
                }
            }
            RouteCommand::RemoveRule { id } => {
                client
                    .remove_rule(&RemoveRuleParams { id: id.clone() })
                    .await?;
                if json {
                    output::print_json(&serde_json::json!({ "removed": id }))?;
                } else {
                    println!("removed rule {id}");
                }
            }
        },
        Command::Gain { target, db } => {
            let gain_db = Decibels::new(db)?;
            client
                .set_gain(&SetGainParams {
                    target: target.clone(),
                    gain_db,
                })
                .await?;
            if json {
                output::print_json(&serde_json::json!({ "target": target, "gain_db": gain_db }))?;
            } else {
                println!("{target}: {gain_db}");
            }
        }
        Command::Mute { target, action } => {
            let toggle_action = ToggleAction::from(action);
            client
                .set_mute(&ToggleTargetParams {
                    target: target.clone(),
                    action: toggle_action,
                })
                .await?;
            if json {
                output::print_json(&toggle_json("mute", &target, toggle_action))?;
            } else {
                println!("{target}: mute updated");
            }
        }
        Command::Solo { target, action } => {
            let toggle_action = ToggleAction::from(action);
            client
                .set_solo(&ToggleTargetParams {
                    target: target.clone(),
                    action: toggle_action,
                })
                .await?;
            if json {
                output::print_json(&toggle_json("solo", &target, toggle_action))?;
            } else {
                println!("{target}: solo updated");
            }
        }
        Command::Mono { target, action } => {
            let toggle_action = ToggleAction::from(action);
            client
                .set_mono(&ToggleTargetParams {
                    target: target.clone(),
                    action: toggle_action,
                })
                .await?;
            if json {
                output::print_json(&toggle_json("mono", &target, toggle_action))?;
            } else {
                println!("{target}: mono updated");
            }
        }
        Command::Profile { action } => match action {
            ProfileCommand::List => {
                let profiles = client.list_profiles().await?;
                if json {
                    output::print_json(&profiles)?;
                } else {
                    output::print_profiles(&profiles);
                }
            }
            ProfileCommand::Load { name } => {
                client
                    .load_profile(&ProfileNameParams { name: name.clone() })
                    .await?;
                if json {
                    output::print_json(&serde_json::json!({ "loaded": name }))?;
                } else {
                    println!("loaded profile {name:?}");
                }
            }
            ProfileCommand::Save { name } => {
                client
                    .save_profile(&ProfileNameParams { name: name.clone() })
                    .await?;
                if json {
                    output::print_json(&serde_json::json!({ "saved": name }))?;
                } else {
                    println!("saved profile {name:?}");
                }
            }
            ProfileCommand::Delete { name } => {
                client
                    .delete_profile(&ProfileNameParams { name: name.clone() })
                    .await?;
                if json {
                    output::print_json(&serde_json::json!({ "deleted": name }))?;
                } else {
                    println!("deleted profile {name:?}");
                }
            }
        },
        Command::Undo { count } => {
            let entries = client.undo(&UndoRedoParams { count }).await?;
            if json {
                output::print_json(&entries)?;
            } else {
                output::print_history(&entries);
            }
        }
        Command::Redo { count } => {
            let entries = client.redo(&UndoRedoParams { count }).await?;
            if json {
                output::print_json(&entries)?;
            } else {
                output::print_history(&entries);
            }
        }
        Command::History => {
            let entries = client.history().await?;
            if json {
                output::print_json(&entries)?;
            } else {
                output::print_history(&entries);
            }
        }
        Command::Batch {
            label,
            expected_revision,
            file,
            operations,
        } => {
            let ops = match preloaded_batch {
                Some(ops) => ops,
                None => read_batch_operations(file.as_deref(), operations.as_deref())?,
            };
            let entry = client
                .batch(&BatchParams {
                    label,
                    expected_revision: expected_revision.map(Revision),
                    operations: ops,
                })
                .await?;
            if json {
                output::print_json(&entry)?;
            } else {
                println!(
                    "batch committed (rev {}): {}",
                    entry.revision.0,
                    output::sanitize_terminal(&entry.label)
                );
            }
        }
        Command::Watch { topics } => {
            let topics = if topics.is_empty() {
                all_topics()
            } else {
                topics.into_iter().map(Into::into).collect()
            };
            let mut rx = client.events();
            client.subscribe(topics).await?;
            pump_watch_events(&mut rx, mode).await?;
        }
        Command::Schema => {
            let schema = client.schema().await?;
            output::print_json(&schema)?;
        }
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use klang_protocol::{EventTopic, Revision};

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
}
