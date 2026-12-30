# Klang Socket Protocol Specification

`klangd` exposes a versioned, language-agnostic Unix-domain socket API designed so **CLI**, **GUI**, **shell scripts**, **AI coding agents**, and **third-party tools** can all interact with the daemon cleanly.

---

## Transports & Socket Paths

All sockets live in `$XDG_RUNTIME_DIR/klang/` (when `XDG_RUNTIME_DIR` is unset, the per-user fallback is `/tmp/klang-<user>-<uid>/`). `klangd` requires the socket parent to be a real `0700` directory owned by the daemon UID (custom `--socket` parents must also be private), binds sockets `0600`, and verifies peer credentials (`SO_PEERCRED`) before serving:

| Socket | Format | Purpose |
|---|---|---|
| `$XDG_RUNTIME_DIR/klang/control.sock` | **NDJSON JSON-RPC 2.0** (UTF-8, `\n`-delimited) | Control commands, graph/state queries, schema discovery, and push event subscriptions |
| `$XDG_RUNTIME_DIR/klang/telemetry.sock` | **Compact Binary Frames** (little-endian, count-delimited) | Opt-in 60 Hz stereo Peak/RMS meters, gain reduction, and on-demand FFT bins |

### Why Split Control (NDJSON) and Telemetry (Binary)?

- **Universal accessibility on `control.sock`:** Any tool in any language (including `socat`, `jq`, Python, TypeScript, Go, and Waybar scripts) can talk to `klangd` with zero binary framing code.
- **Zero-overhead high-frequency metering on `telemetry.sock`:** Only real-time visualizers (like `klang-gui`) connect to `telemetry.sock`. When zero telemetry clients are connected, `klangd` performs **zero** meter serialization and **zero** FFT computation.

---

## Control Plane (`control.sock`)

### Framing & Encoding

- One JSON object per line, terminated by `\n` (`0x0A`).
- Maximum message size: **4 MiB**.
- Follows **JSON-RPC 2.0** (`"jsonrpc": "2.0"`):
  - **Request:** `{"jsonrpc":"2.0","id":1,"method":"...","params":{...}}`
  - **Response (ok):** `{"jsonrpc":"2.0","id":1,"result":{...}}`
  - **Response (err):** `{"jsonrpc":"2.0","id":1,"error":{"code":-32001,"message":"...","data":{...}}}`
  - **Notification (server → client event):** `{"jsonrpc":"2.0","method":"events.notify","params":{...}}`

### Handshake & Versioning

Clients should begin with `system.hello` (one-shot CLI/script calls may omit it and default to the current minor version):

```json
-> {"jsonrpc":"2.0","id":1,"method":"system.hello","params":{"protocol":"1.0","client":"klang-cli","source":"cli"}}
<- {"jsonrpc":"2.0","id":1,"result":{"protocol":"1.0","daemon_version":"0.1.0","revision":42,"capabilities":["pipewire.live","history.undo"]}}
```

- **Semantic protocol versioning:** `major.minor`. Breaking changes increment `major`; additive methods/fields increment `minor`. `klangd` rejects an incompatible hello major version with `INVALID_PARAMS`, and `klang-client` refuses to return a client whose negotiated major differs from its own.
- **Capability flags:** `klangd` advertises its built-in capabilities (`history.undo`, `telemetry.v1`, and `pipewire.live` when connected to a live PipeWire daemon) merged with capability flags from live external services registered via `services.register` (for example, `midi.v1` while `klang-control` is connected).
- **`source` attribution:** Clients declare their `source` (`cli`, `agent`, `gui`, `control`, `script`) so undo history and audit logs record who made each change.

---

## Core Method Namespaces

> For exact parameter schemas, shared types, and return payloads generated directly from `klang-protocol`, see [docs/api/reference.md](api/reference.md) and the machine-readable OpenRPC 1.3 spec at [docs/api/openrpc.json](api/openrpc.json) (regenerated via `cargo xtask schema`).

### 1. `system.*` — Daemon Info & Introspection

