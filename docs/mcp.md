# Klang v2 MCP Server (`klang mcp`)

`klang mcp` is a first-class **Model Context Protocol (MCP)** server built directly into the `klang` CLI binary (`stdio` transport). It lets AI assistants and coding agents inspect, diagnose, route, and tune your live Linux PipeWire audio setup safely through `klangd`.

---

## Invocation & Modes

```sh
# Full read + write mode with safety rails (default)
klang mcp

# Read-only diagnostics mode (disables all mutating tools)
klang mcp --read-only

# Custom gain ceiling (default: +12.0 dB)
klang mcp --max-gain-db 6.0

# Connect to a non-default socket
klang mcp --socket /run/user/1000/klang/control.sock
```

On startup, `klang mcp` connects to `$XDG_RUNTIME_DIR/klang/control.sock` and identifies itself with `"source": "mcp"` in `system.hello`. Every mutation it performs is tagged with `source: "mcp"` in `klangd`'s unified undo history.

---

## Safety Rails

Audio mutations can blast headphones or cut off an active call if an agent makes a mistake. `klang mcp` enforces four built-in guardrails:

1. **Gain Ceiling:** All gain/preamp/makeup parameters are clamped to `--max-gain-db` (default `+12.0 dB`, hard daemon max `+18.0 dB`). Attempts above the ceiling return a structured `SAFETY_LIMIT` error instead of applying.
2. **Atomic Undoable Transactions:** Multi-step mutations are wrapped in `history.batch` with a clear label (e.g. `"MCP: Configure Discord mic chain"`). A single `klang undo`, `Ctrl+Z` in `klang-gui`, or `klang_undo` tool call cleanly reverts the entire agent action.
3. **Optional `--read-only` Mode:** Exposes only inspection tools and resources—zero write tools are registered with the MCP client.
4. **Destructive Guard:** Deleting a virtual node or profile returns the exact deleted config summary in the tool result and remains immediately undoable via `klang_undo`.

---

## Exposed MCP Resources (Read-Only Context)

| URI | Description |
|---|---|
| `klang://status` | Live engine health: PipeWire connection, sample rate, quantum, latency, xruns, DSP CPU %, active profile |
| `klang://graph` | Current PipeWire nodes (hardware sinks/sources, Klang virtual sinks/sources, active app streams) and links |
| `klang://profiles` | List of available TOML profiles and which one is active |
| `klang://history` | Recent undo/redo transactions with `revision`, `source`, and `label` |

---

## Exposed MCP Tools

### Read / Diagnostics (Always Enabled)

| Tool | Backed by RPC | Description |
|---|---|---|
| `klang_status` | `system.status` | Check daemon health, sample rate, quantum, latency, xruns, and active profile. |
| `klang_list_nodes` | `graph.list_nodes` | List hardware sinks/sources, Klang virtual sinks/sources, and active app streams. |
| `klang_list_links` | `graph.list_links` | Inspect active PipeWire links between nodes/ports. |
| `klang_list_apps` | `route.list_apps` | Show running audio apps and which sink/source each is routed to. |
| `klang_get_dsp_chain` | `dsp.get_chain` | Inspect all effects and parameters on a Klang-managed node. |
| `klang_list_profiles` | `profile.list` | List saved console profiles. |
| `klang_history` | `history.list` | View recent changes (from GUI, CLI, or MCP) that can be undone/redone. |

### Write / Control (Disabled under `--read-only`)

| Tool | Backed by RPC | Description |
|---|---|---|
| `klang_create_virtual` | `virtual.create` | Create a Klang virtual sink or virtual source (e.g. `"Comms"`, `"Stream Mic"`). |
| `klang_delete_virtual` | `virtual.delete` | Remove a Klang virtual sink or source (undoable). |
| `klang_route_app` | `route.assign_app` | Route an application stream to a target sink/source (with optional persistent rule). |
| `klang_link` / `klang_unlink` | `graph.link` / `graph.unlink` | Connect or disconnect two PipeWire nodes. |
| `klang_set_gain` | `mixer.set_gain` | Set node gain in dB (subject to `--max-gain-db`). |
| `klang_set_mute` | `mixer.set_mute` | Mute, unmute, or toggle mute on a node. |
| `klang_configure_dsp` | `dsp.*` (via `history.batch`) | Add, update, reorder, bypass, or remove DSP effects (Parametric EQ, Noise Suppression, Gate, Compressor, Limiter, De-Esser) in one atomic transaction. |
| `klang_import_autoeq` | `dsp.import_autoeq` | Apply an AutoEQ / EqualizerAPO `.txt` profile to a node's Parametric EQ. |
| `klang_load_profile` | `profile.load` | Switch to a saved profile. |
| `klang_undo` / `klang_redo` | `history.undo` / `history.redo` | Undo or redo the last transaction(s) on `klangd`. |

---

## Example MCP Client Configuration

```json
{
  "mcpServers": {
    "klang": {
      "command": "klang",
      "args": ["mcp"]
    }
  }
}
```
