# Klang v2 Roadmap

Klang v2 is built **daemon-first**: solid PipeWire integration, a rock-solid socket API, CLI, inline DSP, and MCP ship *before* we remake the desktop GUI. Each milestone requires headless tests (via `MockPipeWire`), protocol schema checks, and clean `cargo xtask check`.

| Milestone | Theme | Status |
|---|---|---|
| **M0** | Clean-slate workspace, `flake.nix` (devShell + packages + NixOS/HM modules), `xtask`, `klang-protocol` & `klang-client` | planned |
| **M1** | `klangd` PipeWire-native graph engine: virtual sinks/sources, hardware discovery, WirePlumber-safe metadata routing, persistent rules, profiles | planned |
| **M2** | Core Socket API (`control.sock` NDJSON + `telemetry.sock` binary), unified undo/redo engine, and `klang` CLI | planned |
| **M3** | Inline PipeWire `pw_filter` real-time DSP: Parametric EQ (+ AutoEQ), Noise Suppression, Gate, Compressor, Limiter, De-Esser, live meters & off-RT FFT | planned |
| **M4** | `klang mcp` server: read/write MCP tools, resources, safety rails (`--max-gain-db`, `--read-only`, atomic `history.batch` undo) | planned |
| **M5** | `klang-gui` remake (CPUI thin client): mixer console, docked DSP drawer, patchbay, 60 Hz telemetry, headless visual snap tests | parked |
| **M6** | External control surfaces (`klang-control`): optional MIDI (`alsa::seq`), OSC, and hotkey bridge daemon over `control.sock` | planned |

---

## Milestone Details

### M0 — Foundation, Flake & Protocol Crate
- Fresh Cargo workspace with strict inward dependency enforcement (`cargo xtask deps`) and `cargo xtask check` (fmt, clippy `-D warnings`, nextest, shear, deny).
- Full `flake.nix`: reproducible `devShell`, package builds (`klangd`, `klang`, `klang-gui`), CI checks, and NixOS + Home-Manager `services.klangd` modules.
- `crates/klang-protocol`: NDJSON JSON-RPC 2.0 wire types, `system.hello` handshake, error codes, binary telemetry frame codec, and JSON Schema export.
- `crates/klang-client`: typed Rust Unix-domain socket client SDK.

### M1 — PipeWire-Native Core (`klang-pw` + `klang-engine`)
- Live PipeWire backend (`pipewire-rs`) on a dedicated MainLoop thread + deterministic `MockPipeWire` for headless CI.
- Create, update, and destroy Klang-managed virtual sinks & virtual sources (`klang.managed = true`, `node.passive = true`).
- WirePlumber-friendly app routing using PipeWire `default` metadata (`target.object`) + declarative link reconciliation on startup and device hotplug.
- TOML config and profile persistence under `$XDG_CONFIG_HOME/klang/` with atomic temp-file + rename writes.

### M2 — Core Socket API, Unified Undo & `klang` CLI
- `klangd` serving `$XDG_RUNTIME_DIR/klang/control.sock` (NDJSON JSON-RPC 2.0) with revisioned state, `events.subscribe` push deltas, `history.batch`, and unified `history.undo` / `history.redo`.
- `klang` CLI binary (`klang status`, `klang nodes`, `klang virtual create/delete`, `klang route`, `klang gain`, `klang mute`, `klang profile`, `klang undo`, `klang watch`) with `--json` output for scripts, Waybar, and keybinds.
- `systemd --user` service unit (`klangd.service`).

### M3 — Inline PipeWire `pw_filter` DSP
- Pure-Rust RT-safe `klang-dsp` chains wired directly into PipeWire `pw_filter` audio `process` callbacks.
- Lock-free SPSC parameter & chain updates (`rtrb` / atomic snapshots) with per-sample smoothing and zero RT allocations.
- Built-in effects: Parametric EQ (with AutoEQ `.txt` import/export), RNNoise Noise Suppression, Noise Gate/Expander, Compressor, Brickwall Limiter, De-Esser.
- Lock-free stereo Peak/RMS metering + on-demand off-RT `realfft` spectrum streamed over `telemetry.sock` only while subscribed.

### M4 — `klang mcp` Server
- `klang mcp` stdio MCP server backed by `klang-client`.
- Read resources (`klang://status`, `klang://graph`, `klang://profiles`, `klang://history`) and full read/write tools.
- Safety rails: `--max-gain-db` ceiling, `--read-only` flag, automatic `history.batch` grouping with `source: "mcp"`.

### M5 — `klang-gui` Remake *(Parked)*
- Rebuild `klang-gui` as a pure thin client over `klang-client` using CPUI and the Dark Discord / Precision Slate design system.
- Mixer console, docked DSP/EQ/FFT drawer, PipeWire patchbay, settings, and headless `cpui::Offscreen` visual snapshot tests.

### M6 — External Control Surfaces (`klang-control`)
- Separate optional client daemon (`klang-control`) talking to `klangd` over `control.sock`.
- ALSA MIDI controller bindings with soft-takeover pickup and MIDI Learn, OSC listener, and global hotkey bindings.