| Method | Description |
|---|---|
| `system.hello` | Negotiate protocol version, register client metadata, return capabilities and current `revision`. |
| `system.status` | Audio engine health: PipeWire connection state, sample rate, quantum, latency, xruns, DSP CPU %, active profile. |
| `system.schema` | Returns machine-readable JSON Schema for all RPC methods, params, and return types (used by CLI completions, API doc generation, and third-party SDKs). |
| `system.snapshot` | Full authoritative state snapshot at the current `revision` (PipeWire graph, `default_sink`/`default_source`, virtual nodes, routes, mixer strips/buses, DSP chains, profiles). |
| `system.set_clock` | Override or reset (`0` for auto) PipeWire `clock.force-rate` / `clock.force-quantum` via `settings` metadata and re-prepare live DSP chains (`SetClockParams` -> `AudioStatus`). |
| `system.info` | Return running daemon version, protocol version, PID, uptime, executable path, detected install source (`nix`, `flatpak`, `system_package`, `manual`, `development`, `unknown`), supervisor (`systemd` or `none`), whether the binary was replaced on disk, and whether live state was restored from a restart hand-over (`DaemonInfo`). |
| `system.metrics` | Return on-demand audio latency, DSP CPU %, xruns, and memory usage (`VmRSS` in bytes) for `klangd`, registered services, supervised plugins, and connected clients (`SystemMetrics`). Collected lazily on request with zero background polling. |
| `system.restart` | Save live state to `resume.toml` in the private runtime directory, broadcast a `status` event (`{"action":"restarting","mode":"systemd"|"exec"}`), reply with `RestartResult`, and restart `klangd` (exit `75` under systemd with `RestartForceExitStatus=75`, or `exec` the on-disk binary when unsupervised). |

### 2. `graph.*` — PipeWire-Native Graph Inspection & Control

| Method | Description |
|---|---|
| `graph.list_nodes` | List all PipeWire nodes (filterable by `kind`: `sink`, `source`, `stream_out`, `stream_in`, `virtual_sink`, `virtual_source`, and optional `klang_managed_only: true`). |
| `graph.list_ports` | List ports for a node or the entire graph. |
| `graph.list_links` | List active PipeWire links. |
| `graph.link` | Create a channel-matched link between `output_node` and `input_node`, or explicit port links when `port_pairs` is provided. |
| `graph.unlink` | Remove links between two nodes or by `link_id`. |
| `graph.set_default` | Set the system default hardware/virtual sink or source (via PipeWire `default` metadata). |
| `graph.set_node_volume` | Set volume (`gain_db`) and/or `mute` on any PipeWire node. |

### 3. `virtual.*` — Klang-Managed Virtual Sinks & Sources

| Method | Description |
|---|---|
| `virtual.create` | Create a Klang-managed virtual sink or virtual source (`id`, `label`, `kind`: `sink \| source`, `channels`, `color`, optional `dsp` chain). |
| `virtual.update` | Rename, recolor, reorder, or update properties of a virtual node. |
| `virtual.delete` | Destroy a virtual sink/source and clean up its links (undoable). |
| `virtual.list` | List all Klang-managed virtual nodes and their live PipeWire IDs. |

### 4. `route.*` — Application Routing & Persistent Rules

| Method | Description |
|---|---|
| `route.list_apps` | List active application audio streams and their current target sink/source. |
| `route.assign_app` | Route an active app stream to a target sink/source (sets PipeWire `target.object` metadata). Optional `remember` (`true`/`false`, defaults to `global.remember_app_routes`) saves or updates an auto-routing rule. Explicit `false` holds a per-stream override until the stream ends, a matching rule changes, or a new profile is loaded. |
| `route.rules.list` | List persistent auto-routing rules (`match_field`: `binary \| app_name \| media_role`, `pattern`, `target`). |
| `route.rules.add` | Add or update a persistent auto-routing rule (replaces an existing rule with the same `match_field` and `pattern`). |
| `route.rules.remove` | Remove an auto-routing rule by ID. |
| `route.patchbay.list` | List persistent port-to-port patchbay connection rules (`PatchbayRule[]`). |
| `route.patchbay.add` | Add a persistent port-to-port patchbay `connect` or `block` rule (`AddPatchbayRuleParams` -> `PatchbayRule`). |
| `route.patchbay.remove` | Remove a persistent patchbay connection rule by ID (`RemoveRuleParams` -> `null`). |

