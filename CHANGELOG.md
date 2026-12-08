# Changelog

All notable changes to Klang are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Klang v2 daemon-first architecture documentation (`docs/architecture.md`, `docs/protocol.md`, `docs/mcp.md`, `docs/roadmap.md`, `docs/design.md`).
- Full Nix flake (`flake.nix`) with `devShell`, packages (`klangd`, `klang`, `klang-gui`), `checks`, `overlays`, and NixOS / Home Manager modules.
- Cargo workspace scaffolding, strict Rust 2024 lints, `xtask` (`check`, `deps`, `commit-msg`), `justfile`, `CONTRIBUTING.md`, `AGENTS.md`, and `.agents/` conventions.
- GitHub Actions CI (`ci.yml`), tag-triggered Linux `x86_64`/`aarch64` release pipeline (`release.yml`), Dependabot, and `systemd --user` unit (`assets/systemd/klangd.service`).
