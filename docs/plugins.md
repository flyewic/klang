# Klang Plugin Architecture

Klang separates extensibility into **three distinct tiers** based on latency, I/O needs, and real-time safety. Audio processing and external device integrations have opposite constraints, so forcing both into a single runtime creates either audio glitches or painful I/O limitations.

| Tier | Domain | Mechanism | Runs Where | Latency Budget |
|---|---|---|---|---|
| **1. Integration Plugins** | Hardware bridges, network protocols, weird setups (MIDI, OSC, Stream Deck HID, OBS, serial, D-Bus, Home Assistant) | Out-of-process binaries/scripts speaking `control.sock` + `telemetry.sock` | Separate OS process | 1 to 50 ms (~15 to 50 µs UDS overhead) |
| **2. Automation Scripts** | Reactive routing, ducking, conditional profile switches, custom event hooks | Embedded **Luau** (`mlua`) | Off-RT control thread in `klangd` | < 1 ms |
| **3. Audio DSP Plugins** | Custom effects inside PipeWire `pw_filter` chains | Native **CLAP** and **LV2** behind `klang_dsp::AudioEffect` | PipeWire RT audio thread (or guarded DSP host) | < 5.3 ms (256 frames @ 48 kHz), zero allocs |

---

## Tier 1: Out-of-Process Integration Plugins

Most real-world extensions need direct access to OS and hardware APIs: `hidraw`, ALSA rawmidi, serial ports, UDP/OSC sockets, WebSockets (OBS, Twitch), or D-Bus. Embedding a sandboxed runtime inside `klangd` would force the daemon to wrap and maintain bindings for every one of those interfaces.

Instead, integration plugins are **ordinary processes** that talk to `klangd` over its public Unix-domain socket API (`control.sock` for NDJSON JSON-RPC 2.0 and `events.subscribe`, `telemetry.sock` for 60 Hz meters/FFT).

### Why Out-of-Process Wins Here

- **Any language works:** Write a plugin in Rust (`klang-client`), Python, TypeScript/Bun/Node, Go, or a shell script. `system.schema` provides the full JSON Schema for generating typed clients.
- **Full OS and hardware access:** Plugins link against `hidapi`, `midir`, `rosc`, `obsws`, `serialport`, or whatever library their hardware requires without bloating `klangd`.
- **Total fault isolation:** A panicking, leaking, or hung plugin cannot crash `klangd` or cause PipeWire XRUNs.
- **Negligible overhead:** Local Unix-domain socket round-trips take ~15 to 50 µs, orders of magnitude faster than MIDI, OSC, HID, or network I/O.

### Plugin Manifest (`plugin.toml`)

Plugins installed under `$XDG_DATA_HOME/klang/plugins/<id>/` (or `/usr/share/klang/plugins/<id>/`) declare a `plugin.toml` manifest:

```toml
[plugin]
id = "obs-bridge"
name = "OBS WebSocket Bridge"
version = "0.1.0"
description = "Syncs Klang virtual sinks and mute states with OBS scenes"
api_version = "1"

[runtime]
command = ["./obs-bridge"]
restart = "on-failure" # "never" | "on-failure" | "always"
max_restarts = 5

[config]
schema = "config.schema.json" # optional JSON Schema path (currently metadata-only)
```

User configuration for each plugin lives under `$XDG_CONFIG_HOME/klang/plugins/<id>.toml`.

### Supervision & Environment

When a plugin is enabled, `klangd` (or an optional standalone `systemd --user` unit) clears the inherited environment and spawns it with only a minimal allowlist plus these standard variables:

- `KLANG_SOCKET`: path to `control.sock`
- `KLANG_TELEMETRY_SOCKET`: path to `telemetry.sock`
- `KLANG_PLUGIN_ID`: plugin identifier from `plugin.toml`
- `KLANG_PLUGIN_CONFIG`: path to the plugin's TOML config file

`klangd` supervises enabled plugins in their own process group with bounded exponential restart backoff, captures `stderr` (with bounded lossy UTF-8 framing) for `klang plugin logs <id>`, terminates the entire process group (`SIGTERM`, then a `SIGKILL` sweep after a 2 s grace timeout) on disable, reload, or daemon shutdown, and immediately sweeps surviving descendants (`SIGKILL`) after a natural exit. Enable/disable transitions are serialized so a replacement does not start until the previous process group has exited. Enable state is runtime-only and is not persisted across daemon restarts.