### 5. `mixer.*` — Optional Mixer & Bus Controls

Built cleanly on top of virtual/hardware nodes:

| Method | Description |
|---|---|
| `mixer.set_gain` | Set node gain in dB (rejected with `SAFETY_LIMIT` when above the configured safety ceiling, default `+12.0 dB`). |
| `mixer.set_pan` | Set stereo balance (`-1.0..=1.0`). |
| `mixer.set_mute` | Set or toggle mute state. |
| `mixer.set_solo` | Set or toggle solo state. |
| `mixer.set_mono` | Set or toggle mono sum. |
| `mixer.set_send` | Enable/disable or set per-send gain from a source/virtual strip to an output bus. |

### 6. `dsp.*` — Inline DSP Chains & Presets

| Method | Description |
|---|---|
| `dsp.get_chain` | Inspect the ordered DSP chain on a virtual node or hardware device (device FX). |
| `dsp.add_effect` | Append or insert an effect (`parametric_eq`, `noise_suppression`, `noise_gate`, `compressor`, `limiter`, `de_esser`, `crossfeed`, `stereo_tools`, `signal_generator`, `loudness`, `multiband_compressor`, `convolver`, `sidechain_ducker`, `crossover`, `external`). |
| `dsp.update_effect` | Update parameters of a specific effect slot (live lock-free RT update). |
| `dsp.set_bypass` | Bypass/enable a single effect slot or the entire node chain. |
| `dsp.reorder` | Reorder effect slots in a node's DSP chain. |
| `dsp.remove_effect` | Remove an effect slot. |
| `dsp.import_autoeq` | Parse and apply an AutoEQ / EqualizerAPO `.txt` filter file to a node's Parametric EQ. |
| `dsp.export_autoeq` | Export a node's Parametric EQ to AutoEQ `.txt` format. |
| `dsp.presets.list` / `dsp.presets.load` / `dsp.presets.save` | Manage reusable per-effect TOML presets. |
| `dsp.chains.list` / `dsp.chains.save` / `dsp.chains.load` / `dsp.chains.delete` | Manage reusable whole-chain DSP presets under `$XDG_CONFIG_HOME/klang/chains/` (`dsp.chains.load` is undoable and applies to virtual nodes or hardware devices). |
| `dsp.ab.store` / `dsp.ab.swap` / `dsp.ab.clear` | Store, undoably A/B swap, or clear an ephemeral comparison snapshot of a target node's DSP chain. |
| `dsp.plugins.list` | Discover installed native CLAP and LV2 DSP plugins (`DspPluginInfo[]`). |
| `dsp.plugins.params` | Inspect exposed parameter metadata for a discovered CLAP or LV2 plugin (`DspPluginParamInfo[]`). |

**Targets and device FX.** Every `target` names a Klang virtual node by logical ID (or numeric node ID). It can also name a **hardware sink or source** by PipeWire `node.name` or numeric node ID; that edits the device's own chain (device FX). Everything played to the sink, or captured from the source, then passes through the chain. This includes apps routed straight to the device and the default device.

- Device chains are keyed by `node.name`, so they survive replugging and are saved in profiles as `[[device_fx]]` entries (`node_name`, `dsp_chain`).
- They are undoable like any other change.
- Snapshots report them on the device's `NodeInfo.dsp_chain`, which is omitted when empty.
- Meters for a device's chain are published under the device's node ID.
- Device FX supports 1..=8 channel devices (mono, stereo, quad, 5.1, 7.1).

### 7. `profile.*` — Topology Profiles

| Method | Description |
|---|---|
| `profile.list` | List saved profiles under `$XDG_CONFIG_HOME/klang/profiles/`. |
| `profile.create` | Create a new named profile (copying the current topology or starting empty), optionally activating it (`CreateProfileParams` -> `ProfileSummary`). |
| `profile.load` | Switch active profile and reconcile PipeWire nodes, links, and DSP chains. |
| `profile.save` | Save current live topology to a named profile (atomic TOML write). |
| `profile.delete` | Delete a saved profile. |
| `profile.leases.acquire` / `profile.leases.heartbeat` / `profile.leases.release` / `profile.leases.list` | Manage tokenized TTL profile override leases (highest priority wins; restores base profile on release/expiry; cleared by manual `profile.load`). |

