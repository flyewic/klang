//! `scripts.*` RPC types for Tier 2 sandboxed Luau automation scripts.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Summary of a discovered Luau automation script in `klangd`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScriptInfo {
    /// Script filename stem (e.g. `"auto-duck"`).
    pub name: String,
    /// Absolute path to the `.luau` script file on disk.
    pub path: String,
    /// Whether the script compiled and loaded cleanly in the Luau sandbox.
    pub loaded: bool,
    /// Event hooks registered via `klang.on(...)`.
    pub hooks: Vec<String>,
    /// Most recent load, lint, or runtime error (if any).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Parameters for `scripts.check`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScriptCheckParams {
    /// Optional filename/path label used in diagnostics (and read from disk if `source` is omitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Optional inline Luau source code to syntax/lint/sandbox-check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// Diagnostic result returned by `scripts.check`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScriptCheckResult {
    /// `true` when the script compiled and passed sandbox/lint validation without errors.
    pub ok: bool,
    /// Blocking syntax, sandbox, or hook validation errors.
    pub errors: Vec<String>,
    /// Non-blocking lint warnings (e.g. missing `--!strict` header).
    pub warnings: Vec<String>,
    /// Event hooks registered during dry-run load.
    pub hooks: Vec<String>,
}

/// Canonical `.d.luau` type definition file returned by `scripts.types`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScriptTypesResult {
    /// Recommended filename (`"klang.d.luau"`).
    pub filename: String,
    /// Full Luau type definition contents for `luau-lsp` and `--!strict` checking.
    pub content: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_wire_types_json_roundtrip() {
        let info = ScriptInfo {
            name: "auto-duck".to_owned(),
            path: "/home/user/.config/klang/scripts/auto-duck.luau".to_owned(),
            loaded: true,
            hooks: vec!["mixer".to_owned(), "route".to_owned()],
            last_error: None,
        };
        let encoded = serde_json::to_string(&info).unwrap();
        assert_eq!(serde_json::from_str::<ScriptInfo>(&encoded).unwrap(), info);

        let check_params = ScriptCheckParams {
            path: Some("auto-duck.luau".to_owned()),
            source: Some("--!strict\n".to_owned()),
        };
        assert_eq!(
            serde_json::from_str::<ScriptCheckParams>(
                &serde_json::to_string(&check_params).unwrap()
            )
            .unwrap(),
            check_params
        );

        let check_res = ScriptCheckResult {
            ok: true,
            errors: Vec::new(),
            warnings: vec!["missing --!strict".to_owned()],
            hooks: vec!["mixer".to_owned()],
        };
        assert_eq!(
            serde_json::from_str::<ScriptCheckResult>(&serde_json::to_string(&check_res).unwrap())
                .unwrap(),
            check_res
        );

        let types_res = ScriptTypesResult {
            filename: "klang.d.luau".to_owned(),
            content: "--!strict\n".to_owned(),
        };
        assert_eq!(
            serde_json::from_str::<ScriptTypesResult>(&serde_json::to_string(&types_res).unwrap())
                .unwrap(),
            types_res
        );
    }
}
