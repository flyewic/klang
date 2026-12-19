# Klang Roadmap

Klang is built **daemon-first**: solid PipeWire integration, a reliable socket API, CLI (with `--skill` for agents), and inline DSP ship *before* the desktop GUI. Each milestone requires headless tests (via `MockPipeWire`), protocol schema checks, and clean `cargo xtask check`.

## Release Scope

| Release | Milestones | Scope |
|---|---|---|
| **0.1.0** | **M0 + M1 + M2** | Usable daily-driver daemon + CLI (`--json`, `--skill`) + declarative NixOS/Home Manager config (`klangd`, `klang`, live PipeWire + WirePlumber routing, virtual sinks/sources, profiles, unified undo/redo) |
| **0.2.0** | **M3 + M4 + M5 + M6** | Inline `pw_filter` RT-safe DSP + `telemetry.sock` meters/FFT, `klang-gui` CPUI desktop client (tray, groups, zoom, app picker, themes), `klang-control` (MIDI/OSC/hotkeys), `klang profile hold` / `watch` (profile leases), and plugin ecosystem (out-of-process plugins, Luau scripts, CLAP/LV2 DSP with crash isolation) |

---

## Milestones

| Milestone | Target | Theme | Status |
|---|---|---|---|
| **M0** | `0.1.0` | Workspace foundation, `flake.nix` (devShell + packages + NixOS/HM modules), `xtask`, `klang-protocol` & `klang-client` | done |
| **M1** | `0.1.0` | `klangd` PipeWire-native graph engine: virtual sinks/sources, hardware discovery, WirePlumber-safe metadata routing, persistent rules, profiles | done |
| **M2** | `0.1.0` | Core Socket API (`control.sock` NDJSON), unified undo/redo engine, `klang` CLI (`--json`, `--skill`), and declarative NixOS/HM `settings` + `profiles` | done |
| **M3** | `0.2.0` | Inline PipeWire `pw_filter` real-time DSP: Parametric EQ (+ AutoEQ), Noise Suppression, Gate, Compressor, Limiter, De-Esser, `telemetry.sock` meters & off-RT FFT | done |
| **M4** | `0.2.0` | `klang-gui` desktop client (CPUI thin client): mixer console, docked/floating DSP drawer, patchbay (zoom, groups), 60 Hz telemetry, tray, headless visual snap tests | done |
| **M5** | `0.2.0` | External control daemon & profile lease automation (`klang-control` for MIDI/OSC/hotkeys, `klang profile hold` / `watch` for active-app profile leases) over `control.sock` | done |
| **M6** | `0.2.0` | Plugin ecosystem: out-of-process integration plugins (`plugin.toml` + supervisor), embedded Luau automation scripts (`mlua` + `klang.d.luau`), and native CLAP/LV2 DSP discovery & hosting (with optional crash isolation) | done |

---

## 0.1.0 Exit Criteria

- **PipeWire & WirePlumber (`klang-pw`):** hardware discovery and hotplug, Klang virtual sinks/sources (`klang.managed`, `node.passive`), `target.object` app routing, startup/hotplug link reconciliation, node volume/mute, and default sink/source selection.
- **Engine & Undo (`klang-engine`):** authoritative revisioned state, `expected_revision` checks, `history.batch`, coalesced undo/redo, auto-routing rule evaluation, and atomic TOML profile persistence via `klang-config`.
- **Daemon (`klangd`):** serves `$XDG_RUNTIME_DIR/klang/control.sock` (NDJSON JSON-RPC 2.0 + `events.subscribe` push deltas), loads startup config/profile, supports `--config-dir` and `/etc/klang` fallback, handles read-only Nix-managed configs cleanly, and runs under `systemd --user`.
- **CLI (`klang`):** `status`, `nodes`, `virtual` (`create`/`update`/`delete`/`list`), `link`/`unlink`, `route`/`rules`, `gain`/`mute`/`default`, `profile` (`list`/`load`/`save`/`delete`), `undo`/`redo`/`history`, `batch`, and `watch`, with human-readable and `--json` output, `--source` / `KLANG_SOURCE` undo attribution, and `klang --skill` (agent manual).
- **Declarative Nix Modules (`flake.nix`):** both `nixosModules.klangd` and `homeManagerModules.klangd` support `settings` (`config.toml`) and `profiles.<name>` (`profiles/<name>.toml`), verified by `nix flake check`.
- **Verification:** `cargo xtask check` passes cleanly, headless `MockPipeWire` integration tests cover engine + socket + CLI, and a manual smoke test passes on live PipeWire + WirePlumber.