### 8. `history.*` — Unified Transactions & Undo/Redo

| Method | Description |
|---|---|
| `history.batch` | Execute an array of mutations as a **single atomic, undoable transaction** with a custom `label` and optional `expected_revision`. |
| `history.undo` | Revert the most recent transaction (or `count` transactions). |
| `history.redo` | Re-apply the most recently undone transaction. |
| `history.list` | Inspect recent undo/redo entries (with `revision`, `source`, `label`, `timestamp`). |

### 9. `events.*` — Live Subscriptions

| Method | Description |
|---|---|
| `events.subscribe` | Subscribe to push notifications by topic (`graph`, `virtual`, `route`, `mixer`, `dsp`, `profile`, `history`, `status`, `midi`, `services`). |
| `events.unsubscribe` | Unsubscribe from one or more topics. |

Each `events.notify` payload includes `revision`, `topic`, `source`, and a compact delta so clients stay in sync without polling.

### 10. `plugins.*`: Tier 1 Out-of-Process Integration Plugins

| Method | Description |
|---|---|
| `plugins.list` | List discovered integration plugins and their supervision status (`PluginInfo[]`). |
| `plugins.status` | Inspect status for one plugin (`{ id }` -> `PluginInfo`). |
| `plugins.enable` | Start supervising an integration plugin (`{ id }` -> `PluginInfo`). |
| `plugins.disable` | Stop a supervised plugin (`{ id }` -> `PluginInfo`). |
| `plugins.reload` | Re-read manifest and restart if enabled (`{ id }` -> `PluginInfo`). |
| `plugins.logs` | Fetch recent captured stderr lines (`{ id, lines? }` -> `{ id, lines }`). |

### 11. `scripts.*`: Tier 2 Luau Automation Scripts

| Method | Description |
|---|---|
| `scripts.list` | List discovered `.luau` scripts, loaded status, registered hooks, and last error (`ScriptInfo[]`). |
| `scripts.reload` | Re-scan `<config_root>/scripts/` and reload all scripts inside fresh sandboxes (`ScriptInfo[]`). |
| `scripts.check` | Static `--!strict` lint and sandboxed dry-run load (`{ path?, source? }` -> `ScriptCheckResult`). |
| `scripts.types` | Return canonical `klang.d.luau` type definitions (`{ filename, content }`). |

### 12. `midi.*`: MIDI Devices, Bindings & Interactive MIDI Learn (Served by `klang-control`)

The `midi.*` namespace is served by `klang-control` via `services.register` (namespace `"midi"`, capability `"midi.v1"`). Clients call these methods through `klangd`'s `control.sock` transparently; if `klang-control` is not running, calls return `METHOD_NOT_FOUND` (`-32601`).

