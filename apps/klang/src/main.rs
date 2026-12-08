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
use klang_protocol::ClientSource;

use crate::args::{SourceArg, parse_source_env};
use crate::cli::{Cli, Command};
use crate::commands::{OutputMode, dispatch, read_batch_operations};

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
    let socket = cli
        .socket
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| {
            std::env::var_os("KLANG_CONTROL_SOCKET")
                .map(std::path::PathBuf::from)
                .filter(|p| !p.as_os_str().is_empty())
        });
    if let Some(socket) = socket {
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
