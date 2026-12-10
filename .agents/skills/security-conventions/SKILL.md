---
name: security-conventions
description: Security conventions for Klang, a local Linux daemon with Unix sockets, plugin subprocesses, native CLAP/LV2 FFI, and user-editable config. Use when touching sockets or runtime directories, spawning processes, loading plugins or scripts, parsing files or protocol input, writing config, adding unsafe/FFI code, or adding dependencies, and when reviewing such changes.
---

# Klang Security Conventions

Klang's threat model is **local**. `klangd` runs as the desktop user and exposes sockets that can
change audio routing, load native plugins, and run scripts. The things to defend against:

- **Other local users**, including through shared `/tmp`.
- **Untrusted files the user drops in:** themes, profiles, presets, EasyEffects imports,
  controller surfaces, plugin manifests.
- **Third-party native code** (CLAP/LV2) that may crash, hang, or misbehave.
- **Malformed input** from any socket client.

Network attackers are out of scope: Klang has no network listener. Don't add one without a
design review.

## 1. Sockets and runtime directories

- **Directory first, then file mode.** A socket's safety comes from its directory. Whoever can
  write the directory can unlink and replace the socket. Put sockets in `$XDG_RUNTIME_DIR/...`
  (per-user, `0700`). Fall back to `<tmp>/<name>-<uid>`, never a fixed shared name like
  `/tmp/klang`.
- **Create `0700`, verify existing.** A new directory is created with mode `0700`
  (`DirBuilder::mode`, which avoids a create-then-chmod window). An existing directory is used
  only if `symlink_metadata` says it's a real directory (not a symlink), owned by our uid, with
  `mode & 0o077 == 0`. Otherwise **refuse** with a clear error. Don't repair or trust it.
  References: `klangd` `prepare_socket_dir`/`verify_owned_directory`, and
  `klang-plugin-host` `ensure_private_dir` (#79).
- **Socket files `0600`**, set right after `bind`. Unlink on shutdown (RAII guard) and after a
  one-shot peer connects (isolated workers).
- **Peer credentials.** The telemetry server checks `peer_cred().uid() == daemon_uid`, and
  `klang-client` refuses a socket owned by another uid. New socket endpoints do the same, both
  ways.
- **Stale-socket probe.** Before replacing an existing socket path, connect to it:
  - success means another instance is live: refuse.
  - `Refused`, `Reset`, or `Aborted` means it's stale: remove it.
  - anything else means it isn't safe to touch: fail.
  - a path that isn't a socket is never removed.
- Use explicit socket paths (`--socket`, `KLANG_CONTROL_SOCKET`) so tests and multiple instances
  never collide on defaults.

## 2. Untrusted input (protocol and files)

- **Bound everything before allocating:**
  - `MAX_LINE_BYTES` for NDJSON frames
  - `MAX_TELEMETRY_NODES` and `MAX_FFT_BINS` for telemetry
  - `MAX_IPC_STRING_BYTES` for worker IPC
  - semaphore-capped subscriber counts
  - service TTLs and timeouts with maximums

  A length prefix or count from the peer is never used to size a buffer until it has been
  checked against a limit.
- **Strict schemas.** Use `#[serde(deny_unknown_fields)]` on user-authored formats (theme files,
  protocol envelopes) so typos are errors, not silently ignored. Fill in defaults only when a
  missing field can't change meaning.
- **Parse, don't validate:** convert at the boundary into domain types (`NodeId`, `Decibels`,
  slugs) and clamp gains to their ceilings there. Internal code trusts types, not strings.
- **Names become paths:** any user- or client-supplied name that becomes a file name goes
  through `validate_slug` (or `is_theme_id`). No `..`, separators, or absolute paths. Build the
  path with `root.join(format!("{slug}.toml"))` only after validation.
- **Prove "never panics" with a property test:** every parser of untrusted input gets a
  proptest that feeds it arbitrary text (see the `testing-conventions` skill and
  `jsonrpc::prop_tests`, `theme_file::prop_tests`). Every path validator gets one asserting
  that accepted names stay under the root (`fs::prop_tests`).
- **Errors without crashes:** malformed input produces a typed error or a diagnostic (with
  file, line, and column for TOML). It never panics, and never takes down `klangd` or stops the
  GUI starting. `unwrap`/`expect` are denied outside tests for this reason.
