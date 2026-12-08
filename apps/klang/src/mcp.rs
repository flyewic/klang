//! `klang mcp`: Model Context Protocol (MCP) stdio server with safety rails.
//!
//! Speaks JSON-RPC 2.0 NDJSON over stdin/stdout per the MCP specification (`2024-11-05`)
//! and forwards operations to `klangd` via [`KlangClient`] with `ClientSource::Mcp`.

use anyhow::{Context as _, Result};
use klang_client::{ClientConfig, KlangClient};
use klang_protocol::{
    AddEffectParams, AssignAppParams, BatchOperation, BatchParams, ClientSource,
    CreateVirtualParams, Decibels, DeleteVirtualParams, DspEffectParams, ImportAutoEqParams,
    LinkParams, ListNodesParams, MAX_LINE_BYTES, ProfileNameParams, RemoveEffectParams,
    ReorderEffectsParams, RpcError, RpcErrorCode, RpcRequest, RpcResponse, SetBypassParams,
    SetGainParams, TargetNodeParams, ToggleAction, ToggleTargetParams, UndoRedoParams,
    UnlinkParams, UpdateEffectParams, methods::method,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader,
};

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

/// Outcome of reading a single bounded NDJSON frame from stdin.
#[derive(Debug, PartialEq, Eq)]
enum BoundedLine {
    /// Clean EOF reached before any bytes were read.
    Eof,
    /// A complete frame within `max_bytes`.
    Line(String),
    /// Frame exceeded `max_bytes`; remainder up to the next newline was drained.
    Oversized,
    /// Frame contained invalid UTF-8 bytes.
    InvalidUtf8,
}

