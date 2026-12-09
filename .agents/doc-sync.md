# Documentation Sync Rules

Update the matching docs in the same commit or PR whenever code behavior changes. Do not leave stale architecture claims, old capability flags, or outdated CLI/RPC examples for a follow-up.

## Change-to-Doc Checklist

| If you change... | Also update... |
|---|---|
| RPC methods, params, results, error codes, or doc comments in `klang-protocol` | Run `cargo xtask schema` (regenerates `docs/api/openrpc.json` and `docs/api/reference.md`), and update `docs/protocol.md` (and `crates/klang-client/src/rpc.rs` if adding a client method). |
| `system.hello` capabilities, reserved service namespaces, or `services.*` broker behavior | `docs/protocol.md` and `docs/architecture.md`. |
| Event topics (`EventTopic`) or `ClientSource` variants | `apps/klangd/assets/klang.d.luau`, `apps/klang/src/args.rs`, `docs/protocol.md`, `docs/plugins.md`, and `xtask/src/lint.rs`. |
| Built-in DSP effects (`DspEffectParams`), device FX, or CLAP/LV2 hosting | `docs/protocol.md`, `docs/plugins.md`, `docs/architecture.md`, `docs/roadmap.md`, and `crates/klang-engine/src/engine/dispatch.rs` (`dsp.presets.list`). |
| CLI subcommands, flags, or `--json` surface (`apps/klang`) | `apps/klang/src/skill.rs` (`klang --skill`), plus `docs/plugins.md` if plugin/script/DSP CLI commands changed. |
| Subsystem ownership or daemon boundaries (e.g. moving features between `klangd` and `klang-control`) | `docs/architecture.md`, `README.md`, `AGENTS.md`, `docs/roadmap.md`, and doc comments in `klang-protocol` / `klang-gui`. |
| GUI views, navigation, shortcuts, or workflows (`apps/klang-gui`, `crates/klang-ui`) | `docs/design.md`. |
| Workspace crates, layering rules, `unsafe` FFI exceptions, or native build deps | `xtask/src/deps.rs`, `xtask/src/lint.rs`, `docs/architecture.md`, `CONTRIBUTING.md`, `AGENTS.md`, and `.agents/rust-conventions.md`. |
| Nix packages, devShell tools, or NixOS / Home Manager options (`flake.nix`) | `README.md` and `CONTRIBUTING.md`. |

## When Removing or Migrating Behavior

1. Grep `docs/`, `README.md`, `AGENTS.md`, `CONTRIBUTING.md`, `.agents/`, `apps/klang/src/skill.rs`, and `crates/klang-protocol/src/` for the old mechanism, binary owner, or capability name, and update every hit.
2. Add the retired phrase to `STALE_DOC_PHRASES` in `xtask/src/lint.rs` if it is likely to be reintroduced accidentally.
3. Run `cargo xtask check` to verify `xtask lint` and `xtask schema --check` both pass.
