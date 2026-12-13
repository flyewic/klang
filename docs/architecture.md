# Klang Architecture

Klang is a **daemon-first Linux audio routing, virtual device, and real-time DSP platform** built on PipeWire.

At the center is **`klangd`**: a single headless background daemon that owns PipeWire virtual sinks/sources, inline DSP filter nodes, routing state, profiles, and a unified undo/redo timeline. Every user-facing interface (CLI, desktop GUI, and optional hardware control bridges like MIDI/OSC) is a **thin client** talking to `klangd` over its public Unix-domain socket API.

---

## Core Design Principles

1. **`klangd` is the single source of truth.** All live audio state, PipeWire graph overlays, DSP parameters, profiles, and undo history live in `klangd`. Clients never hold diverging business logic.
2. **PipeWire-native first, mixer abstractions second.** The core domain models PipeWire sinks, sources, streams, ports, links, and inline DSP filter nodes directly. Voicemeeter-style strips and A/B buses are a clean, optional layer built on top—not a rigid constraint.
3. **Co-exist with WirePlumber, never replace it.** WirePlumber owns hardware discovery, ALSA/UCM card profiles, Bluetooth codecs, cameras, portals, and seat management. `klangd` owns Klang-managed virtual nodes, DSP chains, and user routing intent, cooperating via PipeWire's standard metadata API.
4. **One rock-solid public socket API.** CLI, GUI, shell scripts, AI coding agents (`klang --skill`), and external control surfaces all speak the same documented, versioned NDJSON JSON-RPC 2.0 protocol (plus an opt-in binary telemetry stream for 60 Hz meters/FFT).
5. **Strict real-time safety.** Audio callbacks run lock-free with zero heap allocations, zero syscalls, and zero blocking locks.

---

## Binaries & Workspace Map

```text
apps/
  klangd/            (App)    Headless systemd --user daemon (PipeWire loop, inline DSP, state, socket server)
  klang/             (App)    CLI (`--json`, `--skill` agent manual; thin client over klang-client)
  klang-gui/         (App)    Native CPUI desktop frontend (thin client over klang-client + klang-ui; klang-config for local themes and `gui.toml`)
  klang-control/     (App)    Optional external control-surface daemon (MIDI/OSC/hotkeys) talking over the socket
  klang-desktop/     (App)    Optional Tier 1 desktop session bridge (active-app rules & --hold wrapper over profile.leases.*)

crates/
  klang-alloc/       (Core)   Thin `mimalloc` global allocator wrapper with pre-main low-RSS defaults for long-running daemons
  klang-protocol/    (Core)   Wire types, JSON-RPC 2.0 NDJSON framing, binary telemetry frames, JSON Schema export
  klang-client/      (Client) Typed async/sync Unix socket client SDK used by CLI, GUI, and third-party Rust tools
  klang-dsp/         (Core)    RT-safe DSP interface (`AudioEffect`, `AudioBuffer`, `EffectDescriptor`, `DspChain`, metering/FFT)
  klang-effects/     (Effects) Built-in feature-gated effects implementing `klang_dsp::AudioEffect` + `EffectRegistry` (Gain, Parametric EQ + AutoEQ, Noise Suppression, Gate, Compressor, Limiter, De-Esser, Crossfeed, Stereo Tools, Signal Generator, Loudness, Multiband Compressor, Convolver, Sidechain Ducker, Crossover)
  klang-plugin-host/ (Effects) Native Tier 3 CLAP (`clack-host`) and LV2 (`livi`) real-time DSP plugin host implementing `klang_dsp::ExternalPluginHost`
  klang-pw/          (Core)   PipeWire backend (`pipewire-rs`): graph watcher, metadata routing, `pw_filter` inline nodes, deterministic mock backend
  klang-config/      (Core)   Human-editable TOML config/profiles/presets under `$XDG_CONFIG_HOME/klang/`, atomic writes
  klang-engine/      (Engine) Headless daemon core composing `pw`, `dsp`, `config`, `protocol`, authoritative state & undo/redo log
  klang-ui/          (Ui)     CPUI components & headless scene harness (used by `klang-gui`)

xtask/               (Tool)   Workspace checks: fmt, crate layering, clippy (-D warnings), nextest, schema verification
```

### Dependency Layering Rules

Enforced automatically by `cargo xtask deps`:

