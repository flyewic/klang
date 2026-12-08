# Klang

A daemon-first Linux audio router, PipeWire virtual device manager, and real-time DSP platform written in Rust.

## Overview

Klang is built around a single headless daemon (**`klangd`**) that owns your PipeWire virtual sinks/sources, inline real-time DSP filter nodes, app routing rules, profiles, and unified undo/redo timeline. Every interface talks to `klangd` over its documented Unix-domain socket API:

- **`klangd`** — headless `systemd --user` daemon managing PipeWire virtual sinks/sources, WirePlumber-safe app routing, inline `pw_filter` DSP chains (Parametric EQ + AutoEQ, Noise Suppression, Gate, Compressor, Limiter, De-Esser), and authoritative state.
- **`klang`** — fast CLI for scripts, Waybar, keybinds, and Stream Deck, plus **`klang mcp`**, a built-in Model Context Protocol (MCP) server for AI assistants with safety rails.
- **`klang-gui`** *(planned for M5)* — native CPU-rendered desktop console (CPUI) acting as a thin client over `klangd`.
- **`klang-control`** *(planned for M6)* — optional external client daemon for MIDI, OSC, and hardware control surfaces.

## Quick Start (Development)

### With Nix (Recommended)

```sh
nix develop
```

This drops you into a reproducible shell with the pinned Rust toolchain, `pipewire`, `libclang`, `pkg-config`, `just`, `cargo-nextest`, `cargo-deny`, and all native build libraries.

### NixOS / Home Manager

Add Klang to your flake inputs:

```nix
{
  inputs.klang.url = "github:flyewic/klang";
}
```

Then enable `services.klangd.enable = true;` via `klang.homeManagerModules.default` (user service) or `klang.nixosModules.default` (system-wide package + user unit).

## Documentation

- [Architecture](docs/architecture.md) — daemon-centric design, PipeWire inline DSP, WirePlumber coexistence, crate layering
- [Socket Protocol](docs/protocol.md) — NDJSON JSON-RPC 2.0 `control.sock` + binary `telemetry.sock` specification
- [MCP Server](docs/mcp.md) — `klang mcp` tools, resources, and safety rails
- [Plugin Architecture](docs/plugins.md): out-of-process integrations, Luau/LuaJIT scripting, and CLAP/LV2 DSP hosting
- [Roadmap](docs/roadmap.md) — milestones (M0–M7)
- [GUI Design Notes](docs/design.md) — thin-client contract & parked CPUI desktop design notes
- [Contributing](CONTRIBUTING.md) — dev setup, architecture rules, testing, and PR guidelines

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
