//! `klang mcp` — Model Context Protocol (MCP) stdio server with safety rails.
//!
//! Speaks JSON-RPC 2.0 NDJSON over stdin/stdout per the MCP specification (`2024-11-05`)
//! and forwards operations to `klangd` via [`KlangClient`] with `ClientSource::Mcp`.

use anyhow::{Context as _, Result};
use klang_client::{ClientConfig, KlangClient};
use klang_protocol::{
    AssignAppParams, BatchOperation, BatchParams, ClientSource, CreateVirtualParams, Decibels,
    DeleteVirtualParams, LinkParams, ListNodesParams, ProfileNameParams, RpcError, RpcErrorCode,
    RpcRequest, RpcResponse, SetGainParams, TargetNodeParams, ToggleTargetParams, UndoRedoParams,
    UnlinkParams, methods::method,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// Runtime configuration and safety rails for `klang mcp`.
#[derive(Debug, Clone)]
pub(crate) struct McpConfig {
    /// Optional override for `klangd` control socket path.
    pub(crate) socket: Option<std::path::PathBuf>,
    /// Disable all mutating tools when `true`.
    pub(crate) read_only: bool,
    /// Maximum gain in dB allowed for MCP tool calls (clamped to hard daemon max +18 dB).
    pub(crate) max_gain_db: f32,
}

impl McpConfig {
    pub(crate) fn effective_max_gain_db(&self) -> f32 {
        let hard = Decibels::HARD_MAX_GAIN.get();
        if self.max_gain_db.is_finite() {
            self.max_gain_db.clamp(0.0, hard)
        } else {
            Decibels::DEFAULT_MAX_GAIN.get()
        }
    }
}

/// Runs the `klang mcp` stdio server loop until stdin closes.
pub(crate) async fn run(config: McpConfig) -> Result<()> {
    let mut client_cfg = ClientConfig::new("klang-mcp", ClientSource::Mcp);
    if let Some(socket) = &config.socket {
        client_cfg = client_cfg.with_socket_path(socket);
    }
    let client = KlangClient::connect(client_cfg)
        .await
        .context("connecting to klangd for MCP server (is klangd running?)")?;

    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut reader = BufReader::new(stdin);
    let mut line = String::new();

    loop {
        line.clear();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let Ok(raw) = serde_json::from_str::<Value>(trimmed) else {
            let err = RpcResponse::err(
                None,
                RpcError::new(RpcErrorCode::PARSE_ERROR, "invalid JSON-RPC frame"),
            );
            write_response(&mut stdout, &err).await?;
            continue;
        };

        // Notifications have no `id` and expect no response.
        if raw.get("id").is_none() {
            continue;
        }

        let req: RpcRequest = match serde_json::from_value(raw) {
            Ok(req) => req,
            Err(err) => {
                let resp = RpcResponse::err(
                    None,
                    RpcError::new(RpcErrorCode::INVALID_REQUEST, err.to_string()),
                );
                write_response(&mut stdout, &resp).await?;
                continue;
            }
        };

        let response = handle_mcp_request(&client, &config, &req).await;
        write_response(&mut stdout, &response).await?;
    }
    Ok(())
}

async fn write_response(stdout: &mut tokio::io::Stdout, response: &RpcResponse) -> Result<()> {
    let mut encoded = serde_json::to_string(response)?;
    encoded.push('\n');
    stdout.write_all(encoded.as_bytes()).await?;
    stdout.flush().await?;
    Ok(())
}

async fn handle_mcp_request(
    client: &KlangClient,
    config: &McpConfig,
    req: &RpcRequest,
) -> RpcResponse {
    let params = req.params.clone().unwrap_or(Value::Null);
    let result = match req.method.as_str() {
        "initialize" => Ok(initialize_result()),
        "ping" => Ok(json!({})),
        "resources/list" => Ok(resources_list()),
        "resources/read" => read_resource(client, &params).await,
        "tools/list" => Ok(tools_list(config)),
        "tools/call" => call_tool(client, config, &params).await,
        other => Err(RpcError::new(
            RpcErrorCode::METHOD_NOT_FOUND,
            format!("unknown MCP method {other:?}"),
        )),
    };

    match result {
        Ok(val) => RpcResponse {
            jsonrpc: klang_protocol::JSONRPC_VERSION.to_owned(),
            id: Some(req.id.clone()),
            outcome: klang_protocol::RpcOutcome::Result(val),
        },
        Err(err) => RpcResponse::err(Some(req.id.clone()), err),
    }
}

fn initialize_result() -> Value {
    json!({
        "protocolVersion": MCP_PROTOCOL_VERSION,
        "serverInfo": {
            "name": "klang",
            "version": env!("CARGO_PKG_VERSION"),
        },
        "capabilities": {
            "resources": {},
            "tools": {},
        }
    })
}

fn resources_list() -> Value {
    json!({
        "resources": [
            {
                "uri": "klang://status",
                "name": "Klang Engine Status",
                "description": "Live PipeWire sample rate, quantum, latency, xruns, active profile, and revision.",
                "mimeType": "application/json"
            },
            {
                "uri": "klang://graph",
                "name": "PipeWire Audio Graph",
                "description": "Snapshot of all PipeWire nodes, links, virtual devices, and active app streams.",
                "mimeType": "application/json"
            },
            {
                "uri": "klang://profiles",
                "name": "Saved Topology Profiles",
                "description": "List of saved TOML console profiles and which one is active.",
                "mimeType": "application/json"
            },
            {
                "uri": "klang://history",
                "name": "Unified Undo/Redo History",
                "description": "Recent transactions across GUI, CLI, and MCP.",
                "mimeType": "application/json"
            }
        ]
    })
}

async fn read_resource(client: &KlangClient, params: &Value) -> Result<Value, RpcError> {
    let uri = params
        .get("uri")
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::new(RpcErrorCode::INVALID_PARAMS, "missing resource uri"))?;

    let data: Value = match uri {
        "klang://status" => to_json(client.status().await.map_err(map_client_err)?)?,
        "klang://graph" => to_json(client.snapshot().await.map_err(map_client_err)?)?,
        "klang://profiles" => to_json(client.list_profiles().await.map_err(map_client_err)?)?,
        "klang://history" => to_json(client.history().await.map_err(map_client_err)?)?,
        _ => {
            return Err(RpcError::new(
                RpcErrorCode::NOT_FOUND,
                format!("unknown resource {uri:?}"),
            ));
        }
    };

    let text = serde_json::to_string_pretty(&data)
        .map_err(|err| RpcError::new(RpcErrorCode::INTERNAL_ERROR, err.to_string()))?;
    Ok(json!({
        "contents": [{
            "uri": uri,
            "mimeType": "application/json",
            "text": text,
        }]
    }))
}