| Method | Description |
|---|---|
| `midi.state` | Return live MIDI availability, discovered ALSA input ports, bindings, active learn session, last input activity, presets, surfaces and surface templates, active capture, last captured control, and the current shift layer (`MidiState`). |
| `midi.set_port_enabled` | Enable or disable listening on a MIDI input port by ID or display name and persist the choice in `midi.toml` (`{ port_id, enabled }` -> `MidiState`). |
| `midi.add_binding` | Add a MIDI binding (`matcher`, `action`, optional `label` / `device` filter) and persist `midi.toml` (`AddMidiBindingParams` -> `MidiBinding`). |
| `midi.update_binding` | Replace an existing MIDI binding by `id` and persist `midi.toml` (`MidiBinding` -> `MidiBinding`). |
| `midi.remove_binding` | Remove a MIDI binding by `id` and persist `midi.toml` (`{ id }` -> `null`). |
| `midi.learn_start` | Start an interactive MIDI Learn session to re-bind an existing `binding_id` or create a new binding for `action` (`StartMidiLearnParams` -> `MidiState`). |
| `midi.learn_cancel` | Cancel any active MIDI Learn session (`MidiState`). |
| `midi.set_config` | Update global MIDI settings such as `idle_deadband` (`0..=16` 7-bit ticks) and persist `midi.toml` (`SetMidiConfigParams` -> `MidiState`). |
| `midi.load_preset` | Load a built-in controller preset (e.g. `sz-minicontrol`) mapped onto current virtual channels (`{ preset }` -> `MidiState`). |
| `midi.save_surface` | Create or replace a controller surface (`MidiSurface`: named controls with kind, grid position, learned matcher, input mode, LED feedback, optional shift control). Bindings attached to its controls are re-synced; bindings whose control disappeared are detached (`MidiSurface` -> `MidiState`). |
| `midi.remove_surface` | Delete a surface; its bindings stay and are detached (`{ id }` -> `MidiState`). |
| `midi.capture_start` | Start a capture: with `control_id`, the next moved control is learned into it (kind and relative/latching input detected); without, discover mode appends and auto-lays-out every new control. Publishes a `captured` event per control (`StartMidiCaptureParams` -> `MidiState`). |
| `midi.capture_cancel` | Stop any capture (`MidiState`). |
| `midi.assign_controls` | Set (or clear with `action: null`) what surface controls do on a shift layer (`0` base, `1` shift); bindings inherit the control's matcher, device, and input mode (`AssignMidiControlsParams` -> `MidiState`). |
| `midi.export_surface` | Serialize a surface as a shareable TOML file, without the local device name (`{ id }` -> `MidiSurfaceFile`). |
| `midi.import_surface` | Import a surface TOML file; a clashing id gets a `-N` suffix (`MidiSurfaceFile` -> `MidiState`). |

### 13. `services.*`: Dynamic Service Broker & RPC Proxying

External services (such as `klang-control` or Tier 1 integration plugins) can claim a non-reserved RPC namespace on `klangd`'s `control.sock`. `klangd` proxies incoming `<namespace>.*` requests over the registering service's bidirectional socket connection, merges its advertised capabilities into `system.hello`, emits `EventTopic::Services` deltas on register/unregister/expiry, and cleans up automatically on EOF or TTL lease expiry. Built-in namespaces (`system`, `graph`, `virtual`, `route`, `mixer`, `dsp`, `profile`, `history`, `events`, `plugins`, `scripts`, `services`, `config`) are reserved and cannot be claimed.

| Method | Description |
|---|---|
| `services.register` | Claim a non-reserved RPC namespace with a TTL lease (`5..=300` s, default `30` s), capability flags, allowed methods, event topics, and per-call timeout (`500..=30000` ms, default `5000` ms) (`RegisterServiceParams` -> `RegisteredServiceResult`). |
| `services.heartbeat` | Renew an active service lease on the owning connection (`{ lease_id }` -> `ServiceHeartbeatResult`). |
| `services.unregister` | Release a service lease early and fail any in-flight proxied calls (`{ lease_id }` -> `null`). |
| `services.list` | List all live registered services, their namespaces, capabilities, methods, topics, and lease expiry (`ServiceInfo[]`). |
| `services.publish_event` | Broadcast an `events.notify` delta on one of the service's authorized topics (`PublishServiceEventParams` -> `null`). |

### 14. `config.*`: Global Settings, Export/Import & EasyEffects Migration

| Method | Description |
|---|---|
| `config.get` | Return current global daemon settings from `config.toml` including `auto_save` and `default_profile` (`GlobalSettings`). |
| `config.update` | Update one or more global daemon settings and persist `config.toml` (`UpdateGlobalSettingsParams` -> `GlobalSettings`). |
| `config.export` | Export `config.toml`, saved profiles, per-effect presets, and `midi.toml` as a versioned TOML bundle (`SettingsExportResult`). |
| `config.import` | Validate and import a versioned TOML settings bundle (`merge` or `replace`), optionally reloading the active profile (`SettingsImportParams` -> `SettingsImportResult`). |
| `config.export_profile` | Export a single saved profile as pretty-printed TOML (`ProfileNameParams` -> `string`). |
| `config.import_profile` | Import a standalone profile TOML under a name, optionally activating it (`ImportProfileParams` -> `ProfileSummary`). |
| `config.easyeffects.discover` | Discover local EasyEffects config directories (XDG + Flatpak or explicit `path`), presets, and device autoload rules (`DiscoverEasyEffectsParams` -> `EasyEffectsDiscoveryResult`). |
| `config.easyeffects.import_preset` | Convert an EasyEffects preset JSON into Klang DSP slots, optionally applying to a target node (undoable) and/or saving per-effect presets (`ImportEasyEffectsPresetParams` -> `ImportEasyEffectsPresetResult`). |
| `config.easyeffects.migrate` | Migrate an EasyEffects config directory (presets and autoload device FX mappings) into a Klang profile and per-effect presets (`MigrateEasyEffectsParams` -> `MigrateEasyEffectsResult`). |

