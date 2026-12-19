//! Workspace convention and doc-sync lints (`cargo xtask lint`).
//!
//! Enforces rules from `AGENTS.md`, `.agents/rust-conventions.md`, `docs/protocol.md`,
//! and `docs/plugins.md` so regressions are caught automatically by `cargo xtask check`:
//! 1. No em dashes (`\u{2014}`) in Rust source files.
//! 2. Every RPC method in `klang_protocol::openrpc_document()` is documented in `docs/protocol.md`.
//! 3. Every `DspEffectParams` variant is listed in `docs/protocol.md`, and `klang-engine`'s
//!    unfiltered `dsp.presets.list` discovers effect directories dynamically via `list_preset_effects`.
//! 4. `apps/klangd/assets/klang.d.luau` stays in sync with `ClientSource` and hookable `EventTopic`s.
//! 5. Untrusted fields printed in `apps/klang/src/commands.rs` pass through `sanitize_terminal`.
//! 6. Key docs do not reintroduce stale or contradicted status/design claims.
//! 7. `klang-pw` and `klang-plugin-host` copied lint tables match the workspace's, except `unsafe_code = "deny"`.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use klang_protocol::{ClientSource, EventTopic};
use serde_json::Value;

const EM_DASH: char = '\u{2014}';

const RUST_SCAN_ROOTS: &[&str] = &["crates", "apps", "xtask"];

const DOC_FRESHNESS_FILES: &[&str] = &[
    "AGENTS.md",
    "README.md",
    "docs/architecture.md",
    "docs/design.md",
    "docs/plugins.md",
    "docs/roadmap.md",
];

const STALE_DOC_PHRASES: &[&str] = &[
    "LuaJIT",
    "plugin:<id>",
    "*(Parked)*",
    "*(planned for M4)*",
    "*(planned for M5)*",
    "*(planned M5)*",
    "*(parked until M4)*",
    "built-in ALSA MIDI",
    "until native `clack-host` FFI",
    "klang-desktop",
];

pub(crate) fn run() -> Result<()> {
    let mut violations = Vec::new();

    check_no_em_dashes_in_rust(&mut violations)?;
    check_protocol_docs_and_dsp_effects(&mut violations)?;
    check_luau_types_parity(&mut violations)?;
    check_cli_output_sanitization(&mut violations)?;
    check_docs_no_stale_terms(&mut violations)?;
    check_pw_lints_mirror_workspace(&mut violations)?;

    if !violations.is_empty() {
        bail!(
            "convention lint violations ({}):\n  {}",
            violations.len(),
            violations.join("\n  ")
        );
    }
    println!("convention lints ok");
    Ok(())
}

fn check_no_em_dashes_in_rust(violations: &mut Vec<String>) -> Result<()> {
    let mut files = Vec::new();
    for root in RUST_SCAN_ROOTS {
        collect_rs_files(Path::new(root), &mut files)?;
    }
    files.sort();
    for path in files {
        let content =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        find_em_dashes(&path.display().to_string(), &content, violations);
    }
    Ok(())
}

fn find_em_dashes(label: &str, content: &str, violations: &mut Vec<String>) {
    for (idx, line) in content.lines().enumerate() {
        if line.contains(EM_DASH) {
            violations.push(format!(
                "{label}:{}: em dash is disallowed in Rust source",
                idx + 1
            ));
        }
    }
}

