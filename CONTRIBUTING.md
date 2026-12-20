# Contributing to Klang

Thanks for your interest in contributing to Klang! This guide covers setting up a development environment, understanding the architecture and coding standards, and submitting clean pull requests.

---

## Development Setup

### Option 1: Nix Flake (Recommended)

If you have [Nix](https://nixos.org/) with flakes enabled, everything you need is provided automatically:

```sh
nix develop
```

The dev shell includes the Rust toolchain, `pkg-config`, `clang` / `libclang` (for `pipewire-rs` bindgen), PipeWire development headers, ALSA/GUI system libraries, `just`, `cargo-nextest`, `cargo-deny`, and `cargo-shear`.

### Option 2: Non-Nix Linux

Install the Rust toolchain (via `rustup`, which automatically picks up `rust-toolchain.toml`) and your distro's native build dependencies:

- **Arch Linux:**
  ```sh
  sudo pacman -S pipewire clang pkgconf lilv alsa-lib libxkbcommon wayland
  ```
- **Fedora:**
  ```sh
  sudo dnf install pipewire-devel clang-devel pkg-config lilv-devel alsa-lib-devel libxkbcommon-devel wayland-devel
  ```
- **Debian / Ubuntu:**
  ```sh
  sudo apt install libpipewire-0.3-dev libclang-dev pkg-config liblilv-dev libasound2-dev libxkbcommon-dev libwayland-dev
  ```

Optional developer tools (`just`, `cargo-nextest`, `cargo-deny`, `cargo-shear`) can be installed via `cargo install` or `mise install`.

---

## Architecture & Layering Rules

Before writing code, read [docs/architecture.md](docs/architecture.md) and [docs/protocol.md](docs/protocol.md).

Klang enforces strict inward crate dependencies via `cargo xtask deps`:

1. **Core** (`klang-alloc`, `klang-protocol`, `klang-dsp`, `klang-pw`, `klang-config`): zero dependencies on each other or on upper layers.
2. **Client** (`klang-client`): depends only on `klang-protocol`.
3. **Effects** (`klang-effects`, `klang-plugin-host`): depend only on `klang-dsp`.
4. **Engine** (`klang-engine`): depends only on `Core` and `Effects` crates. Must remain 100% headless and testable via `MockPipeWire` without a running PipeWire daemon.
5. **Ui** (`klang-ui`): depends only on `klang-protocol`, `klang-dsp`, and `cpui`.
6. **Apps** (`apps/klangd`, `apps/klang`, `apps/klang-gui`, `apps/klang-control`): thin binary entrypoints wiring crates together.

### Real-Time Audio Rules (`klang-dsp` & `klang-pw`)

Inside PipeWire audio `process` callbacks:
- **No heap allocations** (`Vec::push`, `Box::new`, `String`, `format!`)
- **No blocking locks** (`Mutex`, `RwLock`)
- **No syscalls or logging**
- **No panics** (`unwrap`, `expect`, unchecked indexing)

Pass parameter updates and DSP chain swaps from the control thread via lock-free SPSC ring buffers or atomic snapshots with per-sample smoothing.

### Workspace Lints

- `clippy` runs with `-D warnings` (pedantic + strict panic/clone lints).
- Do not use `.unwrap()` or `.expect()` in library or binary code (allowed in unit tests).
- If an exemption is genuinely needed, use `#[expect(lint_name, reason = "...")]` on the narrowest possible item.

---

## Adding a New Feature / RPC Method

Because `klangd` is the single source of truth, new capabilities follow a predictable vertical slice:

1. **Protocol (`crates/klang-protocol`):** Define request/response structs, error variants, and update the schema/docs in [docs/protocol.md](docs/protocol.md).
2. **Engine (`crates/klang-engine`):** Implement the command handler, state transition, event notification, and **undo/redo inverse patch** (for any mutating command). Add headless tests using `MockPipeWire`.
3. **Client SDK (`crates/klang-client`):** Expose the typed method on `KlangClient`.
4. **CLI (`apps/klang`):** Add the CLI subcommand (supporting both human-readable and `--json` output) and update `klang --skill` if relevant.

---

## Running Checks & Tests

Run the full CI gate locally before opening a PR:

```sh
cargo xtask check   # or: malm run check
```

This runs `cargo xtask check`:
- `cargo fmt --all -- --check`
- `cargo xtask deps` (crate layering verification)
- `cargo xtask lint` (repo conventions and protocol/doc sync)
- `cargo xtask schema --check` (OpenRPC and API reference parity)
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo nextest run --workspace` (all unit & mock PipeWire integration tests)
- `cargo shear` (unused dependency check)

To check a test for flakiness (or prove a flake fix), rerun it under load:

```sh
cargo xtask stress -n 50 -p klangd serve_control_socket   # one crate, filtered
cargo xtask stress                                        # whole workspace, 20 runs
```

This uses `cargo nextest run --stress-count` when nextest is installed, and otherwise repeats `cargo test`. See [`.agents/skills/testing-conventions`](.agents/skills/testing-conventions/SKILL.md) for paused-time (`#[tokio::test(start_paused = true)]`) and property (`proptest`) tests.

---

## Commit & Pull Request Guidelines

- **Conventional Commits:** Use concise, scoped commit messages:
  - `feat(pw): add target.object metadata routing for WirePlumber coexistence`
  - `fix(dsp): smooth preamp gain changes to prevent zipper noise`
  - `docs(protocol): document history.batch transaction semantics`
- **Keep PRs focused:** One logical feature or bug fix per PR.
- **Test headless:** Every engine, protocol, DSP, and routing change should include unit/integration tests that pass without live audio hardware.
- **Update docs:** If you change the socket protocol or CLI flags, update the corresponding doc in `docs/`.
