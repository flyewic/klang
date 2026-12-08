//! RPC payloads for the `plugins.*` namespace (Tier 1 out-of-process integration plugins).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Restart policy declared in a plugin's `plugin.toml` manifest.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum PluginRestartPolicy {
    /// Never restart automatically after exit.
    Never,
    /// Restart with bounded exponential backoff only on non-zero exit.
    #[default]
    OnFailure,
    /// Always restart with bounded exponential backoff unless disabled.
    Always,
}

/// Live supervision state of an out-of-process integration plugin.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum PluginRuntimeState {
    /// Plugin is disabled or stopped cleanly.
    #[default]
    Stopped,
    /// Plugin child process is currently running.
    Running,
    /// Plugin exited and is waiting for exponential backoff before restarting.
    Backoff,
    /// Plugin exceeded `max_restarts` or failed to spawn.
    Failed,
}

/// Public status summary for one discovered integration plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PluginInfo {
    /// Unique lowercase slug identifier from `plugin.toml`.
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Plugin semantic version string.
    pub version: String,
    /// Short description of the plugin's purpose.
    pub description: String,
    /// Declared Klang plugin API version (e.g. `"1"`).
    pub api_version: String,
    /// Configured restart policy.
    pub restart: PluginRestartPolicy,
    /// Whether the plugin is currently enabled for supervision.
    pub enabled: bool,
    /// Current runtime state.
    pub state: PluginRuntimeState,
    /// OS process ID when running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// Number of restarts since last enable/reload.
    pub restarts: u32,
    /// Most recent spawn or exit error message, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Parameters selecting a single plugin by ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PluginIdParams {
    /// Plugin slug ID.
    pub id: String,
}

/// Parameters for `plugins.logs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PluginLogsParams {
    /// Plugin slug ID.
    pub id: String,
    /// Maximum number of recent stderr lines to return (default `100`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<usize>,
}

/// Captured stderr log lines returned by `plugins.logs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PluginLogsResult {
    /// Plugin slug ID.
    pub id: String,
    /// Ordered recent stderr lines (oldest to newest).
    pub lines: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_wire_types_json_roundtrip() {
        let info = PluginInfo {
            id: "obs-bridge".to_owned(),
            name: "OBS Bridge".to_owned(),
            version: "0.2.0".to_owned(),
            description: "Syncs mute state with OBS".to_owned(),
            api_version: "1".to_owned(),
            restart: PluginRestartPolicy::OnFailure,
            enabled: true,
            state: PluginRuntimeState::Running,
            pid: Some(4242),
            restarts: 1,
            last_error: None,
        };
        let encoded = serde_json::to_string(&info).unwrap();
        assert!(encoded.contains("\"on-failure\""));
        assert!(encoded.contains("\"running\""));
        let decoded: PluginInfo = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, info);

        let id_params = PluginIdParams {
            id: "obs-bridge".to_owned(),
        };
        assert_eq!(
            serde_json::from_str::<PluginIdParams>(&serde_json::to_string(&id_params).unwrap())
                .unwrap(),
            id_params
        );

        let log_params = PluginLogsParams {
            id: "obs-bridge".to_owned(),
            lines: Some(50),
        };
        assert_eq!(
            serde_json::from_str::<PluginLogsParams>(&serde_json::to_string(&log_params).unwrap())
                .unwrap(),
            log_params
        );

        let log_res = PluginLogsResult {
            id: "obs-bridge".to_owned(),
            lines: vec!["connected".to_owned()],
        };
        assert_eq!(
            serde_json::from_str::<PluginLogsResult>(&serde_json::to_string(&log_res).unwrap())
                .unwrap(),
            log_res
        );
    }
}