- **Core** (`klang-alloc`, `klang-protocol`, `klang-dsp`, `klang-pw`, `klang-config`) never depend on each other or on any upper layer.
- **Client** (`klang-client`) depends only on `klang-protocol`.
- **Effects** (`klang-effects`, `klang-plugin-host`) depend only on `klang-dsp` (enforces a clean, portable `AudioEffect` / `ExternalPluginHost` contract).
- **Engine** (`klang-engine`) depends only on `Core` and `Effects` crates (100% headless, testable without PipeWire via `MockPipeWire`).
- **Ui** (`klang-ui`) depends only on `Core` crates (`klang-protocol`, `klang-dsp`) + `cpui`.
- **App** crates wire one concrete binary together (`klangd` -> `klang-engine`; `klang` -> `klang-client`; `klang-gui` -> `klang-client` + `klang-ui` + `klang-config` (local theme files and `gui.toml` only); `klang-control` -> `klang-client` + `klang-config`).
- **Dynamic Service Broker (`services.*`):** `klangd` does not link hardware control libraries (such as ALSA MIDI). Instead, external services like `klang-control` connect to `control.sock`, claim a namespace via `services.register` (with a TTL lease and capability flags), and serve proxied RPCs (such as `midi.*`) over that same bidirectional socket. `klang-gui` and `klang` discover live capabilities via `system.hello`, `services.list`, and `EventTopic::Services`.

---

## PipeWire Integration & WirePlumber Coexistence

### Why Co-exist with WirePlumber (Instead of Replacing It)

WirePlumber manages far more than audio links: ALSA UCM card profiles, jack detection, Bluetooth A2DP/HFP codec switching, V4L2/`libcamera` webcams, `xdg-desktop-portal` screen sharing, Flatpak permission mediation, and `logind`/`seatd` device handoff. Every mainstream Linux distribution ships WirePlumber enabled by default. Replacing it would break Bluetooth, cameras, and portals for users and prevent adoption.

Instead, `klangd` **co-exists cleanly** with WirePlumber:

| Responsibility | Owner |
|---|---|
| Hardware discovery, ALSA/UCM profiles, jack sensing, Bluetooth, cameras, portals | **WirePlumber** |
| Klang virtual sinks & virtual sources (`klang.sink.*`, `klang.source.*`) | **`klangd`** |
| Inline real-time DSP processing nodes (`pw_filter`) | **`klangd`** |
| App-to-virtual-sink routing rules & declarative link reconciliation | **`klangd`** (via PipeWire metadata + links) |
| Hardware volume/mute/default sink selection | **`klangd`** delegates via standard PipeWire device/metadata APIs that WirePlumber honors |

### Preventing Routing Conflicts

1. **Explicit ownership tags:** Every Klang-created node sets `klang.managed = "true"` and a deterministic `node.name` (`klang.sink.<id>`, `klang.source.<id>`).
2. **Passive idle nodes:** Klang virtual nodes set `node.passive = "true"` so PipeWire suspends them when no audio is flowing, keeping idle CPU near 0%.
3. **Metadata-first app routing:** When routing an application stream to a Klang virtual sink, `klangd` sets PipeWire's `default` metadata key `target.object` on the stream node. WirePlumber natively respects `target.object` instead of fighting to re-link the stream back to the system default sink.
4. **Declarative reconciliation:** On daemon startup, profile switch, or hardware hotplug, `klangd` diffs desired state against the live PipeWire graph and reconciles missing nodes and links cleanly.

---

## Inline Real-Time DSP (`pw_filter`)

DSP runs **inline inside PipeWire's real-time graph** rather than in a detached buffer loop.

WirePlumber only routes to (and makes defaults of) adapter nodes with a negotiable format, which a bare `pw_filter` is not. So each Klang virtual node is two PipeWire nodes:

- a **`support.null-audio-sink` adapter** (`klang.sink.<id>` / `klang.source.<id>`): the device apps and WirePlumber see, with native volume and mute. Sinks set `monitor.channel-volumes = true` so their monitor ports carry that volume.
- a **hidden `pw_filter` DSP insert** (`<node.name>.dsp`): it has no `media.class`, so WirePlumber ignores it. It has one input and one output DSP port per channel, and its `PW_FILTER_FLAG_RT_PROCESS` callback runs the attached `DspNodeProcessor` in place.

`klang-pw` links the insert in by channel on the PipeWire thread, re-checking whenever a port registers so the wiring survives late or recreated ports:

```text
[App Stream] ─▶ [klang.sink.comms] ─monitor─▶ [klang.sink.comms.dsp (EQ + Comp + Meter)] ─▶ [Hardware Sink / Bus]
[Hardware Mic] ─▶ [klang.source.mic.dsp (Denoise + Gate + Limiter)] ─▶ [klang.source.mic] ─▶ [Discord / OBS]
```