### Protocol & Undo Integration

- Plugins identify themselves during `system.hello` with a `ClientSource` (`"control"` for control-surface bridges or `"script"` for automation bridges) and their plugin name in `client`.
- Every state mutation a plugin makes enters the unified `klang-engine` undo/redo timeline with proper attribution, coalescing, and `history.batch` support.
- Plugins can also expose their own RPC namespace and event topics to CLI/GUI clients via `services.register` (the same mechanism `klang-control` uses to host `midi.*` outside `klangd`), backed by a TTL lease (`services.heartbeat`), per-call timeouts, and automatic EOF cleanup.
- RPC namespaces: `plugins.*` (`plugins.list`, `plugins.status`, `plugins.enable`, `plugins.disable`, `plugins.reload`, `plugins.logs`) and `services.*` (`services.register`, `services.heartbeat`, `services.unregister`, `services.list`, `services.publish_event`).

---

## Tier 2: In-Daemon Automation Scripts (Sandboxed Luau)

For lightweight reactive logic that does not need external hardware or network I/O (ducking music when a call starts, routing specific streams by metadata predicates, toggling presets on profile changes), spawning a separate daemon can feel heavy.

Klang embeds **Luau** via `mlua` (`luau` + `sandbox(true)`), running strictly on the off-RT control plane with an 8 MiB memory ceiling and a 50 ms / 100k-interrupt execution budget per callback.

### Type Safety & Linting (`klang.d.luau`)

- Export the canonical type definitions via `klang script types --out ~/.config/klang/scripts/klang.d.luau` (or `scripts.types` RPC) and pass them to `luau-lsp` as a definition file (`luau-lsp.types.definitionFiles` in editor settings or `luau-lsp analyze --definitions=...`) for autocomplete and `--!strict` static type checking.
- `klang script check <file.luau>` (and `scripts.check` RPC) compiles and dry-run loads scripts inside a fresh sandbox, warning if `--!strict` is missing and rejecting syntax errors, unknown event topics, `require` calls, top-level mutations, or runaway loops. Static type checking itself is performed by `luau-lsp` / `luau-analyze` against `klang.d.luau`.
- RPC namespace (`scripts.*`): `scripts.list`, `scripts.reload`, `scripts.check`, `scripts.types`.

### Script Lifecycle & Safety Rails

- Scripts live in `$XDG_CONFIG_HOME/klang/scripts/*.luau` (`.d.luau` type files are ignored) and reload via `klang script reload` (or `scripts.reload`).
- **Never on the RT audio thread:** Scripts run off-RT on blocking worker threads in response to control-plane `EventNotification`s (`graph`, `virtual`, `route`, `mixer`, `dsp`, `profile`, `status`, `midi`, `services`). Events emitted by `ClientSource::Script`, `history` events, and undo/redo replays are skipped to prevent feedback loops.
- **Bounded execution & sandbox:** `StdLib::PACKAGE` and `require` are removed before `lua.sandbox(true)`. Every load and callback runs with a 50 ms / 100k-interrupt budget (100 ms total per event) and an 8 MiB VM memory cap.
- **Transactional mutations:** `klang.set_gain`, `klang.set_mute`, `klang.set_solo`, `klang.set_mono`, and `klang.load_profile` execute normal `klang-engine` transactions (`source = "script"`), respecting safety ceilings and unified undo history.

```lua
--!strict
-- Example: duck music when mixer state changes
klang.on("mixer", function(evt: KlangEvent)
  klang.set_gain("music", -6.0)
  klang.log("info", "ducked music on rev " .. tostring(evt.revision))
end)
```

---

## Tier 3: Real-Time Audio DSP Plugins (CLAP & LV2)

Audio effects running inside PipeWire's `pw_filter` `process` callback operate under hard real-time constraints: **zero heap allocations, zero locks, zero syscalls, and zero GC pauses**. No scripting language (Lua, JS, Rhai) belongs in this path.

External DSP plugins integrate behind `klang_dsp::AudioEffect`:

1. **CLAP (primary target):** Clean C ABI, explicit thread-safety contracts, sample-accurate modulation, and strong Rust hosting support via `clack-host`.
2. **LV2 (secondary target):** Unlocks the existing Linux open-source audio plugin ecosystem (LSP, Calf, x42, ZamAudio, etc.).

