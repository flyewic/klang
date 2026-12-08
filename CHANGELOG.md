# Changelog

All notable changes to Klang are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.0] - 2026-12-08

### Added
- **PipeWire-native backend (`klang-pw`):** live `pipewire-rs` backend on a dedicated MainLoop thread, hardware discovery and hotplug, Klang-managed virtual sinks/sources (`klang.managed`, `node.passive`), WirePlumber-safe `target.object` app routing, declarative link reconciliation, node volume/mute, default sink/source selection, and deterministic `MockPipeWire` for headless CI.
- **Authoritative daemon engine (`klang-engine`):** revisioned state, optimistic concurrency (`expected_revision`), unified undo/redo timeline with 300 ms coalescing, atomic `history.batch` rollback, safety gain ceiling, AutoEQ & DSP preset storage, and persistent auto-routing rule evaluation.
- **Headless daemon (`klangd`):** Tokio Unix-domain socket server on `$XDG_RUNTIME_DIR/klang/control.sock` (NDJSON JSON-RPC 2.0 + `events.subscribe` push deltas), dedicated engine actor thread, peer UID verification, `--socket`, `--config-dir`, `--profile`, and `--mock` flags, periodic live stream reconciliation, graceful `SIGTERM`/`SIGINT` cleanup, and `systemd --user` unit (`assets/systemd/klangd.service`).
- **CLI client (`klang`):** `status`, `nodes`, `virtual` (`create`/`update`/`delete`/`list`), `link`/`unlink`, `default`, `route`, `rules`, `gain`, `mute`, `solo`, `mono`, `profile` (`list`/`load`/`save`/`delete`), `undo`/`redo`/`history`, `batch`, `watch`, and `schema`, with human-readable and `--json` output, `--source` / `KLANG_SOURCE` undo attribution, and `klang --skill` built-in agent manual.
- **Protocol & client SDK (`klang-protocol`, `klang-client`):** versioned NDJSON JSON-RPC 2.0 wire types, binary telemetry frame codec, generated OpenRPC specification (`docs/api/openrpc.json`) and Markdown API reference (`docs/api/reference.md`), and async Tokio UDS client SDK.
- **Configuration persistence (`klang-config`):** atomic temp-file + `sync_all` + rename TOML persistence for global config, profiles, and presets, `/etc/klang` read fallback, path-traversal guards, and read-only Nix store symlink protection.
- **DSP foundation (`klang-dsp`, `klang-effects`):** real-time-safe `AudioEffect` trait, `AudioBuffer`, `DspChain`, `EffectRegistry`, and reference `GainEffect` (inline `pw_filter` execution ships in `0.2.0`).
- **Nix flake (`flake.nix`):** Crane-cached `klangd` and `klang` packages, `devShell`, overlays, and declarative `nixosModules.klangd` + `homeManagerModules.klangd` with `settings` (`config.toml`), `profiles.<name>` (`profiles/<name>.toml`), and module evaluation checks in `nix flake check`.
- **Documentation & tooling:** `docs/architecture.md`, `docs/protocol.md`, `docs/roadmap.md`, `docs/plugins.md`, `docs/design.md`, `xtask` (`check`, `deps`, `schema`, `commit-msg`), GitHub Actions CI, and tag-triggered Linux `x86_64`/`aarch64` release builds.

[Unreleased]: https://github.com/flyewic/klang/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/flyewic/klang/releases/tag/v0.1.0
