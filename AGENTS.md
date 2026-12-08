# Klang — Agent Guide

Read this file first before making any changes.

## Project Summary

Klang is a daemon-first Linux PipeWire audio router, virtual device manager, and real-time DSP platform written in Rust:

- **`klangd`** (`apps/klangd`) — central headless daemon owning PipeWire virtual sinks/sources, inline `pw_filter` DSP, authoritative state, unified undo/redo, and the Unix socket API (`control.sock` + `telemetry.sock`).
- **`klang`** (`apps/klang`) — CLI + `klang mcp` stdio server (thin client over `klang-client`).
- **`klang-gui`** *(parked until M5)* — thin CPUI desktop client.
- **`klang-control`** *(planned M6)* — optional external MIDI/OSC/hotkey client daemon.

## Required Reading

- [Architecture](docs/architecture.md) — crate map, PipeWire inline DSP, WirePlumber coexistence, state & undo
- [Socket Protocol](docs/protocol.md) — NDJSON JSON-RPC 2.0 `control.sock` + binary `telemetry.sock`
- [MCP Server](docs/mcp.md) — `klang mcp` tools, resources, and safety rails
- [Rust Conventions](.agents/rust-conventions.md) — workspace-specific Rust 2024 rules
- [Git & Release Workflow](.agents/git-workflow.md) — branching, commits, PRs, versioning

## Non-Negotiable Rules

1. **Respect crate layering** (enforced by `cargo xtask deps`):
   - `Core` (`klang-protocol`, `klang-dsp`, `klang-pw`, `klang-config`) never depend on each other or upper layers.
   - `Client` (`klang-client`) depends only on `klang-protocol`.
   - `Effects` (`klang-effects`) depends only on `klang-dsp` (all built-in effects implement `klang_dsp::AudioEffect`).
   - `Engine` (`klang-engine`) depends only on `Core` and `Effects` crates and stays 100% headless (testable via `MockPipeWire`).
2. **Never push directly to `main`.** Work on a feature/fix branch and open a PR.
3. **Run `cargo xtask check` before every commit/PR.** Zero warnings (`clippy -D warnings`), formatting, layering, tests, and `cargo-shear` must all pass.
4. **Never break RT safety** inside PipeWire `process` callbacks (zero allocs, zero locks, zero syscalls, zero panics).
5. **Keep docs in sync:** Any change to RPC methods, CLI flags, MCP tools, or Nix options must update the matching doc in `docs/`.
