# Klang GUI Design Notes

## Architecture Contract for `klang-gui`

`klang-gui` is a **100% thin client** over `klang-client`:

- **No local audio or routing authority:** All state mutations go through `control.sock` (`source: "gui"`).
- **Unified undo:** `Ctrl+Z` / `Ctrl+Shift+Z` call `history.undo` / `history.redo` on `klangd`, undoing edits from GUI, CLI, scripts, or agents on the same timeline.
- **On-demand 60 Hz telemetry:** `klang-gui` subscribes to `telemetry.sock` for live meters and single-node FFT bins so `klangd` performs zero metering/FFT work when no visual client is connected.
- **Local-only state:** Only ephemeral presentation state lives in `klang-gui` (active view, selected node, open effects panel, window geometry, theme, density mode).

## Visual Stack & Design Language

- **Framework:** Native CPU-rendered [CPUI](https://github.com/DEEIX-AI/cpui) (zero GPU requirement, fast startup, headless `cpui::Offscreen` visual testing).
- **Themes:** Klang Dark (default), Slate Dark, Slate Light: quiet chrome, 1 px hairlines, color reserved for signal (meters, EQ curves, gain-reduction bars, strip accents).
- **Shell:** 40 px top bar (wordmark, profile switcher, density segmented control, sample-rate status, undo/redo, client-side window controls), 48 px icon rail (Mixer `Ctrl+1`, Patchbay `Ctrl+2`, Settings `Ctrl+,`), dismissable toast bar, and a 24 px mono status bar (daemon version, rate, quantum, latency, revision).
- **Views:**
  - **Console / Mixer:** One strip card per Klang virtual sink/source (2 px accent bar, FX pill, dB scale, stereo meter, vertical fader, pan, M/S/Mono). Hardware is not given a strip each: routing pills on every strip (`A1`, `A2`… for outputs, `I1`… for inputs) toggle node links, and a grouped **Devices** rack on the right lists outputs and inputs with what feeds them, a meter, and a horizontal gain fader. Apps are drag-and-drop only: unrouted apps appear as chips in the channel header and can be dropped on a strip (`assign_app`) or an output device; each sink strip lists its apps, each source strip lists the streams recording from it.
  - **PipeWire Patchbay:** Helvum/qpwgraph-style node graph: cards in Sources / Klang / Destinations columns with ports on the edges, bezier wires coloured by source, per-channel or bundled ports, draggable (remembered) node positions, drag-to-link from port to port or node body (`link`, channel-matched), click a wire then Delete or Unlink (`unlink` by id). Effect chains are part of the graph: each effect on a channel or device is a small node wired in series on the side where `klangd`'s insert runs (after a virtual sink or input device, before a virtual source or output device), and links to the owner are drawn from the chain's outer end. Click an effect node to edit it, drag it along the chain to reorder (`reorder_effects`), click its dot to bypass; with a chain open, `+` chips on each hop insert an effect at that index (`add_effect` with `index`).
  - **Effects Panel:** Docked under the patchbay graph when a channel, device, or effect node is clicked. Chain tabs with bypass dots, add/reorder/remove, a draggable-node EQ response over the live FFT with a per-band row (type, freq, gain, Q, on/off, preamp), and transfer-curve editors for gate, compressor, limiter, de-esser, and noise suppression. Continuous drags are coalesced in the bridge before `update_effect`. The mixer's FX pills on strips and device cards jump to the patchbay with that chain open.
  - **Settings & History:** Centred setting cards: theme and density, profile load/save, auto-routing rules (with removal), recent undo history, and daemon status.
