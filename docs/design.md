# Klang GUI Design Notes

## Architecture Contract for `klang-gui`

`klang-gui` is a **100% thin client** over `klang-client`:

- **No local audio or routing authority:** All state mutations go through `control.sock` (`source: "gui"`).
- **Unified undo:** `Ctrl+Z` / `Ctrl+Shift+Z` call `history.undo` / `history.redo` on `klangd`, undoing edits from GUI, CLI, scripts, or agents on the same timeline.
- **On-demand 60 Hz telemetry:** `klang-gui` subscribes to `telemetry.sock` for live meters and single-node FFT bins so `klangd` performs zero metering/FFT work when no visual client is connected.
- **Local-only state:** Only ephemeral presentation state lives in `klang-gui` (active view, selected node, open DSP drawer, window geometry, theme, density mode).

## Visual Stack & Design Language

- **Framework:** Native CPU-rendered [CPUI](https://github.com/DEEIX-AI/cpui) (zero GPU requirement, fast startup, headless `cpui::Offscreen` visual testing).
- **Themes:** Klang Dark (default), Slate Dark, Slate Light: quiet chrome, 1 px hairlines, color reserved for signal (meters, EQ curves, gain-reduction bars, strip accents).
- **Views:**
  - **Console / Mixer:** Virtual sinks/sources, hardware inputs/outputs, faders, meters, M/S/Mono toggles, and docked DSP drawer access.
  - **Docked DSP Drawer:** EQ response curve over live FFT, effect chain add/bypass/remove controls.
  - **PipeWire Patchbay:** Active links and graph nodes reflecting `klangd`'s PipeWire-native model.
  - **Settings & History:** Theme/density controls, profile load/save, recent undo history, and daemon status.