- **Count, don't index:** no `[i]` or `&s[a..b]` on input-derived offsets. Use `.get()`. Count
  columns with `chars()`, not bytes.

## 3. Files and config

- **Atomic writes** (`write_toml_atomic`: temp file in the same directory, then `fsync` and
  `rename`). Never truncate in place.
- **Read-only is a valid state.** Nix/Home-Manager installs config as read-only symlinks into
  the store. Reading follows symlinks. Writing refuses read-only targets
  (`ensure_writable_target` → `ConfigError::ReadOnly`) and reports it, for example with a
  toast. Never chmod or replace a user's managed file.
- **Search order is explicit:** user directory over system directory (`/etc/klang`), user files
  never shadow built-in IDs, and `--config-dir` disables the system fallback. Precedence
  surprises are security bugs when a lower-trust location wins.

## 4. Subprocesses (plugins, scripts, workers)

- **Clear the environment, then allowlist** (`plugins.rs` `ALLOWED_ENV`). Pass capabilities
  (socket paths, IDs) explicitly through env or arguments. Never inherit secrets like tokens or
  `LD_PRELOAD`.
- `stdin` is null. Capture `stderr` into a **bounded** ring (`MAX_LOG_LINES`). Never buffer
  without a limit.
- Spawn into its own process group, give a grace period on stop, then kill the group, and
  always reap (`wait`) to avoid zombies.
- Every IPC read and write to a child has a timeout. A hung child faults its slot (dry audio,
  permanent bypass). It must never block the daemon or the RT thread.
- Remember the fork/exec fd window (see the `testing-conventions` skill): children briefly hold every
  fd in the process. Don't rely on "closed" meaning "nobody holds it" for a socket or pipe until
  you've seen EOF or a refused connection.

## 5. `unsafe` and FFI

- `unsafe_code = "forbid"` everywhere except `klang-pw` and `klang-plugin-host`, which use
  `deny` plus item-level `#[expect(unsafe_code, reason = "...")]`, each with a `// SAFETY:`
  comment stating the invariant (`.agents/rust-conventions.md` §1).
- At the FFI boundary (following ANSSI's Rust guide): use C-compatible types only, check every
  foreign pointer and length before use, treat values from plugins as untrusted (a `NaN`, a
  huge param count, a bad UTF-8 name), and never let a Rust panic unwind across `extern "C"`.
- Wrap raw bindings in a small safe API. The rest of the crate never touches raw pointers.
- Native plugins can be isolated out of process (`--isolate-plugins`). Prefer extending that
  path over adding in-process trust.

## 6. Real-time thread

The PipeWire `process` callback must not allocate, lock, make syscalls, log, or panic. That's a
security rule too: an attacker-controllable allocation or panic there is an audio-stack denial
of service. Control changes cross the boundary through lock-free queues or atomics only.

## 7. Dependencies and supply chain

- CI runs `cargo deny check` (`deny.toml`: advisories, yanked crates, a licence allowlist,
  sources). A new dependency must pass it. Don't add `ignore` entries without a written reason
  and an issue.
- `cargo-shear` (in `xtask check`) removes unused dependencies. Fewer crates means less
  surface.
- Prefer crates already in the workspace. Build scripts and proc-macros run code at build time,
  so they deserve the same scrutiny as runtime dependencies.

## Review checklist

- [ ] New socket or directory: private directory verified (owner, mode, not a symlink), `0600`
      socket, peer uid checked, stale probe follows the rules above.
- [ ] New input path: size limits, strict schema, slug-validated names, no panics, a test for
      the malformed case, and a proptest that arbitrary input never panics.
- [ ] New file write: atomic, respects read-only targets, reports failure without crashing.
- [ ] New subprocess: env cleared and allowlisted, bounded output, timeouts, reaped.
- [ ] New `unsafe`: allowed crate, `#[expect(.., reason)]`, `// SAFETY:` invariant, pointers and
      lengths checked, no unwinding across FFI.
- [ ] Nothing new on the RT thread allocates, locks, or logs.
- [ ] `cargo deny check` and `cargo xtask check` pass.

## References

- ANSSI, *Secure Rust Guidelines*: https://anssi-fr.github.io/rust-guide/ (FFI chapter and
  checklist)
- Rust Secure Code WG, *Rust Supply Chain Security*:
  https://rust-secure-code.github.io/rust-supply-chain-security/
- `cargo-deny`: https://github.com/EmbarkStudios/cargo-deny
