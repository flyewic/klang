//! Flaky-test hunting: run tests many times under load.
//!
//! Uses `cargo nextest run --stress-count N` when nextest is installed (every iteration runs the
//! selected tests in parallel, as CI does); otherwise repeats `cargo test` N times. Stops at the
//! first failing iteration.

use std::process::Command;

use anyhow::{Context as _, Result, bail};

use crate::check::has_tool;

const DEFAULT_COUNT: u32 = 20;

pub(crate) fn run(args: &[&str]) -> Result<()> {
    let mut count = DEFAULT_COUNT;
    let mut package: Option<&str> = None;
    let mut filters: Vec<&str> = Vec::new();
    let mut rest = args.iter().copied();
    while let Some(arg) = rest.next() {
        match arg {
            "-n" | "--count" => {
                let value = rest.next().context("missing value after --count")?;
                count = value.parse().with_context(|| {
                    format!("--count must be a positive integer, got {value:?}")
                })?;
                if count == 0 {
                    bail!("--count must be at least 1");
                }
            }
            "-p" | "--package" => {
                package = Some(rest.next().context("missing value after --package")?);
            }
            flag if flag.starts_with('-') => {
                bail!("unknown flag for `cargo xtask stress`: {flag}")
            }
            filter => filters.push(filter),
        }
    }

    let scope: Vec<&str> = package.map_or_else(|| vec!["--workspace"], |p| vec!["-p", p]);
    if has_tool("cargo-nextest") {
        let count_arg = count.to_string();
        let mut nextest = vec!["nextest", "run", "--no-tests=fail", "--stress-count"];
        nextest.push(&count_arg);
        nextest.extend(&scope);
        nextest.extend(&filters);
        println!("==> nextest stress ×{count}");
        return run_cargo(&nextest).context("stress run failed");
    }

    println!("cargo-nextest not found; repeating `cargo test` {count} times");
    let mut test = vec!["test", "-q"];
    test.extend(&scope);
    if !filters.is_empty() {
        test.push("--");
        test.extend(&filters);
    }
    for iteration in 1..=count {
        println!("==> cargo test run {iteration}/{count}");
        run_cargo(&test).with_context(|| format!("failed on run {iteration} of {count}"))?;
    }
    println!("all {count} runs passed");
    Ok(())
}

fn run_cargo(args: &[&str]) -> Result<()> {
    let status = Command::new("cargo")
        .args(args)
        .status()
        .context("failed to launch cargo")?;
    if !status.success() {
        bail!("cargo exited with {status}");
    }
    Ok(())
}
