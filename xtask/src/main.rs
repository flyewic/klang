//! Repository automation: `cargo xtask <command>`.
#![expect(clippy::print_stdout, reason = "CLI output")]

mod check;
mod commit_msg;
mod deps;
mod lint;
mod schema;
mod stress;

use std::path::Path;

use anyhow::{Context as _, Result, bail};

const USAGE: &str = "\
usage: cargo xtask <command>

commands:
  check [OPTIONS]   run fmt, crate layering, convention lints, schema check, clippy (-D warnings), nextest, and cargo-shear
                    -j, --jobs N   cap parallelism across cargo and nextest
  deps              enforce crate layering and library error-crate rules (docs/architecture.md)
  lint              enforce repo conventions, protocol/doc sync, Luau parity, and CLI hygiene
  schema [--check]  generate (or verify) docs/api/openrpc.json and docs/api/reference.md
  stress [OPTIONS] [FILTER...]
                    rerun tests to expose flakes (nextest --stress-count, else repeated cargo test)
                    -n, --count N     iterations (default 20)
                    -p, --package P   limit to one crate (default: whole workspace)
  commit-msg FILE   validate a commit message (git commit-msg hook)";

fn main() -> Result<()> {
    let invoked_from = std::env::current_dir()?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .context("xtask must live one level below the workspace root")?;
    std::env::set_current_dir(root)?;

    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["check", rest @ ..] => check::run(rest),
        ["deps"] => deps::run(),
        ["lint"] => lint::run(),
        ["schema", rest @ ..] => schema::run(rest),
        ["stress", rest @ ..] => stress::run(rest),
        ["commit-msg", file] => commit_msg::run(&invoked_from.join(file)),
        _ => bail!("{USAGE}"),
    }
}
