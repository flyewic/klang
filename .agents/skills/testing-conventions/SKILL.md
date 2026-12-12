---
name: testing-conventions
description: How to write and fix tests in the Klang workspace so they are deterministic, headless, and stable under full-suite load. Use when adding tests, touching code with tests, debugging a flaky or timing-dependent test, writing cpui-test GUI tests, or testing sockets, subprocesses, files, or the engine.
---

# Klang Testing Conventions

Klang's tests run headless (no PipeWire, no audio hardware, no display) and in parallel, on loaded
CI machines. A test that passes once on an idle laptop is not done. It must pass under
`cargo xtask check`, every time.

`.agents/rust-conventions.md` §6 sets the baseline: colocated unit tests, `MockPipeWire`
integration tests, and protocol/DSP roundtrip tests. This skill is the how-to.

## Where tests go

| What | Where | Harness |
|---|---|---|
| Pure logic, parsing, DSP math, framing | `#[cfg(test)] mod tests` in the same file | plain `#[test]` |
| Engine, routing, undo/redo, device bindings | `crates/klang-engine/src/tests/*.rs` | `KlangEngine` + `MockPipeWire::seeded_desktop()`; drive audio with `pump_mock_audio` |
| `klangd` RPCs and sockets | `apps/klangd/src/server/tests.rs`, `telemetry_server.rs` | real Unix sockets in a `tempfile::tempdir()`, `#[tokio::test]` |
| GUI views | `crates/klang-ui` | `cpui_test::Harness` (the `harness` helper in `src/tests.rs`); find widgets by role and name, click/drag/scroll/type as a user. Raw `cpui::Offscreen` + `Context::frame` only for what the harness lacks (transparent targets, injected-theme pixel counts) |
| GUI local I/O (themes, `gui.toml`) | `apps/klang-gui/src/local.rs` | `tempfile` config dir |
| Cross-process plugin isolation | `crates/klang-plugin-host/src/isolated/tests.rs` | re-exec the test binary as the worker (`current_exe()` + `--exact <helper>`) |

**Inline vs separate file:** keep unit tests inline in `#[cfg(test)] mod tests` by default. Extract
them to `#[cfg(test)] mod tests;` in a sibling `tests.rs` (using `<mod>/mod.rs` + `<mod>/tests.rs`,
since `clippy::self_named_module_files` is enabled) when:
- the file is a crate/module entrypoint (`lib.rs`, `mod.rs`), or
- the test block grows past ~250 lines or the file grows past ~1,000 lines.

Put multi-module integration suites in `src/tests/` (shared unit-test binary) or `tests/` (public
API only).