/// Reads one newline-delimited frame while capping buffered memory to `max_bytes`.
async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<BoundedLine> {
    let max_read = u64::try_from(max_bytes.saturating_add(1)).unwrap_or(u64::MAX);
    let mut buf = Vec::new();
    let n = reader.take(max_read).read_until(b'\n', &mut buf).await?;
    if n == 0 {
        return Ok(BoundedLine::Eof);
    }

    if buf.len() > max_bytes {
        // Drain the rest of the oversized line without growing memory.
        if !buf.ends_with(b"\n") {
            loop {
                let avail = reader.fill_buf().await?;
                if avail.is_empty() {
                    break;
                }
                if let Some(pos) = avail.iter().position(|&b| b == b'\n') {
                    let consume = pos.saturating_add(1);
                    reader.consume(consume);
                    break;
                }
                let consume = avail.len();
                reader.consume(consume);
            }
        }
        return Ok(BoundedLine::Oversized);
    }

    match String::from_utf8(buf) {
        Ok(line) => Ok(BoundedLine::Line(line)),
        Err(_) => Ok(BoundedLine::InvalidUtf8),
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

    loop {
        let line = match read_bounded_line(&mut reader, MAX_LINE_BYTES).await? {
            BoundedLine::Eof => break,
            BoundedLine::Oversized => {
                let resp = RpcResponse::err(
                    None,
                    RpcError::new(
                        RpcErrorCode::INVALID_REQUEST,
                        format!("JSON-RPC frame exceeds maximum size ({MAX_LINE_BYTES} bytes)"),
                    ),
                );
                write_response(&mut stdout, &resp).await?;
                continue;
            }
            BoundedLine::InvalidUtf8 => {
                let resp = RpcResponse::err(
                    None,
                    RpcError::new(RpcErrorCode::PARSE_ERROR, "invalid UTF-8 JSON-RPC frame"),
                );
                write_response(&mut stdout, &resp).await?;
                continue;
            }
            BoundedLine::Line(line) => line,
        };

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
    if let Err(err) = req.validate() {
        return RpcResponse::err(
            Some(req.id.clone()),
            RpcError::new(RpcErrorCode::INVALID_REQUEST, err.to_string()),
        );
    }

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
                "Delete a Klang-managed virtual sink or source (returns deleted config summary; undoable).",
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
                    },
                    "anyOf": [
                        { "required": ["link_id"] },
                        { "required": ["output_node", "input_node"] }
                    ]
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
                "klang_configure_dsp",
                &format!(
                    "Add, update, bypass, reorder, or remove DSP effects on a Klang virtual node in one atomic transaction (gain/preamp/makeup capped at +{max_db:.1} dB)."
                ),
                json!({
                    "type": "object",
                    "required": ["target", "operations"],
                    "properties": {
                        "target": { "type": "string" },
                        "label": { "type": "string" },
                        "operations": {
                            "type": "array",
                            "minItems": 1,
                            "items": {
                                "type": "object",
                                "required": ["op"],
                                "properties": {
                                    "op": {
                                        "type": "string",
                                        "enum": ["add", "update", "set_bypass", "reorder", "remove"]
                                    },
                                    "slot_id": { "type": "string" },
                                    "slot_ids": { "type": "array", "items": { "type": "string" } },
                                    "index": { "type": "integer", "minimum": 0 },
                                    "action": { "type": "string", "enum": ["enable", "disable", "toggle"] },
                                    "effect": { "type": "object" }
                                }
                            }
                        }
                    }
                }),
            ),
            tool_def(
                "klang_import_autoeq",
                &format!(
                    "Apply an AutoEQ / EqualizerAPO .txt profile to a virtual node's Parametric EQ (preamp and filter gains capped at +{max_db:.1} dB)."
                ),
                json!({
                    "type": "object",
                    "required": ["target", "contents"],
                    "properties": {
                        "target": { "type": "string" },
                        "contents": { "type": "string" }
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

fn is_read_tool(name: &str) -> bool {
    matches!(
        name,
        "klang_status"
            | "klang_list_nodes"
            | "klang_list_links"
            | "klang_list_apps"
            | "klang_get_dsp_chain"
            | "klang_list_profiles"
            | "klang_history"
    )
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
            | "klang_configure_dsp"
            | "klang_import_autoeq"
            | "klang_load_profile"
            | "klang_undo"
            | "klang_redo"
    )
}

#[derive(Debug, Deserialize)]
struct ConfigureDspParams {
    target: String,
    #[serde(default)]
    label: Option<String>,
    operations: Vec<DspConfigureOp>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum DspConfigureOp {
    Add {
        effect: DspEffectParams,
        #[serde(default)]
        index: Option<usize>,
    },
    Update {
        slot_id: String,
        effect: DspEffectParams,
    },
    SetBypass {
        #[serde(default)]
        slot_id: Option<String>,
        action: ToggleAction,
    },
    Reorder {
        slot_ids: Vec<String>,
    },
    Remove {
        slot_id: String,
    },
}

fn check_gain_ceiling(value_db: f32, max_db: f32, context: &str) -> Result<(), RpcError> {
    if !value_db.is_finite() || value_db > max_db {
        return Err(RpcError::new(
            RpcErrorCode::SAFETY_LIMIT,
            format!(
                "SAFETY_LIMIT: {context} ({value_db:+.1} dB) exceeds MCP ceiling +{max_db:.1} dB"
            ),
        ));
    }
    Ok(())
}

fn validate_dsp_effect_gains(effect: &DspEffectParams, max_db: f32) -> Result<(), RpcError> {
    match effect {
        DspEffectParams::ParametricEq { preamp_db, bands } => {
            check_gain_ceiling(preamp_db.get(), max_db, "parametric EQ preamp_db")?;
            for (idx, band) in bands.iter().enumerate() {
                check_gain_ceiling(
                    band.gain_db.get(),
                    max_db,
                    &format!("parametric EQ band[{idx}].gain_db"),
                )?;
            }
            Ok(())
        }
        DspEffectParams::Compressor { makeup_db, .. } => {
            check_gain_ceiling(makeup_db.get(), max_db, "compressor makeup_db")
        }
        DspEffectParams::NoiseSuppression { .. }
        | DspEffectParams::NoiseGate { .. }
        | DspEffectParams::Limiter { .. }
        | DspEffectParams::DeEsser { .. } => Ok(()),
    }
}

fn validate_autoeq_gains(contents: &str, max_db: f32) -> Result<(), RpcError> {
    for (line_no, raw_line) in contents.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("preamp:") {
            if let Some(token) = rest.split_whitespace().next()
                && let Ok(val) = token.parse::<f32>()
            {
                check_gain_ceiling(
                    val,
                    max_db,
                    &format!("AutoEQ preamp on line {}", line_no + 1),
                )?;
            }
        } else if lower.starts_with("filter") {
            let mut tokens = lower.split_whitespace();
            while let Some(tok) = tokens.next() {
                if tok == "gain"
                    && let Some(val_tok) = tokens.next()
                    && let Ok(val) = val_tok.parse::<f32>()
                {
                    check_gain_ceiling(
                        val,
                        max_db,
                        &format!("AutoEQ filter gain on line {}", line_no + 1),
                    )?;
                }
            }
        }
    }
    Ok(())
}

async fn call_tool(
    client: &KlangClient,
    config: &McpConfig,
    params: &Value,
) -> Result<Value, RpcError> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::new(RpcErrorCode::INVALID_PARAMS, "missing tool name"))?;

    if !is_read_tool(name) && !is_write_tool(name) {
        return Err(RpcError::new(
            RpcErrorCode::METHOD_NOT_FOUND,
            format!("unknown MCP tool {name:?}"),
        ));
    }

    if config.read_only && is_write_tool(name) {
        return Ok(tool_error(format!(
            "tool {name:?} is disabled because klang mcp is running in --read-only mode"
        )));
    }

    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    match dispatch_tool(client, config, name, args).await {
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

#[expect(clippy::too_many_lines, reason = "MCP tool dispatch table")]
async fn dispatch_tool(
    client: &KlangClient,
    config: &McpConfig,
    name: &str,
    args: Value,
) -> Result<Value, RpcError> {
    let max_db = config.effective_max_gain_db();
    match name {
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
            for effect in &p.dsp {
                validate_dsp_effect_gains(effect, max_db)?;
            }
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
            let deleted = client
                .list_virtual()
                .await
                .map_err(map_client_err)?
                .into_iter()
                .find(|v| v.id == p.id);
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
            Ok(json!({
                "deleted": deleted,
                "history": entry,
            }))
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
            let label = format!("MCP: Link node {} -> {}", p.output_node, p.input_node);
            let entry = client
                .batch(&BatchParams {
                    label,
                    expected_revision: None,
                    operations: vec![BatchOperation {
                        method: method::GRAPH_LINK.to_owned(),
                        params: to_json(&p)?,
                    }],
                })
                .await
                .map_err(map_client_err)?;
            to_json(entry)
        }
        "klang_unlink" => {
            let p: UnlinkParams = parse_args(args)?;
            let label = match &p {
                UnlinkParams::ById { link_id } => format!("MCP: Unlink {link_id}"),
                UnlinkParams::ByNodes {
                    output_node,
                    input_node,
                } => format!("MCP: Unlink node {output_node} -> {input_node}"),
            };
            let entry = client
                .batch(&BatchParams {
                    label,
                    expected_revision: None,
                    operations: vec![BatchOperation {
                        method: method::GRAPH_UNLINK.to_owned(),
                        params: to_json(&p)?,
                    }],
                })
                .await
                .map_err(map_client_err)?;
            to_json(entry)
        }
        "klang_set_gain" => {
            let p: SetGainParams = parse_args(args)?;
            check_gain_ceiling(p.gain_db.get(), max_db, "requested gain")?;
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
        "klang_configure_dsp" => {
            let p: ConfigureDspParams = parse_args(args)?;
            if p.operations.is_empty() {
                return Err(RpcError::new(
                    RpcErrorCode::INVALID_PARAMS,
                    "operations must contain at least one DSP mutation",
                ));
            }
            let mut batch_ops = Vec::with_capacity(p.operations.len());
            for op in p.operations {
                let batch_op = match op {
                    DspConfigureOp::Add { effect, index } => {
                        validate_dsp_effect_gains(&effect, max_db)?;
                        BatchOperation {
                            method: method::DSP_ADD_EFFECT.to_owned(),
                            params: to_json(AddEffectParams {
                                target: p.target.clone(),
                                effect,
                                index,
                            })?,
                        }
                    }
                    DspConfigureOp::Update { slot_id, effect } => {
                        validate_dsp_effect_gains(&effect, max_db)?;
                        BatchOperation {
                            method: method::DSP_UPDATE_EFFECT.to_owned(),
                            params: to_json(UpdateEffectParams {
                                target: p.target.clone(),
                                slot_id,
                                effect,
                            })?,
                        }
                    }
                    DspConfigureOp::SetBypass { slot_id, action } => BatchOperation {
                        method: method::DSP_SET_BYPASS.to_owned(),
                        params: to_json(SetBypassParams {
                            target: p.target.clone(),
                            slot_id,
                            action,
                        })?,
                    },
                    DspConfigureOp::Reorder { slot_ids } => BatchOperation {
                        method: method::DSP_REORDER.to_owned(),
                        params: to_json(ReorderEffectsParams {
                            target: p.target.clone(),
                            slot_ids,
                        })?,
                    },
                    DspConfigureOp::Remove { slot_id } => BatchOperation {
                        method: method::DSP_REMOVE_EFFECT.to_owned(),
                        params: to_json(RemoveEffectParams {
                            target: p.target.clone(),
                            slot_id,
                        })?,
                    },
                };
                batch_ops.push(batch_op);
            }
            let label = p
                .label
                .unwrap_or_else(|| format!("MCP: Configure DSP on {}", p.target));
            let entry = client
                .batch(&BatchParams {
                    label,
                    expected_revision: None,
                    operations: batch_ops,
                })
                .await
                .map_err(map_client_err)?;
            to_json(entry)
        }
        "klang_import_autoeq" => {
            let p: ImportAutoEqParams = parse_args(args)?;
            validate_autoeq_gains(&p.contents, max_db)?;
            let label = format!("MCP: Import AutoEQ on {}", p.target);
            let entry = client
                .batch(&BatchParams {
                    label,
                    expected_revision: None,
                    operations: vec![BatchOperation {
                        method: method::DSP_IMPORT_AUTOEQ.to_owned(),
                        params: to_json(&p)?,
                    }],
                })
                .await
                .map_err(map_client_err)?;
            to_json(entry)
        }
        "klang_load_profile" => {
            let p: ProfileNameParams = parse_args(args)?;
            let label = format!("MCP: Load profile {:?}", p.name);
            let entry = client
                .batch(&BatchParams {
                    label,
                    expected_revision: None,
                    operations: vec![BatchOperation {
                        method: method::PROFILE_LOAD.to_owned(),
                        params: to_json(&p)?,
                    }],
                })
                .await
                .map_err(map_client_err)?;
            to_json(entry)
        }
        "klang_undo" => {
            let p: UndoRedoParams = parse_args(args)?;
            to_json(client.undo(&p).await.map_err(map_client_err)?)
        }
        "klang_redo" => {
            let p: UndoRedoParams = parse_args(args)?;
            to_json(client.redo(&p).await.map_err(map_client_err)?)
        }
        other => Err(RpcError::new(
            RpcErrorCode::METHOD_NOT_FOUND,
            format!("unknown MCP tool {other:?}"),
        )),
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
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use klang_protocol::{
        EqBand, EqFilterKind, HelloResult, HistoryEntry, NodeId, PROTOCOL_VERSION, Pan, RequestId,
        Revision, RpcOutcome, VirtualNodeInfo, VirtualNodeKind, encode_line,
    };
    use tokio::net::UnixListener;

    use super::*;

    fn temp_socket_path(tag: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "klang-mcp-test-{}-{tag}-{id}.sock",
            std::process::id()
        ))
    }

    async fn spawn_mock_klangd<F>(tag: &str, handler: F) -> (KlangClient, PathBuf)
    where
        F: Fn(&RpcRequest) -> RpcResponse + Send + Sync + 'static,
    {
        let path = temp_socket_path(tag);
        drop(std::fs::remove_file(&path));
        let listener = UnixListener::bind(&path).unwrap();

        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read_half, mut write_half) = stream.into_split();
            let mut reader = BufReader::new(read_half);
            let mut line = String::new();
            loop {
                line.clear();
                let n = reader.read_line(&mut line).await.unwrap();
                if n == 0 {
                    break;
                }
                let req: RpcRequest = serde_json::from_str(line.trim()).unwrap();
                let resp = if req.method == method::SYSTEM_HELLO {
                    RpcResponse::ok(
                        req.id,
                        &HelloResult {
                            protocol: PROTOCOL_VERSION.to_owned(),
                            daemon_version: "0.1.0-test".to_owned(),
                            revision: Revision(1),
                            capabilities: vec![],
                        },
                    )
                    .unwrap()
                } else {
                    handler(&req)
                };
                let encoded = encode_line(&resp).unwrap();
                write_half.write_all(encoded.as_bytes()).await.unwrap();
            }
        });

        let cfg = ClientConfig::new("klang-mcp-test", ClientSource::Mcp).with_socket_path(&path);
        let client = KlangClient::connect(cfg).await.unwrap();
        (client, path)
    }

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

        let full_names: Vec<&str> = full_tools
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(full_names.contains(&"klang_configure_dsp"));
        assert!(full_names.contains(&"klang_import_autoeq"));
    }

    #[test]
    fn unlink_schema_requires_link_id_or_both_nodes() {
        let cfg = McpConfig {
            socket: None,
            read_only: false,
            max_gain_db: 12.0,
        };
        let tools = tools_list(&cfg)["tools"].as_array().unwrap().clone();
        let unlink = tools.iter().find(|t| t["name"] == "klang_unlink").unwrap();
        let any_of = unlink["inputSchema"]["anyOf"].as_array().unwrap();
        assert_eq!(any_of.len(), 2);
        assert_eq!(any_of[0]["required"], json!(["link_id"]));
        assert_eq!(any_of[1]["required"], json!(["output_node", "input_node"]));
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

    #[test]
    fn dsp_and_autoeq_gain_validators_enforce_ceiling() {
        let safe_eq = DspEffectParams::ParametricEq {
            preamp_db: Decibels::new(-3.0).unwrap(),
            bands: vec![EqBand {
                enabled: true,
                kind: EqFilterKind::Peaking,
                freq_hz: 1000.0,
                gain_db: Decibels::new(6.0).unwrap(),
                q: 1.0,
            }],
        };
        assert!(validate_dsp_effect_gains(&safe_eq, 6.0).is_ok());

        let hot_band = DspEffectParams::ParametricEq {
            preamp_db: Decibels::new(0.0).unwrap(),
            bands: vec![EqBand {
                enabled: true,
                kind: EqFilterKind::Peaking,
                freq_hz: 1000.0,
                gain_db: Decibels::new(8.0).unwrap(),
                q: 1.0,
            }],
        };
        let err = validate_dsp_effect_gains(&hot_band, 6.0).unwrap_err();
        assert_eq!(err.code, RpcErrorCode::SAFETY_LIMIT);

        let hot_comp = DspEffectParams::Compressor {
            threshold_db: Decibels::new(-18.0).unwrap(),
            ratio: 4.0,
            knee_db: 6.0,
            attack_ms: 10.0,
            release_ms: 100.0,
            makeup_db: Decibels::new(9.0).unwrap(),
        };
        assert_eq!(
            validate_dsp_effect_gains(&hot_comp, 6.0).unwrap_err().code,
            RpcErrorCode::SAFETY_LIMIT
        );

        let safe_autoeq = "Preamp: -4.2 dB\nFilter 1: ON PK Fc 105 Hz Gain +3.5 dB Q 0.7\n";
        assert!(validate_autoeq_gains(safe_autoeq, 6.0).is_ok());

        let hot_autoeq = "Preamp: +7.5 dB\nFilter 1: ON PK Fc 105 Hz Gain +2.0 dB Q 0.7\n";
        assert_eq!(
            validate_autoeq_gains(hot_autoeq, 6.0).unwrap_err().code,
            RpcErrorCode::SAFETY_LIMIT
        );

        let hot_filter = "Preamp: -1.0 dB\nFilter 1: ON PK Fc 105 Hz Gain +9.0 dB Q 0.7\n";
        assert_eq!(
            validate_autoeq_gains(hot_filter, 6.0).unwrap_err().code,
            RpcErrorCode::SAFETY_LIMIT
        );
    }

    #[tokio::test]
    async fn read_bounded_line_rejects_oversized_and_recovers_next_frame() {
        let input = b"0123456789abcdef\nok\n";
        let mut reader = BufReader::new(&input[..]);

        assert_eq!(
            read_bounded_line(&mut reader, 8).await.unwrap(),
            BoundedLine::Oversized
        );
        assert_eq!(
            read_bounded_line(&mut reader, 8).await.unwrap(),
            BoundedLine::Line("ok\n".to_owned())
        );
        assert_eq!(
            read_bounded_line(&mut reader, 8).await.unwrap(),
            BoundedLine::Eof
        );
    }

    #[tokio::test]
    async fn invalid_jsonrpc_version_returns_invalid_request() {
        let (client, path) = spawn_mock_klangd("jsonrpc-ver", |req| {
            RpcResponse::ok(req.id.clone(), &json!({})).unwrap()
        })
        .await;
        let cfg = McpConfig {
            socket: None,
            read_only: false,
            max_gain_db: 12.0,
        };
        let bad_req = RpcRequest {
            jsonrpc: "1.0".to_owned(),
            id: RequestId::Number(7),
            method: "ping".to_owned(),
            params: None,
        };
        let resp = handle_mcp_request(&client, &cfg, &bad_req).await;
        match resp.outcome {
            RpcOutcome::Error(err) => assert_eq!(err.code, RpcErrorCode::INVALID_REQUEST),
            RpcOutcome::Result(v) => panic!("expected error, got result {v}"),
        }
        drop(std::fs::remove_file(path));
    }

    #[tokio::test]
    async fn tool_operation_failure_returns_is_error_true_result() {
        let (client, path) = spawn_mock_klangd("link-fail", |req| {
            assert_eq!(req.method, method::HISTORY_BATCH);
            RpcResponse::err(
                Some(req.id.clone()),
                RpcError::new(RpcErrorCode::NOT_FOUND, "node not found"),
            )
        })
        .await;
        let cfg = McpConfig {
            socket: None,
            read_only: false,
            max_gain_db: 12.0,
        };
        let req = RpcRequest {
            jsonrpc: klang_protocol::JSONRPC_VERSION.to_owned(),
            id: RequestId::Number(1),
            method: "tools/call".to_owned(),
            params: Some(json!({
                "name": "klang_link",
                "arguments": { "output_node": 10, "input_node": 20 }
            })),
        };
        let resp = handle_mcp_request(&client, &cfg, &req).await;
        match resp.outcome {
            RpcOutcome::Result(val) => {
                assert_eq!(val["isError"], true);
                let text = val["content"][0]["text"].as_str().unwrap();
                assert!(text.contains("node not found"));
            }
            RpcOutcome::Error(err) => panic!("expected tool isError result, got RPC error {err:?}"),
        }
        drop(std::fs::remove_file(path));
    }

    #[tokio::test]
    async fn delete_virtual_returns_deleted_summary_and_history() {
        let (client, path) = spawn_mock_klangd("del-virtual", |req| match req.method.as_str() {
            method::VIRTUAL_LIST => RpcResponse::ok(
                req.id.clone(),
                &vec![VirtualNodeInfo {
                    id: "comms".to_owned(),
                    label: "Comms".to_owned(),
                    kind: VirtualNodeKind::Sink,
                    channels: 2,
                    node_id: Some(NodeId(42)),
                    color: None,
                    gain_db: Decibels::ZERO,
                    pan: Pan::CENTER,
                    muted: false,
                    solo: false,
                    mono: false,
                    sends: BTreeMap::new(),
                    dsp_chain: vec![],
                }],
            )
            .unwrap(),
            method::HISTORY_BATCH => RpcResponse::ok(
                req.id.clone(),
                &HistoryEntry {
                    revision: Revision(2),
                    source: ClientSource::Mcp,
                    label: "MCP: Delete virtual node \"comms\"".to_owned(),
                    timestamp_ms: 1000,
                },
            )
            .unwrap(),
            other => panic!("unexpected RPC method {other}"),
        })
        .await;

        let cfg = McpConfig {
            socket: None,
            read_only: false,
            max_gain_db: 12.0,
        };
        let req = RpcRequest {
            jsonrpc: klang_protocol::JSONRPC_VERSION.to_owned(),
            id: RequestId::Number(2),
            method: "tools/call".to_owned(),
            params: Some(json!({
                "name": "klang_delete_virtual",
                "arguments": { "id": "comms" }
            })),
        };
        let resp = handle_mcp_request(&client, &cfg, &req).await;
        match resp.outcome {
            RpcOutcome::Result(val) => {
                assert_eq!(val["isError"], false);
                let payload: Value =
                    serde_json::from_str(val["content"][0]["text"].as_str().unwrap()).unwrap();
                assert_eq!(payload["deleted"]["id"], "comms");
                assert_eq!(payload["deleted"]["label"], "Comms");
                assert_eq!(payload["history"]["revision"], 2);
            }
            RpcOutcome::Error(err) => panic!("unexpected RPC error {err:?}"),
        }
        drop(std::fs::remove_file(path));
    }
}