#[expect(clippy::too_many_lines, reason = "declarative MCP tool catalog")]
fn tools_list(config: &McpConfig) -> Value {
    let mut tools = vec![
        tool_def(
            "klang_status",
            "Check klangd health, sample rate, quantum, latency, xruns, and active profile.",
            json!({ "type": "object", "properties": {} }),
        ),
        tool_def(
            "klang_list_nodes",
            "List PipeWire hardware sinks/sources, Klang virtual sinks/sources, and app streams.",
            json!({
                "type": "object",
                "properties": {
                    "kind": { "type": "string" },
                    "klang_managed_only": { "type": "boolean" }
                }
            }),
        ),
        tool_def(
            "klang_list_links",
            "Inspect active PipeWire links between nodes and ports.",
            json!({ "type": "object", "properties": {} }),
        ),
        tool_def(
            "klang_list_apps",
            "List active application audio streams and their current target sink/source.",
            json!({ "type": "object", "properties": {} }),
        ),
        tool_def(
            "klang_get_dsp_chain",
            "Inspect the ordered DSP chain on a Klang-managed virtual node.",
            json!({
                "type": "object",
                "required": ["target"],
                "properties": { "target": { "type": "string" } }
            }),
        ),
        tool_def(
            "klang_list_profiles",
            "List saved Klang topology profiles.",
            json!({ "type": "object", "properties": {} }),
        ),
        tool_def(
            "klang_history",
            "View recent undoable transactions across GUI, CLI, and MCP.",
            json!({ "type": "object", "properties": {} }),
        ),
    ];

    if !config.read_only {
        let max_db = config.effective_max_gain_db();
        tools.extend([
            tool_def(
                "klang_create_virtual",
                "Create a Klang-managed virtual sink or virtual source (undoable).",
                json!({
                    "type": "object",
                    "required": ["id", "label", "kind"],
                    "properties": {
                        "id": { "type": "string" },
                        "label": { "type": "string" },
                        "kind": { "type": "string", "enum": ["sink", "source"] },
                        "channels": { "type": "integer", "minimum": 1, "maximum": 2 }
                    }
                }),
            ),
            tool_def(
                "klang_delete_virtual",
                "Delete a Klang-managed virtual sink or source (undoable).",
                json!({
                    "type": "object",
                    "required": ["id"],
                    "properties": { "id": { "type": "string" } }
                }),
            ),
            tool_def(
                "klang_route_app",
                "Route an active app stream to a target sink/source (with optional persistent rule).",
                json!({
                    "type": "object",
                    "required": ["app_node_id", "target"],
                    "properties": {
                        "app_node_id": { "type": "integer" },
                        "target": { "type": "string" },
                        "remember": { "type": "boolean" }
                    }
                }),
            ),
            tool_def(
                "klang_link",
                "Connect two PipeWire nodes via channel-matched ports.",
                json!({
                    "type": "object",
                    "required": ["output_node", "input_node"],
                    "properties": {
                        "output_node": { "type": "integer" },
                        "input_node": { "type": "integer" }
                    }
                }),
            ),
            tool_def(
                "klang_unlink",
                "Disconnect two PipeWire nodes or destroy a specific link ID.",
                json!({
                    "type": "object",
                    "properties": {
                        "link_id": { "type": "integer" },
                        "output_node": { "type": "integer" },
                        "input_node": { "type": "integer" }
                    }
                }),
            ),
            tool_def(
                "klang_set_gain",
                &format!("Set node gain in dB (clamped to safety ceiling +{max_db:.1} dB)."),
                json!({
                    "type": "object",
                    "required": ["target", "gain_db"],
                    "properties": {
                        "target": { "type": "string" },
                        "gain_db": { "type": "number", "maximum": max_db }
                    }
                }),
            ),
            tool_def(
                "klang_set_mute",
                "Mute, unmute, or toggle mute on a node.",
                json!({
                    "type": "object",
                    "required": ["target", "action"],
                    "properties": {
                        "target": { "type": "string" },
                        "action": { "type": "string", "enum": ["enable", "disable", "toggle"] }
                    }
                }),
            ),
            tool_def(
                "klang_load_profile",
                "Switch to a saved Klang topology profile.",
                json!({
                    "type": "object",
                    "required": ["name"],
                    "properties": { "name": { "type": "string" } }
                }),
            ),
            tool_def(
                "klang_undo",
                "Undo the last transaction(s) on klangd.",
                json!({
                    "type": "object",
                    "properties": { "count": { "type": "integer", "minimum": 1 } }
                }),
            ),
            tool_def(
                "klang_redo",
                "Redo the most recently undone transaction(s) on klangd.",
                json!({
                    "type": "object",
                    "properties": { "count": { "type": "integer", "minimum": 1 } }
                }),
            ),
        ]);
    }

    json!({ "tools": tools })
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "ergonomic json!(...) call-site arguments"
)]
fn tool_def(name: &str, description: &str, input_schema: Value) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": input_schema,
    })
}

