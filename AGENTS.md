# Klang — Agent Guide

Read this file first before making any changes.

## Project Summary

Klang is a daemon-first Linux PipeWire audio router, virtual device manager, and real-time DSP platform written in Rust:

- **`klangd`** (`apps/klangd`) — central headless daemon owning PipeWire virtual sinks/sources, inline `pw_filter` DSP, authoritative state, unified undo/redo, and the Unix socket API (`control.sock` + `telemetry.sock`).
- **`klang`** (`apps/klang`) — CLI (`--json`, `--skill` agent manual; thin client over `klang-client`).
- **`klang-gui`** (`apps/klang-gui`) — thin CPUI desktop client over `klang-client` + `klang-ui`.
- **`klang-control`** (`apps/klang-control`): optional external MIDI/OSC/hotkey client daemon (serves `midi.*` over `klangd`'s `services.*` RPC broker).
- **`klang-desktop`** (`apps/klang-desktop`): optional external Tier 1 desktop session daemon (active-app profile rules & `--hold` command wrapper over `profile.leases.*`).

## Required Reading

- [Architecture](docs/architecture.md) — crate map, PipeWire inline DSP, WirePlumber coexistence, state & undo
- [Socket Protocol](docs/protocol.md) — NDJSON JSON-RPC 2.0 `control.sock` + binary `telemetry.sock`
- [Rust Conventions](.agents/rust-conventions.md) — workspace-specific Rust 2024 rules
- [Doc Sync Rules](.agents/doc-sync.md): change-to-doc checklist for keeping docs aligned with code
- [Git & Release Workflow](.agents/git-workflow.md) — branching, commits, PRs, versioning

## Skills

Load these when the task touches their area (each `SKILL.md` says when):

- [Testing Conventions](.agents/skills/testing-conventions/SKILL.md): deterministic headless tests, wait-for-condition instead of sleeps, fork/fd races, `cpui-test` GUI tests, debugging flakes
- [Security Conventions](.agents/skills/security-conventions/SKILL.md): socket and runtime-dir hardening, untrusted input limits, atomic and read-only config, subprocess isolation, `unsafe`/FFI, supply chain

## Non-Negotiable Rules

1. **Respect crate layering** (enforced by `cargo xtask deps`):
   - `Core` (`klang-alloc`, `klang-protocol`, `klang-dsp`, `klang-pw`, `klang-config`) never depend on each other or upper layers.
   - `Client` (`klang-client`) depends only on `klang-protocol`.
   - `Effects` (`klang-effects`, `klang-plugin-host`) depend only on `klang-dsp` (all built-in effects and external plugin hosts implement `klang_dsp::AudioEffect` / `ExternalPluginHost`).
   - `Engine` (`klang-engine`) depends only on `Core` and `Effects` crates and stays 100% headless (testable via `MockPipeWire`).
2. **Never push directly to `main`.** Work on a feature/fix branch and open a PR.
3. **Run `cargo xtask check` before every commit/PR.** Zero warnings (`clippy -D warnings`), formatting, layering, convention lints, schema sync, tests, and `cargo-shear` must all pass.
4. **Never break RT safety** inside PipeWire `process` callbacks (zero allocs, zero locks, zero syscalls, zero panics).
5. **Keep docs in sync:** Any behavior change to RPCs, capabilities, CLI flags, GUI workflows, crate boundaries, or Nix options must update the matching docs in the same PR (see [.agents/doc-sync.md](.agents/doc-sync.md)).