Never require a running `klangd`, PipeWire, an ALSA device, or a window. If you need one, mock
the boundary: `MockPipeWire`, `MockControl` (MIDI stories, #74), or a fake socket peer.

## Determinism rules

1. **Wait for a condition, never for a duration.** `sleep(30ms); assert!(x)` is a race. Poll the
   condition with a generous deadline and return as soon as it holds:
   ```rust
   for _ in 0..500 {               // ~5 s budget; passing runs return in milliseconds
       if sock.exists() { break; }
       tokio::time::sleep(Duration::from_millis(10)).await;
   }
   assert!(sock.exists(), "socket never appeared");
   ```
   Budgets under a second (`0..40` × 10 ms) have flaked here. Use about 5 s. A large budget
   only slows down a test that is already failing. Always assert after the loop, so a timeout
   fails with a clear message instead of a later `unwrap` on a missing resource.
2. **Don't depend on ordering you don't control.** If a server only enables something after it
   handles a request (for example the FFT tap after a telemetry subscription), keep producing
   input until the effect shows up. Don't produce it once and hope the server was ready
   (`telemetry_server.rs`: pump audio inside the frame loop).
3. **Production timeouts in tests need headroom.** Per-operation timeouts like the isolated
   host's `process_timeout` get 2 s in tests. Only the test *about* the timeout uses a short
   one, and its counterpart must be far longer: the `hang` worker sleeps 5 s against a 60 ms
   timeout.
4. **Use paused time for logic that is about time.** Debounce, TTL leases, request timeouts,
   and retry backoff in Tokio code: `#[tokio::test(start_paused = true)]` with
   `tokio::time::advance`, so a 5 s TTL costs no wall time and can't flake. Requirements:
   - The crate's `[dev-dependencies]` enable `tokio = { workspace = true, features =
     ["test-util"] }` (already done for `klangd` and `klang-client`).
   - The code under test reads **`tokio::time::Instant`**, not `std::time::Instant`. The two
     are identical in production, but only Tokio's follows the paused clock (see `broker.rs`).

   Examples: `broker::lease_tests` (heartbeats extend leases, silence expires them) and
   `klang-client` `send_request_times_out_when_outbound_queue_is_full`. "Sleep at least N"
   (`MIN_FFT_RECOMPUTE_INTERVAL + 2 ms`) is fine with real time, because sleeps never return
   early. Paused time can't cover real sockets or subprocesses; those follow rule 1.
5. **No shared global state.** Each test gets its own `tempfile::tempdir()` for config roots and
   sockets. Never write to `$XDG_CONFIG_HOME`, `$XDG_RUNTIME_DIR`, or `/etc`. Pass paths in
   instead (`ConfigStore::new(dir)`, `LocalStore::new(Some(dir))`, explicit socket paths).
   Don't `std::env::set_var` in tests: it's process-global and `unsafe` in Rust 2024. Add a
   `with_env` builder on the thing under test, as `IsolatedPluginHost` does.
6. **Deterministic inputs.** Seeded or fixed data, never `rand` without a seed. Fixed-size
   offscreen surfaces at scale 1.0 for pixel assertions.

## Processes, fds, and sockets

Tests in one binary share a process. Some of them spawn children (`klangd` plugin supervisor,
isolated DSP workers). Between `fork` and `exec`, a child holds a copy of **every** fd in the
process, including listeners another test just dropped. `CLOEXEC` closes them at `exec`, not
before. Consequences:

- A "stale" socket can briefly still accept a connection, then reset it. Code that probes
  sockets must treat `ConnectionReset`/`ConnectionAborted` like `ConnectionRefused`
  (`klangd` `ensure_socket_path_available`).
- A test that builds a stale socket must wait until it really refuses before relying on it
  (`wait_until_stale` in `apps/klangd/src/server/tests.rs`).
- EOF on a pipe or socket may arrive late while a sibling test is mid-spawn. Read with a
  deadline; don't assume the next read sees EOF.

nextest runs each test in its own process, which removes most cross-test fd sharing. Still
write tests that pass under plain `cargo test`: `xtask check` falls back to it when nextest is
missing.

## GUI tests

- Use `cpui_test::Harness`. It draws the first frame on creation, turns transitions off, and runs
  on its own clock: `advance(duration)` for tooltips, toasts and spinners, `settle()` for
  transitions. Never sleep in a GUI test.
- Find widgets with `get(role, name)`. It fails when there's none or more than one, which keeps a
  test from acting on the wrong widget. When a name repeats on purpose, filter `all(role)`.
- Drive input with `click`, `drag_at`, `scroll_at`, `hold_shift`, `key`, `type_text`. For input
  the harness has no method for (middle-button drags), set `h.ctx.input` and call `h.frame()`.
- Without the harness (transparent targets, raw pixel counts), render twice before asserting
  (`ctx.frame(..)` ×2). For animated views, step `ctx.input.time` on a fixed clock until
  `out.repaint` is false (`render_app` in `headless.rs`).
- Assert on **specific colours you injected**, not whole-image hashes. Example: install a
  theme with `background = "#203040"` and count exact ARGB pixels. Also assert that the stock
  render does *not* contain them, so the test can't pass by accident.
- Assert semantics through the AccessKit tree (`dump_tree`) for labels and roles. It's more
  robust than pixels.
- New views and states get a scene in `SCENES` so they're covered by
  `renders_all_registered_scenes_and_exports_png_and_tree`.

## What to cover

- **Boundaries get failure tests, not just happy paths:**
  - malformed TOML and JSON, with the diagnostic naming the file, line, and column
  - unknown fields
  - oversized frames (`MAX_LINE_BYTES`)
  - path traversal in names (`validate_slug`)
  - read-only and Nix-symlinked config files
  - dangling symlinks
  - wrong file owner or mode
- **Fallbacks:** whenever code degrades instead of failing (missing theme → default and a
  toast; crashed plugin → bypass), test both that it degrades and that it reports the problem.
- **Roundtrips:** anything serialized (protocol types, config, theme files, surfaces) has a
  parse → serialize → parse test. Built-in data shipped as files (themes) gets a test that it
  parses with no diagnostics.
- **DSP:** finite output (no NaN/Inf), silence in → silence out, parameter bounds, and no
  allocation in `process` (structure the code so this is obvious).
- **Property tests** (`proptest`, a workspace dev-dependency) for parsers, validators, and
  invariants with large input spaces: write the rule once ("for all inputs") instead of
  hand-picking cases, and let shrinking find the minimal failing input. Put them in a
  `#[cfg(test)] mod prop_tests` next to the unit tests. Existing ones to copy:
  - `klang-protocol` `jsonrpc::prop_tests`: peer lines never panic the decoder; requests
    roundtrip through one line.
  - `klang-config` `fs::prop_tests`: accepted slugs never escape the root; traversal is always
    refused.
  - `klang-ui` `theme_file::prop_tests`: colours roundtrip; arbitrary theme text never panics.

  Every new untrusted-input parser gets a "never panics on arbitrary input" property. Keep
  cases cheap (string strategies of roughly 200 characters or fewer): proptest runs 256 cases
  per test by default.

## Clippy in tests

`unwrap`/`expect`/`panic` are allowed in `#[cfg(test)]`. Everything else still applies:
- `shadow_unrelated`: give each step its own name (`bad_colour`, `typo`, `rootless`), not
  `let err` three times.
- `assert_is_empty`: write `assert_eq!(x, [])`.
- `clone_on_ref_ptr`: write `Arc::clone(&x)`.
- `unused_qualifications`: write `io::ErrorKind`, not `std::io::ErrorKind`, when `io` is
  imported.

## Debugging a flaky test

1. Reproduce under load with **`cargo xtask stress`**: `cargo xtask stress -n 50 -p <crate>
   <filter>` for one test, or `cargo xtask stress` for the whole workspace (20 runs). It uses
   `cargo nextest run --stress-count` when nextest is installed (each iteration runs the
   selection in parallel; `nix develop` provides it), and otherwise repeats `cargo test`,
   stopping at the first failing run. A test that passes alone 5 out of 5 times can still
   flake under full-suite load, so stress the whole crate or workspace too, not just the one
   test.
2. Read the *first* error. The panic you see is often a follow-on: "socket did not become
   reachable" came from a server task that had already died on a probe error.
3. Classify it: sleep-based wait, a tight budget, an ordering assumption, shared global state,
   or a process/fd inheritance race (see above).
4. Fix the cause in both the test and, if the race is real, the production code. Don't just
   raise a sleep.
5. Prove it: `cargo xtask stress` passes for the test and its crate, and `cargo xtask check`
   passes. Put the stress command and result in the PR.