fn is_write_tool(name: &str) -> bool {
    matches!(
        name,
        "klang_create_virtual"
            | "klang_delete_virtual"
            | "klang_route_app"
            | "klang_link"
            | "klang_unlink"
            | "klang_set_gain"
            | "klang_set_mute"
            | "klang_load_profile"
            | "klang_undo"
            | "klang_redo"
    )
}

#[expect(clippy::too_many_lines, reason = "MCP tool dispatch table")]
async fn call_tool(
    client: &KlangClient,
    config: &McpConfig,
    params: &Value,
) -> Result<Value, RpcError> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::new(RpcErrorCode::INVALID_PARAMS, "missing tool name"))?;
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    if config.read_only && is_write_tool(name) {
        return Ok(tool_error(format!(
            "tool {name:?} is disabled because klang mcp is running in --read-only mode"
        )));
    }

    let result: Result<Value, RpcError> = match name {
        "klang_status" => to_json(client.status().await.map_err(map_client_err)?),
        "klang_list_nodes" => {
            let p: ListNodesParams = parse_args(args)?;
            to_json(client.list_nodes(&p).await.map_err(map_client_err)?)
        }
        "klang_list_links" => to_json(client.list_links().await.map_err(map_client_err)?),
        "klang_list_apps" => to_json(client.list_apps().await.map_err(map_client_err)?),
        "klang_get_dsp_chain" => {
            let p: TargetNodeParams = parse_args(args)?;
            to_json(client.get_dsp_chain(&p).await.map_err(map_client_err)?)
        }
        "klang_list_profiles" => to_json(client.list_profiles().await.map_err(map_client_err)?),
        "klang_history" => to_json(client.history().await.map_err(map_client_err)?),
        "klang_create_virtual" => {
            let p: CreateVirtualParams = parse_args(args)?;
            let label = format!("MCP: Create virtual node {:?}", p.id);
            let entry = client
                .batch(&BatchParams {
                    label,
                    expected_revision: None,
                    operations: vec![BatchOperation {
                        method: method::VIRTUAL_CREATE.to_owned(),
                        params: to_json(&p)?,
                    }],
                })
                .await
                .map_err(map_client_err)?;
            to_json(entry)
        }
        "klang_delete_virtual" => {
            let p: DeleteVirtualParams = parse_args(args)?;
            let label = format!("MCP: Delete virtual node {:?}", p.id);
            let entry = client
                .batch(&BatchParams {
                    label,
                    expected_revision: None,
                    operations: vec![BatchOperation {
                        method: method::VIRTUAL_DELETE.to_owned(),
                        params: to_json(&p)?,
                    }],
                })
                .await
                .map_err(map_client_err)?;
            to_json(entry)
        }
        "klang_route_app" => {
            let p: AssignAppParams = parse_args(args)?;
            let label = format!("MCP: Route app {} -> {}", p.app_node_id, p.target);
            let entry = client
                .batch(&BatchParams {
                    label,
                    expected_revision: None,
                    operations: vec![BatchOperation {
                        method: method::ROUTE_ASSIGN_APP.to_owned(),
                        params: to_json(&p)?,
                    }],
                })
                .await
                .map_err(map_client_err)?;
            to_json(entry)
        }
        "klang_link" => {
            let p: LinkParams = parse_args(args)?;
            to_json(client.link(&p).await.map_err(map_client_err)?)
        }
        "klang_unlink" => {
            let p: UnlinkParams = parse_args(args)?;
            client.unlink(&p).await.map_err(map_client_err)?;
            Ok(json!({ "unlinked": true }))
        }
        "klang_set_gain" => {
            let p: SetGainParams = parse_args(args)?;
            let max_db = config.effective_max_gain_db();
            if p.gain_db.get() > max_db {
                return Ok(tool_error(format!(
                    "SAFETY_LIMIT: requested gain {} exceeds MCP ceiling +{max_db:.1} dB",
                    p.gain_db
                )));
            }
            let label = format!("MCP: Set gain on {} to {}", p.target, p.gain_db);
            let entry = client
                .batch(&BatchParams {
                    label,
                    expected_revision: None,
                    operations: vec![BatchOperation {
                        method: method::MIXER_SET_GAIN.to_owned(),
                        params: to_json(&p)?,
                    }],
                })
                .await
                .map_err(map_client_err)?;
            to_json(entry)
        }
        "klang_set_mute" => {
            let p: ToggleTargetParams = parse_args(args)?;
            let label = format!("MCP: Set mute on {}", p.target);
            let entry = client
                .batch(&BatchParams {
                    label,
                    expected_revision: None,
                    operations: vec![BatchOperation {
                        method: method::MIXER_SET_MUTE.to_owned(),
                        params: to_json(&p)?,
                    }],
                })
                .await
                .map_err(map_client_err)?;
            to_json(entry)
        }
        "klang_load_profile" => {
            let p: ProfileNameParams = parse_args(args)?;
            client.load_profile(&p).await.map_err(map_client_err)?;
            Ok(json!({ "loaded": p.name }))
        }
        "klang_undo" => {
            let p: UndoRedoParams = parse_args(args)?;
            to_json(client.undo(&p).await.map_err(map_client_err)?)
        }
        "klang_redo" => {
            let p: UndoRedoParams = parse_args(args)?;
            to_json(client.redo(&p).await.map_err(map_client_err)?)
        }
        other => {
            return Err(RpcError::new(
                RpcErrorCode::METHOD_NOT_FOUND,
                format!("unknown MCP tool {other:?}"),
            ));
        }
    };

    match result {
        Ok(value) => {
            let text = serde_json::to_string_pretty(&value)
                .map_err(|err| RpcError::new(RpcErrorCode::INTERNAL_ERROR, err.to_string()))?;
            Ok(json!({
                "content": [{ "type": "text", "text": text }],
                "isError": false,
            }))
        }
        Err(err) => Ok(tool_error(format!(
            "error ({}): {}",
            err.code.as_i32(),
            err.message
        ))),
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "ergonomic format!(...) call-site arguments"
)]
fn tool_error(message: String) -> Value {
    json!({
        "content": [{ "type": "text", "text": message }],
        "isError": true,
    })
}

