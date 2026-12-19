//! Built-in agent manual printed by `klang --skill`.

/// Self-contained Markdown skill/manual for AI coding agents driving `klang`.
pub(crate) const SKILL_MANUAL: &str = r##"# Klang CLI Agent Manual (`klang`)

Klang is a daemon-first Linux PipeWire audio router and virtual device manager (`klangd`).
Use `klang` with `--json` for structured output and `--source agent` (or `KLANG_SOURCE=agent`)
so every mutation is clearly attributed in `klangd`'s unified undo/redo history.

## Ground Rules for Agents

1. **Always pass `--json` and set `KLANG_SOURCE=agent`** (or `--source agent`) before mutating state.
2. **Inspect before mutating:** read `klang --json status`, `klang --json nodes`, and `klang --json virtual list` first so you have exact node IDs and the current `revision`.
3. **Group multi-step changes with `klang batch`:** pass `--label "..."` and `--expected-revision <rev>` so the entire change is atomic and reverts with a single `klang undo`.
4. **Protect the user's ears:** never jump gain abruptly. Check current gain first and respect `klangd`'s configured `max_gain_db` ceiling.
5. **Respect read-only configs:** on NixOS / Home Manager systems, profiles or `config.toml` may be read-only symlinks. If `profile save` or `profile delete` reports a read-only error, do not try to work around it.

## Quick Reference

### Inspect State (Read-Only)
```sh
klang --json status                  # PipeWire status, sample rate, quantum, active profile
klang --json engine info             # Engine & CLI versions, install source, supervisor, pending restart
klang --json nodes                   # All PipeWire nodes (filter with --kind or --managed)
klang --json virtual list            # Klang-managed virtual sinks and sources
klang --json route list              # Active application audio streams and current targets
klang --json rules list              # Persistent auto-routing rules
klang --json profile list            # Saved profiles (user + /etc/klang fallback)
klang --json history                 # Recent undo/redo transactions
klang --json schema                  # Full JSON Schema for control.sock RPC methods
```

### Virtual Nodes & Patchbay Links
```sh
klang --source agent --json virtual create comms "Comms" --kind sink --channels 2
klang --source agent --json virtual update comms --label "Voice Comms" --color "#5197ed" --position 0
klang --source agent --json virtual delete comms

klang --source agent --json link <output_node_id> <input_node_id>
klang --source agent --json unlink <output_node_id> <input_node_id>
klang --source agent --json unlink --id <link_id>
klang --source agent --json default sink <node_id>
klang --source agent --json default source <node_id>
```

### App Routing & Persistent Rules
```sh
klang --source agent --json route assign <app_node_id> <target> [--remember]
klang --source agent --json rules add binary "discord*" comms
klang --source agent --json rules remove <rule_id>
```

### Mixer Controls
```sh
klang --source agent --json gain <target> -3.5
klang --source agent --json mute <target> [on|off|toggle]
klang --source agent --json solo <target> [on|off|toggle]
klang --source agent --json mono <target> [on|off|toggle]
```

### Profiles, Settings, Auto-Save, Atomic Batches & Undo
```sh
klang --source agent --json profile create <name> [--empty] [--no-load]
klang --source agent --json profile load <name>
klang --source agent --json profile save <name>
klang --source agent --json profile delete <name>
klang profile export <name> [--out profile.toml]
klang --source agent --json profile import <name> <profile.toml> [--load]
klang --source agent profile hold <name> [--priority 50] [--ttl-secs 60] -- <command...>
klang --source agent profile watch [--config-dir <dir>]   # evaluates rules.toml against active streams

klang --json config show
klang --source agent --json config set [--auto-save true|false] [--default-profile <name>] [--max-gain-db 12.0] [--remember-app-routes true|false]
klang config export [--out klang-settings.toml]
klang --source agent --json config import <klang-settings.toml> [--mode merge|replace] [--no-reload]

klang --source agent --json batch --label "Duck music for call" --expected-revision 12 \
  '[{"method":"mixer.set_gain","params":{"target":"music","gain_db":-6.0}},{"method":"mixer.set_mute","params":{"target":"mic","action":"disable"}}]'
# Also supports reading operations JSON from --file <path> or stdin (`-`).

klang --source agent --json undo [count]
klang --source agent --json redo [count]
```

### AutoEQ & EasyEffects Migration
```sh
klang --source agent --json dsp import-autoeq <target> <headphone-autoeq.txt> [--save-preset <name>]
klang dsp export-autoeq <target> [--out exported-autoeq.txt]

klang --json migrate easyeffects discover [--path <dir>]
klang --source agent --json migrate easyeffects preset <preset.json> [--target <node>] [--direction output|input] [--save-presets <prefix>] [--replace]
klang --source agent --json migrate easyeffects all [--path <dir>] [--profile easyeffects] [--no-presets] [--load]
```

### Integration Plugins & Luau Scripts
```sh
klang --json plugin list
klang --json plugin status <id>
klang --json plugin enable <id>
klang --json plugin disable <id>
klang --json plugin reload <id>
klang --json plugin logs <id> [--lines 100]

klang --json script list
klang --json script reload
klang --json script check <file.luau>
klang script types [--out ~/.config/klang/scripts/klang.d.luau]

klang --json dsp plugins             # Discovered Tier 3 CLAP & LV2 DSP plugins
klang --json dsp plugin-params --format clap --plugin <id>  # Inspect plugin parameters
```

### Effects (virtual nodes and hardware devices)
Effects are edited through `dsp.*` RPCs in a batch. `target` is a virtual node ID, or a hardware
sink/source `node.name` or numeric ID (device FX: processes everything played to or captured from
that device). `klang nodes` shows `fx=N` on devices that have effects.
```sh
klang --json batch --label "Headphone limiter" \
  '[{"method":"dsp.add_effect","params":{"target":"alsa_output.usb-headphones","effect":{"type":"limiter","ceiling_db":-1.0,"release_ms":50.0}}}]'
```

### External Services
```sh
klang --json services                # List live external services registered via services.register
```

### Hardware Device Bindings (`devices.toml`)
```sh
klang --json devices list
klang --source agent --json devices set headset --node-name "bluez_output.*" --fallback speakers
klang --source agent --json devices remove headset
```

### MIDI Controllers & Bindings (via `klang-control`)
```sh
klang --json midi status             # MIDI availability, ports, bindings, presets, last input
klang --json midi enable <port>      # Enable and remember a MIDI port by ID or display name
klang --json midi disable <port>     # Disable a MIDI port
klang --json midi deadband <ticks>   # Set ADC jitter idle deadband (0..=16)
klang --json midi preset <name>      # Load a built-in controller preset (e.g. sz-minicontrol)
klang --json midi remove <id>        # Remove a MIDI binding by ID
klang --json midi cancel-learn       # Cancel any active MIDI Learn session
```

### Daemon Lifecycle
```sh
klang --json engine restart          # Restart klangd onto the installed binary, keeping live state (brief audio drop)
```

### Live Events
```sh
klang --json watch [graph|virtual|route|mixer|dsp|profile|history|status|midi|services ...]
```
"##;