The backend's graph snapshot **folds each insert into its virtual node**. A sink's outputs (or a source's inputs) are presented as the insert's ports, links to them are reported against the virtual node, and the internal hop is hidden. Clients and `klang-engine` therefore see one node, and linking to a presented port creates the PipeWire link on the insert. `MockPipeWire` runs the same processors directly on each virtual node.

### Device FX (inserts on hardware devices)

A hardware device's chain runs in a **device insert**: a hidden Klang virtual node (null-audio-sink adapter plus its `.dsp` filter), linked into the device by `klang-pw`:

```text
[Apps / Klang buses] ─▶ [klang.sink.fx.<device> ─▶ .dsp] ─▶ [Hardware sink]
[Hardware source] ─▶ [.dsp ─▶ klang.source.fx.<device>] ─▶ [Apps]
```

- **Attaching moves traffic onto the insert.** That covers the default sink or source, stream `target.object` overrides naming the device, and existing client links. The backend waits for the insert's ports first, because WirePlumber configures them asynchronously.
- **Removing moves traffic back.** It also happens on undo, when the last effect is removed, and on daemon shutdown.
- **The device keeps its identity.** A second fold in the backend snapshot presents the insert as the device itself, so clients never see it. Klang links to the device, `set_default_node`, and stream targets are redirected to the insert automatically.
- **The engine keys chains by `node.name`.** It re-attaches them on every committed change and on the periodic reconcile tick, so devices that reappear under a new node ID get their FX back.

The real-time callback is `klang-pw`'s only `unsafe` code (`live/filter.rs`; `pipewire-rs` has no safe `pw_filter` wrapper). Processors reach the RT thread through a lock-free `rtrb` ring, and replaced processors travel back through a second ring to be dropped on the main loop, so nothing is freed on the RT thread.

### Threading & Lock-Free Boundary

1. **PipeWire RT Thread (`process` callback):**
   - Invoked by PipeWire once per quantum (e.g. 256 frames @ 48 kHz ≈ 5.3 ms).
   - Reads incoming float32 planar buffers, runs the node's pre-allocated `DspChain`, applies smoothed gain/pan/mute, updates atomic Peak/RMS meters, and writes output buffers.
   - **Hard RT rules:** zero heap allocations, zero mutexes, zero syscalls, zero panics.
   - Receives parameter updates (fader moves, EQ band edits, bypass toggles) and chain swaps via lock-free SPSC ring buffers (`rtrb`) / atomic snapshots with per-sample smoothing to prevent zipper noise.
   - When a telemetry client is inspecting a node's spectrum, copies raw samples into a lock-free tap ring buffer; **zero FFT work happens on the RT thread**.

2. **PipeWire MainLoop Thread:**
   - Owns all `pipewire-rs` registry proxies, node/port/link creation, metadata updates, and hotplug events.
   - Communicates with `klang-engine` via typed channels.

3. **Engine / Control Thread(s) (Tokio / evented I/O):**
   - Serves `$XDG_RUNTIME_DIR/klang/control.sock` and `$XDG_RUNTIME_DIR/klang/telemetry.sock`.
   - Owns authoritative state, revisioned transactions, undo/redo history, auto-routing rule evaluation, TOML persistence, the `services.*` RPC proxy broker, and off-RT FFT calculation.

---

## Authoritative State & Unified Undo/Redo

Because multiple clients (`klang-gui`, `klang` CLI, scripts/agents, `klang-control`) can mutate `klangd` concurrently:

- Every mutation executes as an atomic **Transaction** inside `klang-engine`, advancing a monotonic `revision: u64`.
- Transactions support optional **optimistic concurrency** (`expected_revision`) so multi-step edits never silently clobber each other.
- Each transaction records:
  - `revision: u64` & `timestamp_ms: u64`
  - `source`: client identifier (`gui`, `cli`, `agent`, `control`, `script`, `internal`)
  - `label`: human-readable description (e.g. `"Agent: Cut 250 Hz -3.0 dB on Mic"`)
  - `inverse`: exact reverse patch pushed onto a bounded undo/redo ring buffer (default 100 entries)
- **Coalescing:** Rapid continuous updates to the same parameter from the same client (e.g. dragging a fader or moving a MIDI slider within 300 ms) coalesce into a single undo entry.
- **Batch transactions:** A client can call `history.batch` to bundle multiple operations into a single transaction so one `history.undo` reverts the entire action.
- **Result:** Pressing `Ctrl+Z` in `klang-gui` or running `klang undo` undoes the exact same unified timeline.

---

## MIDI & External Control Surfaces

All hardware and network control surfaces live outside `klangd` in the optional **`klang-control`** daemon (`apps/klang-control`), so `klangd` never links ALSA MIDI or control-surface I/O libraries:

- **ALSA MIDI service (`midi.*` via `services.register`):** `klang-control` connects to `control.sock`, claims the `"midi"` RPC namespace with capability `"midi.v1"` and topic `EventTopic::Midi` (backed by a renewable TTL lease), and serves all `midi.*` RPCs proxied through `klangd`. It owns the ALSA MIDI sequencer thread, `$XDG_CONFIG_HOME/klang/midi.toml` persistence, port hotplug discovery, selective port enrollment, ADC jitter deadband filtering, soft-takeover pickup, interactive MIDI Learn, and built-in hardware surface presets.
- **Controller surfaces:** `midi.toml` can describe each controller as a *surface*: named controls (fader, knob, endless encoder, button, pad) on a column/row grid (supporting `row_span` and `col_span`). Built-in controller templates live as declarative TOML files in `apps/klang-control/templates/*.toml`, and users can drop custom templates into `$XDG_CONFIG_HOME/klang/midi-templates/*.toml` (with `/etc/klang/midi-templates/` fallback). Bindings reference a control (`surface` + `control`) and carry a denormalized copy of its matcher, so the router stays a flat matcher→action table; saving a surface re-syncs them. Onboarding is driven by `klang-control`'s capture classifier: it watches the first ~350 ms of movement on a control and decides absolute vs. relative (two's complement, offset-64, sign-bit) vs. latching button. In discover mode new controls are grouped into strips by message family and number runs. Bindings belong to shift layer 0 or 1; a surface's shift control (momentary or latching) switches the active layer. Controls with `feedback` receive Klang state over a duplex ALSA output port (LEDs, rings, motor faders), diffed against what was last sent and never echoed to the control currently moving. Surfaces export/import as TOML files for sharing.
- **OSC & hotkeys:** `klang-control` also runs an optional OSC 1.0 UDP listener and supports one-shot `--trigger <combo>` hotkey commands for Wayland/WM keybinds, configured via `$XDG_CONFIG_HOME/klang/control.toml`.