/// Crates with narrow FFI surfaces (`klang-pw`, `klang-plugin-host`) cannot inherit the
/// workspace lints (`unsafe_code = "forbid"` blocks item-level `#[expect(unsafe_code)]`), so
/// they carry a copy; this keeps every copy identical apart from that one lint.
fn check_pw_lints_mirror_workspace(violations: &mut Vec<String>) -> Result<()> {
    const FFI_MANIFESTS: &[&str] = &[
        "crates/klang-alloc/Cargo.toml",
        "crates/klang-pw/Cargo.toml",
        "crates/klang-plugin-host/Cargo.toml",
    ];
    let root = fs::read_to_string("Cargo.toml").context("reading Cargo.toml")?;
    let expected: Vec<String> = lint_table_lines(&root, "[workspace.lints.")
        .into_iter()
        .map(|line| {
            line.replace("[workspace.lints.", "[lints.")
                .replace(r#"unsafe_code = "forbid""#, r#"unsafe_code = "deny""#)
        })
        .collect();
    for manifest in FFI_MANIFESTS {
        let contents =
            fs::read_to_string(manifest).with_context(|| format!("reading {manifest}"))?;
        let actual = lint_table_lines(&contents, "[lints.");
        if expected.is_empty() || expected != actual {
            violations.push(format!(
                "{manifest} lint tables must match the root Cargo.toml's \
                 [workspace.lints.*] tables, with only unsafe_code lowered to \"deny\""
            ));
        }
    }
    Ok(())
}

/// Non-comment, non-blank lines of every TOML table whose header starts with `prefix`.
fn lint_table_lines(manifest: &str, prefix: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut inside = false;
    for raw in manifest.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            inside = line.starts_with(prefix);
        }
        if inside && !line.is_empty() && !line.starts_with('#') {
            lines.push(line.to_owned());
        }
    }
    lines
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(dir).with_context(|| format!("reading dir {}", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n == "target") {
                continue;
            }
            collect_rs_files(&path, out)?;
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
    Ok(())
}

fn check_protocol_docs_and_dsp_effects(violations: &mut Vec<String>) -> Result<()> {
    let doc = klang_protocol::openrpc_document();
    let protocol_md = fs::read_to_string("docs/protocol.md").context("reading docs/protocol.md")?;

    if let Some(methods) = doc.get("methods").and_then(Value::as_array) {
        for m in methods {
            if let Some(name) = m.get("name").and_then(Value::as_str)
                && !protocol_md.contains(&format!("`{name}`"))
            {
                violations.push(format!(
                    "docs/protocol.md is missing RPC method `{name}` (keep docs/protocol.md in sync)"
                ));
            }
        }
    }

    // Extract every `DspEffectParams` variant `"type"` discriminator from the generated schema
    // and ensure `docs/protocol.md` includes it and `klang-engine` discovers preset effects dynamically.
    let dispatch_rs = fs::read_to_string("crates/klang-engine/src/engine/dispatch.rs")
        .context("reading crates/klang-engine/src/engine/dispatch.rs")?;
    if !dispatch_rs.contains("list_preset_effects") {
        violations.push(
            "crates/klang-engine/src/engine/dispatch.rs must use ConfigStore::list_preset_effects in dsp.presets.list"
                .to_owned(),
        );
    }
    for effect_tag in extract_dsp_effect_tags(&doc) {
        if !protocol_md.contains(&format!("`{effect_tag}`")) {
            violations.push(format!(
                "docs/protocol.md is missing DspEffectParams variant `{effect_tag}`"
            ));
        }
    }

    Ok(())
}

fn extract_dsp_effect_tags(openrpc: &Value) -> Vec<String> {
    let mut tags = Vec::new();
    let Some(variants) = openrpc
        .pointer("/components/schemas/DspEffectParams/oneOf")
        .and_then(Value::as_array)
    else {
        return tags;
    };
    for variant in variants {
        if let Some(tag) = variant
            .pointer("/properties/type/const")
            .and_then(Value::as_str)
        {
            tags.push(tag.to_owned());
        }
    }
    tags
}

fn check_luau_types_parity(violations: &mut Vec<String>) -> Result<()> {
    let d_luau = fs::read_to_string("apps/klangd/assets/klang.d.luau")
        .context("reading apps/klangd/assets/klang.d.luau")?;
    validate_luau_types(&d_luau, violations);
    Ok(())
}

