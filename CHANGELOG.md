# Changelog

All notable changes to Klang are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.3.4] - 2026-12-30

### Added
- **Interface scaling (`klang-config`, `klang-ui`, `klang-gui`):** added whole-window UI zoom (`75%` to `200%`, default `100%`) layered on top of display DPI using CPUI's native zoom, with Settings -> Appearance controls (preset dropdown, `-`/`+` stepper, Reset), keyboard shortcuts (`Ctrl+=` / `Ctrl++`, `Ctrl+-`, `Ctrl+0`), `--ui-scale <FACTOR>` CLI override, `ui_scale` persistence in `gui.toml`, and unzoomed window geometry preservation.

### Changed
- **Tooling & dependencies:** migrated developer tasks from `justfile` to `malm.luau`, and updated Rust dependencies (including `zvariant 5.15.2` and `zbus 5.19.2` for `RUSTSEC-2026-0741`).

### Fixed
- **Device FX boot/hotplug attach and channel resize (`klang-pw`, `klang-engine`):** track `audio.channels` on `PwNode`, wait for expected client-side ports before attaching Device FX instead of permanently poisoning `failed_device_inserts`, and re-attach at the full channel count if late ports arrive after an unknown-channel attach (#132).
- **Stream retargeting after Device FX `move_traffic` (`klang-pw`):** clear legacy `target.node` metadata and drop stale `klangd`-owned links pinning a stream to another node in `set_live_target_object` so WirePlumber can re-link streams moved off a Device FX insert (#133).
- **Source Device FX volume/mute mirroring (`klang-pw`):** enable `SetVolumeMirror` and `ClearVolumeMirror` for `VirtualNodeKind::Source` Device FX inserts so `wpctl` controls on `@DEFAULT_AUDIO_SOURCE@` stay in sync with the underlying hardware microphone (#134).
- **ALSA hardware route mute after WirePlumber restart (`klang-pw`):** re-enumerate `ParamType::Route` on any `active_profile_index` change (including `None -> Some(idx)`) and when a bound node reports `device.routes > 0` for a route not yet cached (#135).
- **App routing persistence, manual overrides, and Channel Picker rules (`klang-protocol`, `klang-engine`, `klang-pw`, `klang-ui`, `klang-gui`):**
  - Made `AssignAppParams::remember` optional (defaulting to `global.remember_app_routes`), wired `klang-gui` drag-and-drop to follow it, and passed stable hardware `node.name` targets on device card drops (#136).
  - Tracked per-stream `manual_stream_overrides` in `EngineState` so `apply_routing_rules` skips manual `remember: false` moves until the stream ends, a matching rule changes, or a new profile loads (#137).
  - Updated `op_add_rule` and `op_assign_app` to replace matching rules in place and promote newer rules over earlier broader rules, fell back to `stream.name` for `AppName` matching, and re-applied routing rules in `op_remove_rule` (#138).

## [0.3.2] - 2026-12-20

### Fixed
- **PipeWire device route sync (`klang-pw`):** re-enumerate `ParamType::Route` after clearing cached `active_routes` on a profile switch so `resolve_node_route` does not stay stuck returning `None` when a `Route` update arrives before `Profile` on reconnect.

## [0.3.1] - 2026-12-19

### Added
- **Start hidden in tray (`klang-gui`):** added `--hidden` to launch `klang-gui` directly into the system tray via `cpui::run_in_background`, falling back to opening the main window when no tray host is available and ignoring `--hidden` re-launches on an already-running instance.

### Changed
- **Folded `klang-desktop` into `klang` CLI (`klang`, `assets/systemd`, `flake.nix`, `justfile`):**
  - Replaced the standalone `klang-desktop` binary with `klang profile hold <profile> -- <command...>` (propagating child exit codes) and `klang profile watch [--config-dir <dir>]` (reading `rules.toml`, using `rule:<name>` lease owners, and preserving held leases across reconnects).
  - Replaced `klang-desktop.service` with `klang-profile-watch.service` and added automatic migration cleanup in `just install` / `uninstall`.
- **Tooling:** migrated developer and install recipes from `Makefile` to `justfile`.

## [0.3.0] - 2026-12-19

### Added
- **MIDI templates & interactive board layout editor (`klang-control`, `klang-ui`, `klang-gui`):** added built-in controller surface templates and an interactive board layout editor for configuring hardware faders, knobs, buttons, and layers directly in the MIDI view.
- **Shared built-in DSP descriptor catalog (`klang-dsp::builtin`):** unified built-in effect metadata and parameter descriptors as a single source of truth shared across `klang-effects`, `klang-ui`, and `klang-control`.

### Changed
- **Lock-free isolated DSP audio pipeline (`klang-plugin-host`):** moved isolated plugin audio IPC off the PipeWire RT callback onto a dedicated IPC thread backed by lock-free `rtrb` rings and preallocated scratch buffers, with bounded underrun tracking (`output_skip_frames`) and dynamic `prepare` block-size support.
- **Security, IPC & subprocess hardening (`klangd`, `klang-config`, `klang-client`, `klang-plugin-host`):**
  - Hardened `control.sock` with peer UID verification, `0700` runtime directories, stale-socket owner/inode checks, connection caps, idle/write timeouts, and bounded blocking pools.
  - Hardened the `services.*` broker (bounded fields/services/pending calls, blocked `Internal` source spoofing and reserved topics), subprocess env allowlisting and process-group reaping (`kill -- -<pgid>` with inherited `PATH` fallback for NixOS), `O_NONBLOCK` bounded file reads, and fail-closed isolation startup.
- **Tooling & dependencies:** upgraded `cpui` / `cpui-desktop` / `cpui-test` to `0.4.0` (Wayland `xdg_activation_v1` single-instance window raising via `focus_window_with_token`, live `track_pointer` hover on EQ, patchbay, and MIDI canvases, `IconName::Plug` / `PanelBottomCollapsed`, `description_list` in Settings, `switch_thumb_off` theme token, larger slider/switch hit targets, plus partial-redraw and idle-buffer RSS wins), removed `justfile` in favor of `Makefile`, kept hicolor icon PNGs in Nix `cleanSourceWith`, and updated `mlua` (0.12), `rtrb` (0.4), `toml` (1.2), and `base64` (0.23).

### Fixed
- **PipeWire & WirePlumber volume consistency across reboots (`klang-pw`, `klang-engine`):**
  - Set `state.restore-props = false` and `state.restore-target = false` on Klang-managed virtual nodes so WirePlumber stops overwriting virtual sinks and Device FX inserts with stale `stream-properties`.
  - Guarded `set_volume_mirror` against pre-mirror `0.0 dB` `enum_params` replies clobbering hardware sink volumes on boot/hotplug, and ignored late PipeWire volume echoes while emitting mixer events.
- **MIDI fader responsiveness & range (`klang-control`, `klang-dsp`, `klang-ui`):** exempted CC `0` and `127` endpoints from `idle_deadband`, mapped fader bottom to `-120 dB` (`Decibels::MIN_FLOOR`, outputting exact `0.0` silence in `DspNodeProcessor`), defaulted new Gain faders and the `sz-minicontrol` preset to `immediate` takeover and `max_gain_db` (`+12 dB`), and synced surface device changes across sibling bindings on MIDI learn.
- **Engine, DSP, CLI & GUI correctness:** fixed `ParametricEq` gain-ceiling enforcement and live clamping (including integer `preamp_db` in `devices.toml`), lease history/undo/redo invariants, transactional `Replace` imports, virtual link restoration on recreated nodes and patchbay undo, multichannel/mono effect handling and `fast_math` hot paths, `TelemetryHub` FFT tap synchronization, `klang batch -` bounded stdin reading, `klang-desktop --hold` heartbeat clamping, and `klang-gui` snapshot revision/refresh ordering.

## [0.2.2] - 2026-12-13

### Changed
- **Global allocator (`klang-alloc`):** wired `mimalloc` with pre-main `.init_array` low-RSS defaults (`arena_eager_commit = 0`, `purge_delay = 0`) into `klangd`, `klang-gui`, `klang-control`, and `klang-desktop`, cutting steady-state private heap (`RssAnon`) roughly in half with zero env vars.
- **Dependencies & runtime diet:** replaced `tracing-subscriber` `EnvFilter` (`regex-automata`) with `Targets` across all four daemons, dropped unused `cpui` `jpeg`/`webp` features and `klang-gui`'s Tokio `fs` blocking pool, capped `klangd` blocking threads, and dispatched `--dsp-worker` before building Tokio.

### Fixed
- **GUI idle CPU & framebuffer RSS (`klang-gui`, `klang-ui`):** gated 60 Hz `telemetry.sock` streaming by active view and window visibility (disconnecting in tray and on static tabs), skipped waking CPUI when meters (`-60 dB`) and EQ FFT (`-90 dB`) are unchanged so `cpui-render` can release its idle framebuffer, and removed redundant per-frame `Graph::build` and tray/group/MIDI/plugin allocations.
- **Daemon & client memory/CPU (`klangd`, `klang-pw`, `klang-engine`, `klang-plugin-host`, `klang-client`, `klang-control`, `klang-desktop`):**
  - Shrunk `LiveFilter` scratch buffers from `256 KiB` to `16 KiB` (stereo), made `SpectrumAnalyzer` + FFT scratch lazy (freed on `release_fft`), and spawned CLAP/LV2 host threads lazily (replacing the 200 Hz idle LV2 poll with a `Condvar`).
  - Fixed `KlangClient` drop leak (`writer.shutdown().await`), shrank 4 MiB socket line buffers after bursts, made `klangd` event subscriptions lazy, shared `HistoryStack` snapshots via `Arc`, moved `GraphSnapshot` by value into `fold_inserts`, skipped `klang-control`'s second client when OSC is disabled, gated `klang-control` idle timers, cached built-in MIDI templates, and drained burst events in `klang-desktop`.

## [0.2.1] - 2026-12-13

### Added
- **On-demand performance metrics (`system.metrics`):** `klangd` now exposes `system.metrics` (`SystemMetrics`, `ProcessMetrics`, `ProcessKind`) reporting audio latency, sample rate, quantum, DSP CPU %, xruns, and per-process RSS (`VmRSS` from `/proc/<pid>/status`) for `klangd`, registered services, supervised plugins, and connected clients via `SO_PEERCRED` with zero background polling.
- **Settings Performance card (`klang-gui`, `klang-ui`):** added a live **PERFORMANCE** card in Settings showing audio latency and per-process memory usage, polled every 2 s only while Settings is visible.

### Fixed
- **Patchbay toolbar overflow (`klang-ui`):** clipped the 40 px patchbay toolbar and truncated the hint and counts labels (with a hover tooltip for the full hint) so narrow viewports no longer wrap text into the patchbay canvas.

## [0.2.0] - 2026-12-12

### Added
- **Inline PipeWire DSP & Telemetry (`klang-dsp`, `klang-effects`, `klang-pw`, `klangd`):**
  - Real-time `pw_filter` inserts running lock-free DSP chains directly in PipeWire audio callbacks, supporting up to 8 channels, in-place parameter updates, sample-rate propagation, post-DSP fader/pan/solo/mono, and per-send `gain_db` via RT trim nodes.
  - Built-in effects suite: Parametric EQ (with split L/R bands and AutoEQ `.txt` import/export), RNNoise Noise Suppression, Noise Gate / Expander, Compressor, Brickwall Limiter, De-Esser, Convolver, Multiband Compressor, Loudness, BS2B Crossfeed, Stereo Tools, LR4 2-way Crossover, Sidechain Ducker (backed by a wait-free sidechain envelope bus), Test Signal Generator, and A/B chain comparison.
  - **Device FX:** inline DSP chains on hardware sinks and sources, plus passive input-only telemetry taps for hardware devices.
  - **Telemetry server (`telemetry.sock`):** binary 60 Hz stereo Peak/RMS metering and on-demand off-RT FFT spectrum streaming.
- **Native CLAP & LV2 Plugin Hosting (`klang-plugin-host`):**
  - Discovery, parameter inspection (`dsp.plugins.list`, `dsp.plugins.params`), and real-time hosting for native CLAP (`clack-host`) and LV2 (`livi`) plugins inside `pw_filter` chains.
  - Optional out-of-process crash isolation (`--isolate-plugins` / `isolate_plugins = true`) running third-party plugins in isolated worker subprocesses over private sockets.
- **Desktop GUI (`klang-gui`, `klang-ui` on `cpui 0.3`):**
  - Console/Mixer view with virtual strips, Devices rack, inline channel rename, and a floating channel app/rule picker (`FloatingPanel`) backed by an XDG `.desktop` app scanner.
  - PipeWire Patchbay with map-style panning, Ctrl+scroll zoom around the pointer, collapsible node groups in floating panels, foldable inline effect chains, and a docked or floating Effects drawer with live FFT EQ and transfer-curve editors.
  - System tray integration (`cpui-desktop`) with single-instance focus forwarding, close-to-tray, and persisted window geometry and layout preferences.
  - Declarative TOML theme system (`klang-dark`, `slate-dark`, `slate-light`, plus hot-reloading user/system themes in `themes/`).
  - MIDI view (controller surfaces, guided onboarding, live MIDI Learn), Plugins library view, Settings backup/restore, EasyEffects migration (including v8+ data dirs), inline auto-routing rule editor, and Engine status/restart controls.
  - `dev.klang.Klang` hicolor app icons, desktop entry, and `make install` / `make uninstall`.
- **External Control & Session Daemons (`klang-control`, `klang-desktop`):**
  - Dynamic `services.*` RPC proxy broker in `klangd` with TTL leases and capability propagation.
  - `klang-control`: external ALSA MIDI sequencer daemon (serving `midi.*` over `control.sock`), controller surface definitions and onboarding, `dsp_param` bindings, soft-takeover pickup, OSC 1.0 UDP, and `--trigger` hotkey bindings.
  - `klang-desktop`: external desktop session daemon for active-app profile rules and `--hold` command wrappers over `profile.leases.*`.
- **Engine & Daemon Features:**
  - `system.info` and state-preserving `system.restart` (`resume.toml` hand-over, systemd exit `75` with `RestartMode=direct`, or unsupervised in-place `exec`), plus `klang engine info` and `klang engine restart`.
  - Per-device hardware bindings, aliases, fallbacks (`devices.toml`), and hardware card profile discovery (`devices.profiles.*`).
  - Persistent patchbay connect/block rules (`route.patchbay.*`), whole-chain DSP presets (`dsp.chains.*`), `system.set_clock`, `default_sink`/`default_source` in `system.snapshot`, and PipeWire Device Route volume/mute handling.
  - Out-of-process integration plugin supervisor (`plugin.toml`, `plugins.*`) and sandboxed embedded Luau automation scripts (`mlua`, `scripts.*`, generated `klang.d.luau`).
- **Release Packaging:**
  - Tag-triggered release tarballs now include all five binaries (`klangd`, `klang`, `klang-gui`, `klang-control`, `klang-desktop`), systemd user units, desktop entry, and hicolor icons.

### Changed
- Removed `release-plz` in favor of tag-triggered releases via `.github/workflows/release.yml`.

## [0.1.0] - 2026-12-08

### Added
- **PipeWire-native backend (`klang-pw`):** live `pipewire-rs` backend on a dedicated MainLoop thread, hardware discovery and hotplug, Klang-managed virtual sinks/sources (`klang.managed`, `node.passive`), WirePlumber-safe `target.object` app routing, declarative link reconciliation, node volume/mute, default sink/source selection, and deterministic `MockPipeWire` for headless CI.
- **Authoritative daemon engine (`klang-engine`):** revisioned state, optimistic concurrency (`expected_revision`), unified undo/redo timeline with 300 ms coalescing, atomic `history.batch` rollback, safety gain ceiling, AutoEQ & DSP preset storage, and persistent auto-routing rule evaluation.
- **Headless daemon (`klangd`):** Tokio Unix-domain socket server on `$XDG_RUNTIME_DIR/klang/control.sock` (NDJSON JSON-RPC 2.0 + `events.subscribe` push deltas), dedicated engine actor thread, peer UID verification, `--socket`, `--config-dir`, `--profile`, and `--mock` flags, periodic live stream reconciliation, graceful `SIGTERM`/`SIGINT` cleanup, and `systemd --user` unit (`assets/systemd/klangd.service`).
- **CLI client (`klang`):** `status`, `nodes`, `virtual` (`create`/`update`/`delete`/`list`), `link`/`unlink`, `default`, `route`, `rules`, `gain`, `mute`, `solo`, `mono`, `profile` (`list`/`load`/`save`/`delete`), `undo`/`redo`/`history`, `batch`, `watch`, and `schema`, with human-readable and `--json` output, `--source` / `KLANG_SOURCE` undo attribution, and `klang --skill` built-in agent manual.
- **Protocol & client SDK (`klang-protocol`, `klang-client`):** versioned NDJSON JSON-RPC 2.0 wire types, binary telemetry frame codec, generated OpenRPC specification (`docs/api/openrpc.json`) and Markdown API reference (`docs/api/reference.md`), and async Tokio UDS client SDK.
- **Configuration persistence (`klang-config`):** atomic temp-file + `sync_all` + rename TOML persistence for global config, profiles, and presets, `/etc/klang` read fallback, path-traversal guards, and read-only Nix store symlink protection.
- **DSP foundation (`klang-dsp`, `klang-effects`):** real-time-safe `AudioEffect` trait, `AudioBuffer`, `DspChain`, `EffectRegistry`, and reference `GainEffect`.
- **Nix flake (`flake.nix`):** Crane-cached `klangd` and `klang` packages, `devShell`, overlays, and declarative `nixosModules.klangd` + `homeManagerModules.klangd` with `settings` (`config.toml`), `profiles.<name>` (`profiles/<name>.toml`), and module evaluation checks in `nix flake check`.
- **Documentation & tooling:** `docs/architecture.md`, `docs/protocol.md`, `docs/roadmap.md`, `docs/plugins.md`, `docs/design.md`, `xtask` (`check`, `deps`, `schema`, `commit-msg`), GitHub Actions CI, and tag-triggered Linux `x86_64`/`aarch64` release builds.

[Unreleased]: https://github.com/flyewic/klang/compare/v0.3.4...HEAD
[0.3.4]: https://github.com/flyewic/klang/compare/v0.3.2...v0.3.4
[0.3.2]: https://github.com/flyewic/klang/compare/v0.3.1...v0.3.2
[0.3.1]: https://github.com/flyewic/klang/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/flyewic/klang/compare/v0.2.2...v0.3.0
[0.2.2]: https://github.com/flyewic/klang/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/flyewic/klang/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/flyewic/klang/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/flyewic/klang/releases/tag/v0.1.0
