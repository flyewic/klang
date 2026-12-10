//! Workspace verification gate: fmt, layering, schema check, clippy, nextest, and cargo-shear.

use std::process::Command;

use anyhow::{Context as _, Result, bail};

use crate::{deps, lint, schema};

pub(crate) fn run(args: &[&str]) -> Result<()> {
    let mut jobs: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args.get(i).copied() {
            Some("-j" | "--jobs") => {
                let value = args
                    .get(i + 1)
                    .copied()
                    .context("missing value after --jobs")?;
                jobs = Some(value.to_owned());
                i += 2;
            }
            Some(flag) => bail!("unknown flag for `cargo xtask check`: {flag}"),
            None => break,
        }
    }

    run_step("fmt", "cargo", &["fmt", "--all", "--check"])?;
    deps::run()?;
    lint::run()?;
    schema::run(&["--check"])?;

    let mut clippy_args = vec![
        "clippy",
        "--workspace",
        "--all-targets",
        "--",
        "-D",
        "warnings",
    ];
    let jobs_flag = jobs.as_deref();
    if let Some(j) = jobs_flag {
        clippy_args.insert(1, j);
        clippy_args.insert(1, "-j");
    }
    run_step("clippy", "cargo", &clippy_args)?;

    if has_tool("cargo-nextest") {
        let mut nextest_args = vec!["nextest", "run", "--workspace", "--no-tests=pass"];
        if let Some(j) = jobs_flag {
            nextest_args.extend(["--build-jobs", j, "--test-threads", j]);
        }
        run_step("nextest", "cargo", &nextest_args)?;
    } else {
        let mut test_args = vec!["test", "--workspace"];
        if let Some(j) = jobs_flag {
            test_args.extend(["-j", j]);
        }
        run_step("cargo test", "cargo", &test_args)?;
    }

    if has_tool("cargo-shear") {
        run_step("cargo-shear", "cargo", &["shear"])?;
    }

    println!("all checks passed");
    Ok(())
}

pub(crate) fn has_tool(binary: &str) -> bool {
    Command::new("sh")
        .args(["-c", &format!("command -v {binary} >/dev/null 2>&1")])
        .status()
        .is_ok_and(|s| s.success())
}

fn run_step(label: &str, program: &str, args: &[&str]) -> Result<()> {
    println!("==> {label}");
    let status = Command::new(program)
        .args(args)
        .status()
        .with_context(|| format!("failed to launch `{program}` for {label}"))?;
    if !status.success() {
        bail!("{label} failed with status {status}");
    }
    Ok(())
}