fn parse_args<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, RpcError> {
    serde_json::from_value(value)
        .map_err(|err| RpcError::new(RpcErrorCode::INVALID_PARAMS, err.to_string()))
}

fn to_json<T: serde::Serialize>(value: T) -> Result<Value, RpcError> {
    serde_json::to_value(value)
        .map_err(|err| RpcError::new(RpcErrorCode::INTERNAL_ERROR, err.to_string()))
}

fn map_client_err(err: klang_client::ClientError) -> RpcError {
    match err {
        klang_client::ClientError::Rpc(rpc) => rpc,
        other @ (klang_client::ClientError::Io(_)
        | klang_client::ClientError::Protocol(_)
        | klang_client::ClientError::Json(_)
        | klang_client::ClientError::Disconnected
        | klang_client::ClientError::Timeout(_)
        | klang_client::ClientError::UnexpectedResponse(_)) => {
            RpcError::new(RpcErrorCode::INTERNAL_ERROR, other.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_mode_hides_all_write_tools() {
        let ro = McpConfig {
            socket: None,
            read_only: true,
            max_gain_db: 12.0,
        };
        let rw = McpConfig {
            socket: None,
            read_only: false,
            max_gain_db: 6.0,
        };

        let readonly_tools = tools_list(&ro)["tools"].as_array().unwrap().clone();
        let full_tools = tools_list(&rw)["tools"].as_array().unwrap().clone();

        assert!(full_tools.len() > readonly_tools.len());
        for tool in &readonly_tools {
            let name = tool["name"].as_str().unwrap();
            assert!(
                !is_write_tool(name),
                "write tool {name} leaked in read-only"
            );
        }
    }

    #[test]
    fn effective_max_gain_clamps_to_hard_ceiling() {
        let cfg = McpConfig {
            socket: None,
            read_only: false,
            max_gain_db: 50.0,
        };
        assert_eq!(cfg.effective_max_gain_db(), Decibels::HARD_MAX_GAIN.get());

        let nan_cfg = McpConfig {
            socket: None,
            read_only: false,
            max_gain_db: f32::NAN,
        };
        assert_eq!(
            nan_cfg.effective_max_gain_db(),
            Decibels::DEFAULT_MAX_GAIN.get()
        );
    }

    #[test]
    fn initialize_and_resources_list_are_valid_mcp_payloads() {
        let init = initialize_result();
        assert_eq!(init["protocolVersion"], MCP_PROTOCOL_VERSION);
        assert_eq!(init["serverInfo"]["name"], "klang");

        let resources = resources_list();
        assert_eq!(resources["resources"].as_array().unwrap().len(), 4);
    }
}
