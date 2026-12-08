# Klang Plugin Architecture

Klang separates extensibility into **three distinct tiers** based on latency, I/O needs, and real-time safety. Audio processing and external device integrations have opposite constraints, so forcing both into a single runtime creates either audio glitches or painful I/O limitations.

| Tier | Domain | Mechanism | Runs Where | Latency Budget |
|---|---|---|---|---|
| **1. Integration Plugins** | Hardware bridges, network protocols, weird setups (MIDI, OSC, Stream Deck HID, OBS, serial, D-Bus, Home Assistant) | Out-of-process binaries/scripts speaking `control.sock` + `telemetry.sock` | Separate OS process | 1 to 50 ms (~15 to 50 µs UDS overhead) |
| **2. Automation Scripts** | Reactive routing, ducking, conditional profile switches, custom event hooks | Embedded **Luau** or **LuaJIT** (`mlua`) | Off-RT control thread in `klangd` | < 1 ms |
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

When a plugin is enabled, `klangd` (or an optional standalone `systemd --user` unit) spawns it with standard environment variables:

- `KLANG_SOCKET`: path to `control.sock`
- `KLANG_TELEMETRY_SOCKET`: path to `telemetry.sock`
- `KLANG_PLUGIN_ID`: plugin identifier from `plugin.toml`
- `KLANG_PLUGIN_CONFIG`: path to the plugin's TOML config file

`klangd` supervises enabled plugins in their own process group with bounded exponential restart backoff, captures `stderr` (with bounded lossy UTF-8 framing) for `klang plugin logs <id>`, and sends `SIGTERM` to the process group (followed by `SIGKILL` after a 2 s grace timeout) on disable, reload, or daemon shutdown. Enable state is runtime-only and is not persisted across daemon restarts.

### Protocol & Undo Integration

- Plugins identify themselves during `system.hello` with a `ClientSource` (`"control"` for control-surface bridges or `"script"` for automation bridges) and their plugin name in `client`.
- Every state mutation a plugin makes enters the unified `klang-engine` undo/redo timeline with proper attribution, coalescing, and `history.batch` support.
- RPC namespace (`plugins.*`): `plugins.list`, `plugins.status`, `plugins.enable`, `plugins.disable`, `plugins.reload`, `plugins.logs`.

---

## Tier 2: In-Daemon Automation Scripts (Luau / LuaJIT)

For lightweight reactive logic that does not need external hardware or network I/O (ducking music when a call starts, routing specific streams by complex metadata predicates, toggling presets on device hotplug), spawning a separate daemon can feel heavy.

Klang's optional scripting layer embeds **Luau** or **LuaJIT** via `mlua`, running strictly on the off-RT control thread.

### Why Luau / LuaJIT

- **PipeWire ecosystem fit:** WirePlumber itself uses Lua, as do Neovim and mpv. Linux audio power users already know the language.
- **Performance and footprint:** Both Luau and LuaJIT start in microseconds, have tiny binary overhead, and run much faster than general-purpose pure-Rust scripting engines.
- **Sandboxing and tooling (Luau vs. LuaJIT):**
  - **Luau (default candidate):** Built-in sandboxing with safe standard libraries, optional gradual static typing, predictable memory/execution limits, and `luau-lsp` editor autocomplete using generated `.d.luau` definitions.
  - **LuaJIT (alternative candidate):** Peak runtime throughput and Lua 5.1 familiarity, though sandboxing untrusted scripts requires more care and it lacks native static typing.
  - The final choice between Luau and LuaJIT will be locked in at the start of M6 via a short benchmark and `mlua` integration spike.

### Script Lifecycle & Safety Rails

- Scripts live in `$XDG_CONFIG_HOME/klang/scripts/*.luau` (or `*.lua`) and hot-reload on file change (or via `klang script reload`).
- **Never on the RT audio thread:** Scripts run only in response to control-plane events (`on_node_added`, `on_node_removed`, `on_stream_routed`, `on_profile_changed`, `on_device_hotplug`, timers).
- **Bounded execution:** Every callback runs with an instruction/time budget so an accidental infinite loop is aborted cleanly instead of stalling `klangd`.
- **Transactional mutations:** Script calls into the `klang` API execute normal `klang-engine` transactions (`source = "script:<name>"`), respecting safety ceilings and unified undo history.

```lua
-- Example: duck music when Discord voice stream becomes active
klang.on("node.added", function(node)
  if node.app_name == "Discord" and node.media_class == "Stream/Output/Audio" then
    klang.set_gain("klang.sink.music", -6.0, { label = "Auto-duck for Discord" })
  end
end)
```

---

## Tier 3: Real-Time Audio DSP Plugins (CLAP & LV2)

Audio effects running inside PipeWire's `pw_filter` `process` callback operate under hard real-time constraints: **zero heap allocations, zero locks, zero syscalls, and zero GC pauses**. No scripting language (Lua, JS, Rhai) belongs in this path.

External DSP plugins integrate behind `klang_dsp::AudioEffect`:

1. **CLAP (primary target):** Clean C ABI, explicit thread-safety contracts, sample-accurate modulation, and strong Rust hosting support via `clack-host`.
2. **LV2 (secondary target):** Unlocks the existing Linux open-source audio plugin ecosystem (LSP, Calf, x42, ZamAudio, etc.).

### Hosting & Isolation

- Parameter updates flow from `klang-engine` to the RT callback over the same lock-free SPSC ring buffers (`rtrb`) used by built-in `klang-effects`.
- Plugin state blobs serialize alongside Klang presets and profiles so switching profiles restores third-party DSP settings cleanly.
- Native C/C++ plugins can segfault. An optional out-of-process DSP host wrapper (or crash-guarded chain isolation) will be evaluated so a misbehaving native plugin can be bypassed without crashing `klangd`.

---

## Design Trade-offs (What We Intentionally Avoided)

- **Embedded JS sandbox for integrations:** A sandboxed JS engine still lacks raw HID, MIDI, serial, OSC, and socket access unless `klangd` manually binds every OS API, while adding a heavy parser and C runtime build to the daemon. Out-of-process socket plugins solve external integrations cleanly in any language.
- **WASM Component Model / WIT for integrations:** Strong sandboxing, but WASI does not expose Linux hardware interfaces (`hidraw`, ALSA rawmidi, serial, D-Bus) without custom host interfaces. The engineering and maintenance cost is disproportionate when Unix-domain socket processes already give full OS isolation and multi-language support.
- **Rhai for in-daemon scripts:** Pure Rust and convenient for tiny expressions, but slower than Luau/LuaJIT, unfamiliar to Linux audio users, and lacking mature LSP/editor tooling.
- **Scripting inside the RT audio callback:** Any GC pause or allocator hit inside `pw_filter` produces audible XRUNs.

---

## CLI Surface

```sh
# Tier 1: Out-of-process integration plugins
klang plugin list
klang plugin status <id>
klang plugin enable <id>
klang plugin disable <id>
klang plugin reload <id>
klang plugin logs <id> [--lines <N>]

# Tier 2: In-daemon automation scripts
klang script list
klang script check <path>
klang script reload

# Tier 3: Native DSP plugins
klang dsp plugins
```