### 15. `devices.*`: Hardware Device Bindings, Aliases & Fallbacks

| Method | Description |
|---|---|
| `devices.list` | List configured hardware device bindings (`devices.toml`), live PipeWire matches, fallback resolution, and per-device DSP chains (`DeviceBindingInfo[]`). |
| `devices.set` | Create or update a `[devices.<alias>]` hardware binding (globs on `node.name`, `device.serial`, `api.bluez5.address`, `node.description`, ordered `fallback`, and optional `dsp_chain`) and reconcile sends and device DSP (`SetDeviceBindingParams` -> `DeviceBindingInfo`). |
| `devices.remove` | Remove a hardware device binding by alias and reconcile sends and device DSP (`RemoveDeviceBindingParams` -> `null`). |
| `devices.profiles.list` | List PipeWire hardware audio devices (cards) and their selectable card profiles (`AudioDeviceProfilesInfo[]`). |
| `devices.profiles.set` | Switch a PipeWire hardware audio device to another card profile index via `SPA_PARAM_Profile` (`SetDeviceProfileParams` -> `null`). |

---

## Standard Error Codes

| Code | Name | Meaning |
|---|---|---|
| `-32700`, `-32600`..`-32603` | Standard JSON-RPC | Parse error, invalid request, method not found, invalid params, internal error |
| `-32001` | `NOT_FOUND` | Unknown node, port, link, effect slot, rule, or profile |
| `-32002` | `REVISION_CONFLICT` | `expected_revision` did not match current daemon revision |
| `-32003` | `SAFETY_LIMIT` | Parameter exceeded safety guardrails (e.g. gain above ceiling) |
| `-32004` | `PIPEWIRE_UNAVAILABLE` | Live PipeWire daemon disconnected or rejected operation |
| `-32005` | `NOTHING_TO_UNDO` | Undo or redo stack is empty |
| `-32006` | `SERVICE_UNAVAILABLE` | Registered external service disconnected or its lease expired mid-call |
| `-32007` | `SERVICE_TIMEOUT` | Registered external service did not reply within its `request_timeout_ms` budget |
| `-32008` | `NAMESPACE_CONFLICT` | Requested service namespace is reserved by `klangd` or already claimed by another live service |

---

## Telemetry Plane (`telemetry.sock`)

Clients that need 60 Hz visual metering connect to `$XDG_RUNTIME_DIR/klang/telemetry.sock` and send an 8-byte little-endian subscription header:

```text
Subscription Header (8 bytes):
  magic:       u16   (0x4B4C = "KL")
  version:     u8    (1)
  fps:         u8    (requested frame rate, e.g. 30 or 60)
  fft_node_id: u32   (optional single node ID for live spectrum bins; 0 = none)
```

`klangd` streams compact little-endian binary frames:

```text
Header (12 bytes):
  magic:       u16   (0x4B4C = "KL")
  version:     u8    (1)
  flags:       u8    (bit 0: has_fft)
  seq:         u32   (monotonic frame sequence)
  node_count:  u16
  fft_bins:    u16   (0 unless bit 0 set)

Per-node meter record (24 bytes × node_count):
  node_id:     u32
  peak_l_db:   f32
  peak_r_db:   f32
  rms_l_db:    f32
  rms_r_db:    f32
  gr_db:       f32   (compressor/limiter gain reduction, 0.0 if none)

Optional FFT payload (4 bytes × fft_bins):
  magnitudes:  [f32; fft_bins]   (dBFS per log-spaced display bin)
```

If a telemetry client falls behind, `klangd` skips missed ticks and disconnects subscribers whose socket write blocks past the frame write timeout (2 s) rather than blocking the audio or control plane.