### Hosting & Isolation

- `klang-plugin-host` implements `klang_dsp::ExternalPluginHost` using safe Rust host wrappers: `clack-host` + `clack-extensions` for CLAP (with a dedicated CLAP main-thread actor handling bundle loading, state restore, activation, and deactivation while `PluginAudioProcessor` runs on the RT thread) and `livi` (`lilv`) for LV2 (supporting `urid:map`, `options`, `buf-size`, `worker:schedule`, control ports, and the `state` extension).
- `dsp.plugins.list` (and `klang dsp plugins`) and `dsp.plugins.params` (and `klang dsp plugin-params --format clap|lv2 --plugin <id>`) run off the engine actor thread via `spawn_blocking`.
- `DspEffectParams::External` serializes `plugin_id`, `format`, named parameter overrides, and optional base64 state blobs alongside Klang presets and profiles. Updating parameters or bypass on an existing external slot sends lock-free in-place `DspCommand` updates over `rtrb` without tearing down or reloading the plugin instance.
- `ExternalPluginBridge` wraps `ExternalAudioProcessor` behind `klang_dsp::AudioEffect` with a cooperative atomic fault-bypass guard (`is_faulted`) and output sample sanitization. Headless tests use `PassthroughPluginHost` (pure-Rust bundle discovery + `PassthroughExternalProcessor`); `klangd` injects `NativePluginHost` by default.
- **Optional out-of-process crash isolation:** Start `klangd --isolate-plugins` (or set `KLANG_ISOLATE_PLUGINS=1`, or `isolate_plugins = true` in `config.toml`) to wrap `NativePluginHost` in `IsolatedPluginHost`. Each plugin instance (and parameter inspection) runs in a dedicated `klangd --dsp-worker <socket>` subprocess over a private `0600` Unix socket (in `$XDG_RUNTIME_DIR/klang-dsp/`, or `/tmp/klang-dsp-<uid>/` when unset; the directory must be a real `0700` directory owned by the daemon's user, otherwise isolation refuses to start). Workers run with a cleared/allowlisted environment and their own process group, and audio crosses to a dedicated IPC thread through lock-free `rtrb` rings with pre-allocated buffers (one `max_block` of async pipeline latency is reported by `latency_samples()`), so the RT callback performs no socket I/O or blocking waits. If a third-party CLAP/LV2 binary segfaults, aborts, or hangs, only the worker dies: `IsolatedAudioProcessor` detects the fault without blocking, leaves dry audio untouched, and flips `ExternalPluginBridge` into permanent bypass without taking down `klangd`. Startup fails closed if isolation was explicitly requested but the worker host cannot initialize.

---

## Design Trade-offs (What We Intentionally Avoided)

- **Embedded JS sandbox for integrations:** A sandboxed JS engine still lacks raw HID, MIDI, serial, OSC, and socket access unless `klangd` manually binds every OS API, while adding a heavy parser and C runtime build to the daemon. Out-of-process socket plugins solve external integrations cleanly in any language.
- **WASM Component Model / WIT for integrations:** Strong sandboxing, but WASI does not expose Linux hardware interfaces (`hidraw`, ALSA rawmidi, serial, D-Bus) without custom host interfaces. The engineering and maintenance cost is disproportionate when Unix-domain socket processes already give full OS isolation and multi-language support.
- **Rhai for in-daemon scripts:** Pure Rust and convenient for tiny expressions, but slower than Luau, unfamiliar to Linux audio users, and lacking mature LSP/editor tooling.
- **Scripting inside the RT audio callback:** Any GC pause or allocator hit inside `pw_filter` produces audible XRUNs.

---

## CLI Surface

```sh
# Tier 1: Out-of-process integration plugins & dynamic services
klang plugin list
klang plugin status <id>
klang plugin enable <id>
klang plugin disable <id>
klang plugin reload <id>
klang plugin logs <id> [--lines <N>]
klang services

# Tier 2: In-daemon automation scripts
klang script list
klang script check <path>
klang script reload
klang script types [--out <path>]

# Tier 3: Native DSP plugins
klang dsp plugins
klang dsp plugin-params --format clap|lv2 --plugin <id>
```
