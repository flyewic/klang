# Klang

A daemon-first Linux audio router, PipeWire virtual device manager, and real-time DSP platform written in Rust.

## Overview

Klang is built around a single headless daemon (**`klangd`**) that owns your PipeWire virtual sinks/sources, inline real-time DSP filter nodes, app routing rules, profiles, and unified undo/redo timeline. Every interface talks to `klangd` over its documented Unix-domain socket API:

- **`klangd`** (`apps/klangd`): headless `systemd --user` daemon managing PipeWire virtual sinks/sources, WirePlumber-safe app routing, inline `pw_filter` DSP chains (Parametric EQ + AutoEQ, Noise Suppression, Gate, Compressor, Limiter, De-Esser, and native CLAP/LV2 plugins), dynamic `services.*` RPC proxying, and authoritative state.
- **`klang`** (`apps/klang`): fast CLI for scripts, Waybar, keybinds, Stream Deck, and AI coding agents (`--json`, `--skill`).
- **`klang-gui`** (`apps/klang-gui`): native CPU-rendered desktop console (CPUI) acting as a thin client over `klangd`.
- **`klang-control`** (`apps/klang-control`): optional external client daemon for ALSA MIDI (serving `midi.*` over `klangd`'s RPC broker via `services.register`), OSC 1.0 UDP, and hotkey triggers (`--trigger`).
- **`klang-desktop`** (`apps/klang-desktop`): optional external desktop session daemon for active-app profile rules and `--hold` command wrappers over `profile.leases.*`.

## Quick Start (Development)

### With Nix (Recommended)

```sh
nix develop
```

This drops you into a reproducible shell with the pinned Rust toolchain, `pipewire`, `libclang`, `pkg-config`, `gnumake`, `cargo-nextest`, `cargo-deny`, and all native build libraries.

### NixOS / Home Manager

Add Klang to your flake inputs:

```nix
{
  inputs.klang.url = "github:flyewic/klang";
}
```

Then enable `services.klangd.enable = true;` via `klang.homeManagerModules.default` (user service) or `klang.nixosModules.default` (system-wide package + user unit).

## Documentation

- [Architecture](docs/architecture.md): daemon-centric design, PipeWire inline DSP, WirePlumber coexistence, crate layering
- [Socket Protocol](docs/protocol.md): NDJSON JSON-RPC 2.0 `control.sock` + binary `telemetry.sock` specification
- [API Reference](docs/api/reference.md): generated RPC method and type reference (OpenRPC 1.3 spec at [docs/api/openrpc.json](docs/api/openrpc.json))
- [Plugin Architecture](docs/plugins.md): out-of-process integrations, sandboxed Luau scripting, and CLAP/LV2 DSP hosting
- [Roadmap](docs/roadmap.md): milestones (M0-M6)
- [GUI Design Notes](docs/design.md): thin-client contract and CPUI desktop design notes
- [Contributing](CONTRIBUTING.md): dev setup, architecture rules, testing, and PR guidelines

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