fn validate_luau_types(d_luau: &str, violations: &mut Vec<String>) {
    let sources = [
        ClientSource::Cli,
        ClientSource::Agent,
        ClientSource::Gui,
        ClientSource::Control,
        ClientSource::Script,
        ClientSource::Internal,
    ];
    for src in sources {
        if let Ok(encoded) = serde_json::to_string(&src)
            && !d_luau.contains(&encoded)
        {
            violations.push(format!(
                "apps/klangd/assets/klang.d.luau is missing ClientSource {encoded}"
            ));
        }
    }

    let hookable_topics = [
        EventTopic::Graph,
        EventTopic::Virtual,
        EventTopic::Route,
        EventTopic::Mixer,
        EventTopic::Dsp,
        EventTopic::Profile,
        EventTopic::Status,
        EventTopic::Midi,
        EventTopic::Services,
    ];
    for topic in hookable_topics {
        if let Ok(encoded) = serde_json::to_string(&topic)
            && !d_luau.contains(&encoded)
        {
            violations.push(format!(
                "apps/klangd/assets/klang.d.luau is missing EventTopic {encoded}"
            ));
        }
    }
    if d_luau.contains("\"history\"") {
        violations.push(
            "apps/klangd/assets/klang.d.luau must not advertise skipped \"history\" topic"
                .to_owned(),
        );
    }
}

fn check_cli_output_sanitization(violations: &mut Vec<String>) -> Result<()> {
    let path = "apps/klang/src/commands.rs";
    let content = fs::read_to_string(path).with_context(|| format!("reading {path}"))?;
    let non_test = content
        .split("\n#[cfg(test)]")
        .next()
        .unwrap_or(content.as_str());
    check_unsanitized_cli_prints(path, non_test, violations);
    Ok(())
}

fn check_unsanitized_cli_prints(label: &str, source: &str, violations: &mut Vec<String>) {
    // Untrusted external/daemon fields that must never be printed directly without `sanitize_terminal`.
    const UNSAFE_PATTERNS: &[&str] = &[
        "println!(\"{line}\")",
        "println!(\"warning: {w}\")",
        "println!(\"error: {e}\")",
    ];
    for (idx, line) in source.lines().enumerate() {
        let trimmed = line.trim();
        for pat in UNSAFE_PATTERNS {
            if trimmed.contains(pat) {
                violations.push(format!(
                    "{label}:{}: raw untrusted CLI print `{pat}` must use `output::sanitize_terminal`",
                    idx + 1
                ));
            }
        }
        if trimmed.contains("println!(")
            && (trimmed.contains("p.bundle_path")
                || trimmed.contains("info.path")
                || trimmed.contains("info.version"))
            && !trimmed.contains("sanitize_terminal")
        {
            violations.push(format!(
                "{label}:{}: printing external metadata without `output::sanitize_terminal`",
                idx + 1
            ));
        }
    }
}

fn check_docs_no_stale_terms(violations: &mut Vec<String>) -> Result<()> {
    for path in DOC_FRESHNESS_FILES {
        let content = fs::read_to_string(path).with_context(|| format!("reading {path}"))?;
        for (idx, line) in content.lines().enumerate() {
            for phrase in STALE_DOC_PHRASES {
                if line.contains(phrase) {
                    violations.push(format!(
                        "{path}:{}: stale/contradicted doc phrase `{phrase}`",
                        idx + 1
                    ));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_em_dash_in_rust_source() {
        let mut v = Vec::new();
        find_em_dashes("foo.rs", "let x = 1;\n// bad \u{2014} comment\n", &mut v);
        assert_eq!(v.len(), 1);
        assert!(v[0].contains("foo.rs:2"));
    }

    #[test]
    fn detects_missing_client_source_and_history_in_luau_types() {
        let mut v = Vec::new();
        validate_luau_types("export type EventTopic = \"history\" | \"mixer\"", &mut v);
        assert!(v.iter().any(|m| m.contains("history")));
        assert!(v.iter().any(|m| m.contains("\"control\"")));
    }

    #[test]
    fn detects_unsanitized_cli_prints() {
        let mut v = Vec::new();
        check_unsanitized_cli_prints(
            "commands.rs",
            "println!(\"{line}\");\nprintln!(\"{}\", info.version);\n",
            &mut v,
        );
        assert_eq!(v.len(), 2);
    }

    #[test]
    fn extracts_all_dsp_effect_tags_from_openrpc() {
        let doc = klang_protocol::openrpc_document();
        let tags = extract_dsp_effect_tags(&doc);
        assert!(tags.contains(&"parametric_eq".to_owned()));
        assert!(tags.contains(&"external".to_owned()));
    }
}
