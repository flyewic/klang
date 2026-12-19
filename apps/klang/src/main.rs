//! `klang` CLI client for `klangd`.
#![expect(clippy::print_stdout, reason = "CLI stdout output")]

mod args;
mod cli;
mod commands;
mod output;
mod profile_lease;
mod skill;

use std::process::ExitCode;

use anyhow::{Context as _, Result, bail};
use clap::{CommandFactory as _, Parser as _};
use klang_client::{ClientConfig, KlangClient};
use klang_protocol::{ClientSource, resolve_control_socket_path};

use crate::args::{SourceArg, parse_source_env};
use crate::cli::{Cli, Command, EngineCommand, ProfileCommand};
use crate::commands::{OutputMode, RestartWait, dispatch, read_batch_operations, restart_engine};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<ExitCode> {
    let cli = Cli::parse();
    cli.validate()?;

    if cli.skill {
        print!("{}", skill::SKILL_MANUAL);
        return Ok(ExitCode::SUCCESS);
    }

    let Some(command) = cli.command else {
        let mut cmd = Cli::command();
        cmd.print_help()?;
        println!();
        bail!("a subcommand (or `--skill`) is required");
    };

    let source = resolve_source(cli.source)?;
    let socket_path = resolve_control_socket_path(cli.socket);

    if let Command::Profile {
        action: ProfileCommand::Watch { config_dir },
    } = command
    {
        profile_lease::run_watch(&socket_path, config_dir, source).await?;
        return Ok(ExitCode::SUCCESS);
    }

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

    let config = ClientConfig::new("klang-cli", source).with_socket_path(socket_path);
    let client = KlangClient::connect(config.clone())
        .await
        .context("connecting to klangd (is klangd running?)")?;

    if let Command::Profile {
        action:
            ProfileCommand::Hold {
                profile,
                owner,
                priority,
                ttl_secs,
                command,
            },
    } = command
    {
        return profile_lease::run_hold(&client, &profile, &owner, priority, ttl_secs, &command)
            .await;
    }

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
        restart_engine(client, config, wait, mode).await?;
        return Ok(ExitCode::SUCCESS);
    }
    dispatch(&client, command, preloaded_batch, mode).await?;
    Ok(ExitCode::SUCCESS)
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