---

## Milestone Details

### M0: Foundation, Flake & Protocol Crate (`0.1.0`)
- Fresh Cargo workspace with strict inward dependency enforcement (`cargo xtask deps`) and `cargo xtask check` (fmt, clippy `-D warnings`, nextest, shear, deny).
- Full `flake.nix`: reproducible `devShell`, package builds (`klangd`, `klang`, `klang-gui`), CI checks, and NixOS + Home-Manager `services.klangd` modules.
- `crates/klang-protocol`: NDJSON JSON-RPC 2.0 wire types, `system.hello` handshake, error codes, binary telemetry frame codec, and JSON Schema export.
- `crates/klang-client`: typed Rust Unix-domain socket client SDK.

### M1: PipeWire-Native Core (`0.1.0`)
- Live PipeWire backend (`pipewire-rs`) on a dedicated MainLoop thread + deterministic `MockPipeWire` for headless CI.
- Create, update, and destroy Klang-managed virtual sinks & virtual sources (`klang.managed = true`, `node.passive = true`).
- WirePlumber-friendly app routing using PipeWire `default` metadata (`target.object`) + declarative link reconciliation on startup and device hotplug.
- TOML config and profile persistence under `$XDG_CONFIG_HOME/klang/` with atomic temp-file + rename writes.

### M2: Core Socket API, Unified Undo, `klang` CLI & Nix Config (`0.1.0`)
- `klangd` serving `$XDG_RUNTIME_DIR/klang/control.sock` (NDJSON JSON-RPC 2.0) with revisioned state, `events.subscribe` push deltas, `history.batch`, and unified `history.undo` / `history.redo`.
- `klang` CLI binary (`klang status`, `klang nodes`, `klang virtual create/delete`, `klang route`, `klang gain`, `klang mute`, `klang profile`, `klang undo`, `klang batch`, `klang watch`) with `--json` output for scripts, Waybar, and keybinds, `--source` / `KLANG_SOURCE` attribution, and `klang --skill` for AI agents.
- `systemd --user` service unit (`klangd.service`) and declarative NixOS + Home Manager `settings` and `profiles` options (with `--config-dir`, `/etc/klang` fallback, read-only store safety, and `nix flake check` module evaluation).

### M3: Inline PipeWire `pw_filter` DSP (`0.2.0`)
- Pure-Rust RT-safe `klang-dsp` chains wired directly into PipeWire `pw_filter` audio `process` callbacks.
- Lock-free SPSC parameter & chain updates (`rtrb` / atomic snapshots) with per-sample smoothing and zero RT allocations.
- Built-in effects: Parametric EQ (with AutoEQ `.txt` import/export), RNNoise Noise Suppression, Noise Gate/Expander, Compressor, Brickwall Limiter, De-Esser.
- Lock-free stereo Peak/RMS metering + on-demand off-RT `realfft` spectrum streamed over `telemetry.sock` only while subscribed.

### M4: `klang-gui` Desktop Client
- Build `klang-gui` as a pure thin client over `klang-client` using CPUI and the Dark Discord / Precision Slate design system.
- Mixer console, docked DSP/EQ/FFT drawer, PipeWire patchbay, settings, and headless `cpui::Offscreen` visual snapshot tests.

### M5: External Control Surfaces (`klang-control`)
- Separate optional client daemon (`klang-control`) talking to `klangd` over `control.sock`.
- Registers the `midi.*` RPC namespace and `midi.v1` capability over `klangd`'s `services.*` broker, owning ALSA MIDI sequencer input, `midi.toml`, soft-takeover pickup, and interactive MIDI Learn, alongside OSC 1.0 UDP and hotkey bindings (`klang-control --trigger <combo>`).

### M6: Plugin Ecosystem & Extensibility
- See [Plugin Architecture](plugins.md) for the full design.
- **Out-of-process integration plugins:** `plugin.toml` manifest, `klangd` process supervisor with backoff/logs, `plugins.*` and `services.*` RPC namespaces, `klang plugin` / `klang services` CLI commands, and thin client SDKs over `control.sock`.
- **In-daemon automation scripts:** Embedded Luau (`mlua`) on the off-RT control thread with event hooks, execution budgets, hot-reload, and generated `klang.d.luau` type definitions.
- **Native real-time DSP plugins:** Native CLAP (`clack-host`) and LV2 (`livi`) discovery, parameter inspection, and real-time hosting in `klang-plugin-host`, `DspEffectParams::External` preset/profile state serialization, and RT-safe `ExternalPluginBridge` behind `klang_dsp::AudioEffect`.