---

## Extensibility & Plugins

Klang splits extensibility across three tiers so control-plane integrations never compromise real-time audio safety (see [Plugin Architecture](plugins.md)):

1. **Out-of-process integration plugins:** Hardware/network bridges (MIDI, OSC, HID, OBS, serial, D-Bus) run as supervised external processes speaking `control.sock` and `telemetry.sock`.
2. **In-daemon automation scripts:** Lightweight reactive routing and event hooks run on the off-RT control thread via embedded Luau (`mlua`).
3. **Real-time DSP plugins:** Native CLAP and LV2 processors plug into `klang_dsp::AudioEffect` for inline `pw_filter` audio chains.

---

## Updates & Engine Restarts

`klangd` never downloads or replaces its own binary. Package managers (Nix, pacman/AUR, Flatpak) or manual installs update the files on disk, and `klangd` handles switching the running process onto the new build without losing live state:

- **Detection (`system.info`):** `klangd` reports its running version, install source (inferred from `/proc/self/exe` and `FLATPAK_ID`), supervisor (`systemd` when `INVOCATION_ID` is set, else `none`), and whether the executable on disk was replaced or deleted since startup (inode/deleted-link check). Clients also compare their own version against `DaemonInfo.version` via `DaemonInfo::update_state`.
- **State hand-over (`system.restart`):** Before shutting down, `klangd` atomically writes live state (including unsaved edits, or the pre-lease base state while profile leases are active) to `resume.toml` in the private runtime directory next to `control.sock`, broadcasts a `status` event (`{"action":"restarting","mode":"systemd"|"exec"}`), and replies to the caller. On startup the next daemon consumes and removes `resume.toml` if it is fresh (within 120 seconds).
- **Supervision:** Under systemd, `klangd` exits with status `75` (`SuccessExitStatus=75`, `RestartForceExitStatus=75`, `RestartMode=direct`) so systemd starts the unit's current `ExecStart` (picking up a new Nix store path) without stopping bound companion units like `klang-control`. Without a supervisor, `klangd` re-executes the on-disk binary in place with the same arguments.
