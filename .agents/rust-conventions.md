# Klang Rust Conventions

Concise, project-specific conventions for Rust 2024 in this workspace. Everything below is either enforced by `Cargo.toml`/`clippy.toml` or expected in code review.

---

## 1. `unsafe` Policy

- Workspace default is `unsafe_code = "forbid"`.
- **Narrow FFI exceptions:** `crates/klang-alloc` (`mimalloc` option FFI and `.init_array` low-RSS tuning), `crates/klang-pw` (`src/live/filter.rs` for `pw_filter` DSP inserts), and `crates/klang-plugin-host` (native CLAP/LV2 FFI hosting) may use `unsafe_code = "deny"` with item-level `#[expect(unsafe_code, reason = "...")]` only where C FFI strictly requires it.
  - Because Cargo cannot override one inherited lint, those three crate manifests carry a copy of the workspace lint tables with `unsafe_code = "deny"`; `cargo xtask lint` fails if any copy drifts.
- Every `unsafe` block must have a `// SAFETY:` comment stating the exact invariant and why it holds. Zero `unsafe` anywhere else.

## 2. Async vs Sync Boundary

- **Core crates (`klang-alloc`, `klang-protocol`, `klang-dsp`, `klang-config`, `klang-pw`) are pure sync (`std` only, no Tokio).**
  - Keeps core crates fast to compile, runtime-agnostic, and trivial to test.
  - `klang-pw` runs its own dedicated PipeWire `MainLoop` thread and communicates via channels.
- **Tokio async lives only in `klangd` (socket server/engine loop) and `klang-client` (with an optional blocking/sync wrapper for simple CLI/scripts).**
- Never hold a `std::sync::Mutex` across an `.await` (`await_holding_lock = "deny"`).

## 3. Error Handling

- **Library crates (`crates/*`):** Typed error enums using `thiserror` (`Error` + `pub type Result<T> = std::result::Result<T, Error>`). Keep variants structured so `klangd` can map them cleanly to JSON-RPC error codes (`-32001`..`-32008`).
- **Binaries (`apps/*`) & `xtask`:** Use `anyhow::Result` with `.context(...)` at boundaries.
- **No panics in production code:** `unwrap_used`, `expect_used`, `panic`, `todo`, `unimplemented`, `dbg_macro` are denied by Clippy (allowed in `#[cfg(test)]` via `clippy.toml`).

## 4. Types & API Design

- **Newtypes for domain IDs and units:** Use `NodeId(u32)`, `PortId(u32)`, `LinkId(u32)`, `Revision(u64)`, `Decibels(f32)` instead of raw primitives so arguments cannot be swapped accidentally.
- **Parse, don't validate:** Validate config, protocol inputs, and gain ceilings at the boundary when constructing domain types; internal code should receive already-valid types.
- **No boolean soup:** Prefer explicit enums (`MuteState::Muted | Unmuted`, `NodeKind::Sink | Source`) over `bool` parameters (`fn_params_excessive_bools` with `max-fn-params-bools = 0`).
- **Lint suppressions:** Never use bare `#[allow(...)]`. Always use `#[expect(lint_name, reason = "...")]` on the smallest possible item.

## 5. Real-Time Audio Safety (`klang-dsp` & `klang-pw` RT callbacks)

Inside any PipeWire `process` callback:
- **Zero heap allocations** (pre-allocate scratch buffers on prepare/rebuild)
- **Zero blocking locks** (`Mutex`, `RwLock`)
- **Zero syscalls, I/O, or logging** (`tracing::*` is forbidden on the RT thread)
- **Zero panics** (no unchecked indexing; use `.get()` or zip iterators)
- Communicate control changes via lock-free SPSC ring buffers or atomic snapshots, with per-sample smoothing for gain/EQ parameters.

## 6. Testing

- **Colocated unit tests:** `#[cfg(test)] mod tests` in the same file for pure logic, DSP math, protocol framing, and config parsing.
- **Headless integration tests:** Test `klang-engine`, `klangd` RPCs, and undo/redo using `MockPipeWire` so CI runs 100% headless with zero audio hardware.
- **Roundtrip & property tests:** Protocol wire types (`klang-protocol`) must have JSON/binary roundtrip tests; DSP processors (`klang-dsp`) must test finiteness (no NaN/Inf), silence-in → silence-out, and parameter bounds.
