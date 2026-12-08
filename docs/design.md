# Klang v2 GUI Design Notes *(Parked)*

> **Status:** Parked until M0–M4 (`klangd`, PipeWire inline DSP, socket API, `klang` CLI, and `klang mcp`) are solid.

## Architecture Contract for `klang-gui`

When we remake `klang-gui` in M5, it will be a **100% thin client** over `klang-client`:

- **No local audio or routing authority:** All state mutations go through `control.sock` (`source: "gui"`).
- **Unified undo:** `Ctrl+Z` / `Ctrl+Shift+Z` call `history.undo` / `history.redo` on `klangd`, seamlessly undoing edits from GUI, CLI, or MCP.
- **On-demand 60 Hz telemetry:** `klang-gui` connects to `telemetry.sock` only while the window is visible/unminimized; closing or hiding the window drops the telemetry subscription so `klangd` returns to zero metering/FFT overhead.
- **Local-only state:** Only ephemeral presentation state lives in `klang-gui` (active view, selected node, open DSP drawer, window geometry, theme, density mode).

## Visual Stack & Design Language (Carried Forward from v1)

- **Framework:** Native CPU-rendered [CPUI](https://github.com/DEEIX-AI/cpui) (zero GPU requirement, fast startup, headless `cpui::Offscreen` visual testing).
- **Themes:** Dark Discord (default), Slate Dark, Slate Light — quiet chrome, 1 px hairlines, color reserved for signal (meters, EQ curves, gain-reduction bars, strip accents).
- **Views to revisit during M5 remake:**
  - **Console / Mixer:** Virtual sinks/sources, hardware inputs/outputs, faders, meters, M/S, routing sends, drag-and-drop app assignment.
  - **Docked DSP Drawer:** Interactive EQ curve over live FFT, AutoEQ import/export, dynamics transfer curves, drag-to-reorder chain.
  - **PipeWire Patchbay:** Direct node-and-port graph view reflecting `klangd`'s PipeWire-native model.
  - **History / Activity Feed:** Optional drawer or toast showing recent transactions across GUI, CLI, and MCP with one-click Undo.
