//! `klang` CLI client for `klangd`.
#![expect(clippy::print_stdout, reason = "CLI stdout output")]

mod args;
mod cli;
mod commands;
mod output;
mod skill;

use anyhow::{Context as _, Result, bail};
use clap::{CommandFactory as _, Parser as _};
use klang_client::{ClientConfig, KlangClient};
use klang_protocol::{ClientSource, resolve_control_socket_path};

use crate::args::{SourceArg, parse_source_env};
use crate::cli::{Cli, Command, EngineCommand};
use crate::commands::{OutputMode, RestartWait, dispatch, read_batch_operations, restart_engine};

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
    let config = ClientConfig::new("klang-cli", source)
        .with_socket_path(resolve_control_socket_path(cli.socket));
    let client = KlangClient::connect(config.clone())
        .await
        .context("connecting to klangd (is klangd running?)")?;

    let mode = if cli.json {
        OutputMode::Json
    } else {
        OutputMode::Human
    };
    if let Command::Engine {
        action: EngineCommand::Restart { no_wait },
    } = command
    {
        let wait = if no_wait {
            RestartWait::NoWait
        } else {
            RestartWait::Wait
        };
        return restart_engine(client, config, wait, mode).await;
    }
    dispatch(&client, command, preloaded_batch, mode).await
}

fn resolve_source(cli_source: Option<SourceArg>) -> Result<ClientSource> {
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
