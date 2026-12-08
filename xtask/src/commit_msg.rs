//! Validates commit messages against conventional commits with Klang scopes.
//! Wired as the `commit-msg` hook through `.githooks/commit-msg`.

use std::fs;
use std::path::Path;

use anyhow::{Context as _, Result, bail};

const TYPES: &[&str] = &[
    "feat", "fix", "perf", "refactor", "test", "docs", "build", "ci", "chore", "revert",
];

const SCOPES: &[&str] = &[
    "repo",
    "workspace",
    "tooling",
    "deps",
    "docs",
    "nix",
    "xtask",
    "protocol",
    "client",
    "config",
    "dsp",
    "effects",
    "pw",
    "engine",
    "daemon",
    "cli",
    "mcp",
    "gui",
    "control",
];

const MAX_HEADER: usize = 72;
const MAX_BODY_LINE: usize = 100;

pub(crate) fn run(path: &Path) -> Result<()> {
    let raw = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let problems = check(&raw);
    if problems.is_empty() {
        return Ok(());
    }
    bail!(
        "commit message validation failed:\n  {}\n\nexpected: <type>(<scope>): <subject>\n  types:  {}\n  scopes: {}",
        problems.join("\n  "),
        TYPES.join(", "),
        SCOPES.join(", ")
    );
}

fn check(raw: &str) -> Vec<String> {
    let lines: Vec<&str> = raw
        .lines()
        .take_while(|line| !line.starts_with("# ------------------------ >8"))
        .filter(|line| !line.starts_with('#'))
        .collect();
    let Some(header) = lines.first() else {
        return vec!["message is empty".to_owned()];
    };
    if ["Merge ", "Revert \"", "fixup! ", "squash! ", "amend! "]
        .iter()
        .any(|prefix| header.starts_with(prefix))
    {
        return Vec::new();
    }

    let mut problems = check_header(header);
    if let Some(second) = lines.get(1)
        && !second.is_empty()
    {
        problems.push("the second line must be blank".to_owned());
    }
    for line in lines.iter().skip(2) {
        if line.chars().count() > MAX_BODY_LINE && !line.contains("://") {
            problems.push(format!(
                "body line longer than {MAX_BODY_LINE} chars: {line:?}"
            ));
        }
    }
    problems
}

fn check_header(header: &str) -> Vec<String> {
    let mut problems = Vec::new();
    if header.chars().count() > MAX_HEADER {
        problems.push(format!("header longer than {MAX_HEADER} chars"));
    }

    let Some((prefix, subject)) = header.split_once(": ") else {
        problems.push(format!(
            "header {header:?} is missing \"<type>(<scope>): \""
        ));
        return problems;
    };
    let prefix = prefix.strip_suffix('!').unwrap_or(prefix);
    let Some((kind, scope)) = prefix
        .strip_suffix(')')
        .and_then(|rest| rest.split_once('('))
    else {
        problems.push(format!("{prefix:?} must be <type>(<scope>)"));
        return problems;
    };

    if !TYPES.contains(&kind) {
        problems.push(format!("unknown type {kind:?}"));
    }
    if !SCOPES.contains(&scope) {
        problems.push(format!("unknown scope {scope:?}"));
    }
    if !subject.starts_with(|c: char| c.is_ascii_lowercase()) {
        problems.push("subject must start with a lowercase letter".to_owned());
    }
    if subject.ends_with('.') {
        problems.push("subject must not end with a period".to_owned());
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_valid_message() {
        let msg = "feat(protocol): add ndjson json-rpc 2.0 handshake\n\nAdds system.hello.\n";
        assert_eq!(check(msg), Vec::<String>::new());
    }

    #[test]
    fn rejects_invalid_scope_or_header() {
        assert_eq!(check("feat: missing scope").len(), 1);
        assert!(check("feat(nope): bad scope")[0].contains("unknown scope"));
        assert!(check("feat(mcp): Uppercase")[0].contains("lowercase"));
    }
}
