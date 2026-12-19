//! Clap CLI command and subcommand definitions for `klang`.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

use crate::args::{
    EasyEffectsDirectionArg, ImportModeArg, NodeKindArg, RuleFieldArg, SourceArg, ToggleArg,
    TopicArg, VirtualKindArg,
};

/// Klang CLI client for `klangd`.
#[derive(Debug, Parser)]
#[command(name = "klang", version, about = "CLI client for klangd")]
pub(crate) struct Cli {
    /// Override `klangd` control socket path (defaults to `$XDG_RUNTIME_DIR/klang/control.sock`).
    #[arg(long, global = true)]
    pub(crate) socket: Option<PathBuf>,

    /// Emit machine-readable JSON output for scripts, Waybar, and Stream Deck.
    #[arg(long, global = true)]
    pub(crate) json: bool,

    /// Attribution source recorded in `klangd` undo history (falls back to `KLANG_SOURCE`).
    #[arg(long, global = true, value_enum)]
    pub(crate) source: Option<SourceArg>,

    /// Print the built-in agent manual for driving `klang` and exit without connecting to `klangd`.
    #[arg(long, exclusive = true)]
    pub(crate) skill: bool,

    /// Subcommand to execute.
    #[command(subcommand)]
    pub(crate) command: Option<Command>,
}

impl Cli {
    /// Validates cross-field constraints that clap's `exclusive` does not cover (such as
    /// combining `--skill` with a subcommand).
    pub(crate) fn validate(&self) -> anyhow::Result<()> {
        if self.skill && self.command.is_some() {
            anyhow::bail!("`--skill` cannot be combined with a subcommand");
        }
        Ok(())
    }
}

#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    /// Show live daemon status (PipeWire state, rate, quantum, latency, xruns, active profile).
    Status,

    /// Inspect or restart the running `klangd` engine (version, install source, updates).
    Engine {
        /// Engine action.
        #[command(subcommand)]
        action: EngineCommand,
    },

    /// List PipeWire nodes in the audio graph.
    Nodes {
        /// Optional node kind filter.
        #[arg(long)]
        kind: Option<NodeKindArg>,
        /// Show only Klang-managed virtual nodes.
        #[arg(long)]
        managed: bool,
    },

    /// Manage Klang virtual sinks and virtual sources.
    Virtual {
        /// Virtual node action.
        #[command(subcommand)]
        action: VirtualCommand,
    },

    /// Link two PipeWire nodes (`output_node` -> `input_node`).
    Link {
        /// Source (output) PipeWire node ID.
        output_node: u32,
        /// Destination (input) PipeWire node ID.
        input_node: u32,
    },

    /// Remove links between two PipeWire nodes or destroy a single link by `--id`.
    Unlink {
        /// Destroy a single link by its PipeWire link ID.
        #[arg(long, conflicts_with_all = ["output_node", "input_node"])]
        id: Option<u32>,
        /// Source (output) PipeWire node ID (required unless `--id` is passed).
        #[arg(required_unless_present = "id", requires = "input_node")]
        output_node: Option<u32>,
        /// Destination (input) PipeWire node ID (required unless `--id` is passed).
        #[arg(requires = "output_node")]
        input_node: Option<u32>,
    },

    /// Set the system default sink or source via PipeWire metadata.
    Default {
        /// Whether to set the default `sink` or `source`.
        kind: VirtualKindArg,
        /// Target PipeWire node ID.
        node_id: u32,
    },

    /// Inspect and route application audio streams and persistent rules.
    Route {
        /// Routing action.
        #[command(subcommand)]
        action: RouteCommand,
    },

    /// Manage persistent auto-routing rules.
    Rules {
        /// Rule action.
        #[command(subcommand)]
        action: RulesCommand,
    },

    /// Set gain in dB on a node (e.g. `klang gain comms -3.5`).
    Gain {
        /// Target virtual node logical ID or PipeWire node ID.
        target: String,
        /// Gain in decibels (allow negative values via `-- -3.5` or `-3.5`).
        #[arg(allow_hyphen_values = true)]
        db: f32,
    },

    /// Set or toggle mute on a node.
    Mute {
        /// Target node identifier.
        target: String,
        /// Action (`on`, `off`, or `toggle`).
        #[arg(default_value = "toggle")]
        action: ToggleArg,
    },

    /// Set or toggle solo on a virtual node.
    Solo {
        /// Target virtual node logical ID.
        target: String,
        /// Action (`on`, `off`, or `toggle`).
        #[arg(default_value = "toggle")]
        action: ToggleArg,
    },

    /// Set or toggle mono sum on a virtual node.
    Mono {
        /// Target virtual node logical ID.
        target: String,
        /// Action (`on`, `off`, or `toggle`).
        #[arg(default_value = "toggle")]
        action: ToggleArg,
    },

    /// Manage saved topology profiles.
    Profile {
        /// Profile action.
        #[command(subcommand)]
        action: ProfileCommand,
    },

    /// Export or import full Klang settings bundles (`config.toml`, profiles, presets, MIDI).
    Config {
        /// Settings bundle action.
        #[command(subcommand)]
        action: ConfigCommand,
    },

    /// Migrate presets and device FX from external audio tools (e.g. EasyEffects).
    Migrate {
        /// Migration target tool.
        #[command(subcommand)]
        action: MigrateCommand,
    },

    /// Manage persistent hardware device bindings (`devices.toml`), aliases, and fallbacks.
    Devices {
        /// Device binding action.
        #[command(subcommand)]
        action: DevicesCommand,
    },

    /// Undo the last transaction(s) on `klangd`.
    Undo {
        /// Number of transactions to undo.
        #[arg(default_value_t = 1)]
        count: usize,
    },

    /// Redo the most recently undone transaction(s) on `klangd`.
    Redo {
        /// Number of transactions to redo.
        #[arg(default_value_t = 1)]
        count: usize,
    },

    /// Show recent transactions in `klangd`'s unified undo/redo timeline.
    History,

    /// Execute a JSON array of RPC operations atomically as a single undoable transaction.
    Batch {
        /// Human-readable transaction label recorded in undo history.
        #[arg(long)]
        label: String,
        /// Optional optimistic concurrency revision guard.
        #[arg(long)]
        expected_revision: Option<u64>,
        /// Read JSON operations array from a file instead of positional arg or stdin (`-` reads stdin).
        #[arg(long, conflicts_with = "operations", allow_hyphen_values = true)]
        file: Option<PathBuf>,
        /// Inline JSON array of `{"method": "...", "params": {...}}` operations, or `-` to read stdin.
        #[arg(allow_hyphen_values = true)]
        operations: Option<String>,
    },

    /// Manage out-of-process Tier 1 integration plugins supervised by `klangd`.
    Plugin {
        /// Plugin action.
        #[command(subcommand)]
        action: PluginCommand,
    },

    /// Manage Tier 2 sandboxed Luau automation scripts and `.d.luau` type definitions.
    Script {
        /// Script action.
        #[command(subcommand)]
        action: ScriptCommand,
    },

    /// Inspect Tier 3 native DSP plugins (CLAP and LV2).
    Dsp {
        /// DSP action.
        #[command(subcommand)]
        action: DspCommand,
    },

    /// Configure ALSA MIDI devices, mappings, presets, and MIDI Learn.
    Midi {
        /// MIDI action.
        #[command(subcommand)]
        action: MidiCommand,
    },

    /// List external services dynamically registered with `klangd` via `services.register`.
    Services,

    /// Stream live `events.notify` push deltas from `klangd`.
    Watch {
        /// Topics to subscribe to (defaults to all topics).
        topics: Vec<TopicArg>,
    },

    /// Print the machine-readable JSON Schema returned by `system.schema`.
    Schema,
}

#[derive(Debug, Subcommand)]
pub(crate) enum VirtualCommand {
    /// List all Klang-managed virtual sinks and sources.
    List,
    /// Create a new Klang virtual sink or source.
    Create {
        /// Stable logical ID (e.g. `comms`, `stream-mic`).
        id: String,
        /// Human-readable display label.
        label: String,
        /// Virtual sink or virtual source.
        #[arg(long, default_value = "sink")]
        kind: VirtualKindArg,
        /// Channel count (`1` mono or `2` stereo).
        #[arg(long, default_value_t = 2)]
        channels: u16,
        /// Optional accent color token or hex.
        #[arg(long)]
        color: Option<String>,
    },
    /// Update display metadata on a Klang virtual sink or source.
    Update {
        /// Logical ID of the virtual node to update.
        id: String,
        /// New display label.
        #[arg(long)]
        label: Option<String>,
        /// New accent color token or hex.
        #[arg(long)]
        color: Option<String>,
        /// New display order index.
        #[arg(long)]
        position: Option<usize>,
    },
    /// Delete a Klang virtual sink or source (undoable).
    Delete {
        /// Logical ID of the virtual node to delete.
        id: String,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum RulesCommand {
    /// List persistent auto-routing rules.
    List,
    /// Add a persistent auto-routing rule.
    Add {
        /// Metadata field to match (`binary`, `app-name`, or `media-role`).
        field: RuleFieldArg,
        /// Case-insensitive glob pattern (e.g. `discord*`).
        pattern: String,
        /// Target virtual or hardware node ID.
        target: String,
    },
    /// Remove a persistent auto-routing rule by ID.
    Remove {
        /// Rule ID to remove.
        id: String,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum RouteCommand {
    /// List active application audio streams and their current target.
    List,
    /// Route an active application stream to a target sink/source.
    Assign {
        /// Application stream PipeWire node ID.
        app_node_id: u32,
        /// Target node ID or Klang virtual node logical ID.
        target: String,
        /// Save a persistent auto-routing rule for this app.
        #[arg(long)]
        remember: bool,
    },
    /// List persistent auto-routing rules, or run an `add`/`remove` rule subcommand.
    Rules {
        /// Optional rule action; omit to list persistent rules.
        #[command(subcommand)]
        action: Option<RulesCommand>,
    },
    /// Add a persistent auto-routing rule.
    AddRule {
        /// Metadata field to match (`binary`, `app-name`, or `media-role`).
        field: RuleFieldArg,
        /// Case-insensitive glob pattern (e.g. `discord*`).
        pattern: String,
        /// Target virtual or hardware node ID.
        target: String,
    },
    /// Remove a persistent auto-routing rule by ID.
    RemoveRule {
        /// Rule ID to remove.
        id: String,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum ProfileCommand {
    /// List saved topology profiles.
    List,
    /// Create a new named profile (copies current topology by default, or pass `--empty`).
    Create {
        /// New profile name (must not already exist).
        name: String,
        /// Start with an empty topology instead of copying the current live setup.
        #[arg(long)]
        empty: bool,
        /// Create the profile without immediately activating it.
        #[arg(long)]
        no_load: bool,
    },
    /// Load a saved profile.
    Load {
        /// Profile name.
        name: String,
    },
    /// Save the current live topology to a named profile.
    Save {
        /// Profile name.
        name: String,
    },
    /// Delete a saved profile.
    Delete {
        /// Profile name.
        name: String,
    },
    /// Export a saved profile as TOML (to stdout or `--out <file>`).
    Export {
        /// Profile name.
        name: String,
        /// Optional output `.toml` file path (prints to stdout when omitted).
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Import a standalone Klang profile `.toml` file under `name`.
    Import {
        /// Target profile name.
        name: String,
        /// Path to the profile `.toml` file to import.
        file: PathBuf,
        /// Immediately load and activate the imported profile.
        #[arg(long)]
        load: bool,
    },
    /// Hold a profile override lease while running COMMAND, then release it.
    Hold {
        /// Saved profile name to activate while COMMAND runs.
        profile: String,
        /// Lease owner tag (defaults to `"klang-cli"`).
        #[arg(long, default_value = "klang-cli")]
        owner: String,
        /// Lease priority (higher wins when multiple leases are active).
        #[arg(long, default_value_t = 50, allow_hyphen_values = true)]
        priority: i32,
        /// Lease TTL in seconds (renewed automatically while COMMAND runs).
        #[arg(long, default_value_t = klang_protocol::DEFAULT_PROFILE_LEASE_TTL_SECS)]
        ttl_secs: u64,
        /// Command and arguments to execute while holding the profile lease.
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Watch active audio streams and hold profile leases according to `rules.toml`.
    Watch {
        /// Override Klang config directory (defaults to `$XDG_CONFIG_HOME/klang`).
        #[arg(long)]
        config_dir: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum EngineCommand {
    /// Show engine and CLI versions, install source, supervisor, and whether a restart is pending.
    Info,
    /// Restart `klangd` onto the installed binary, keeping live state (audio drops briefly).
    Restart {
        /// Return as soon as the daemon accepts the restart instead of waiting for it to come back.
        #[arg(long)]
        no_wait: bool,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum ConfigCommand {
    /// Show current global daemon settings (`config.toml`).
    Show,
    /// Update one or more global daemon settings (`--auto-save`, `--default-profile`, etc.).
    Set {
        /// Enable or disable automatic saving of active profile and `config.toml`.
        #[arg(long)]
        auto_save: Option<bool>,
        /// Default profile loaded on `klangd` startup.
        #[arg(long)]
        default_profile: Option<String>,
        /// Maximum allowed gain ceiling in dB (`0.0..=18.0`).
        #[arg(long)]
        max_gain_db: Option<f32>,
        /// Enable or disable remembering app routes as persistent rules.
        #[arg(long)]
        remember_app_routes: Option<bool>,
    },
    /// Export global settings, profiles, presets, and MIDI config as a versioned TOML bundle.
    Export {
        /// Optional output `.toml` file path (prints to stdout when omitted).
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Import a versioned Klang settings bundle `.toml` file.
    Import {
        /// Path to the settings bundle `.toml` file.
        file: PathBuf,
        /// Conflict-resolution strategy (`merge` keeps unrelated entries; `replace` overwrites store).
        #[arg(long, value_enum, default_value = "merge")]
        mode: ImportModeArg,
        /// Do not reload the active profile even if it was updated by the import.
        #[arg(long)]
        no_reload: bool,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum MigrateCommand {
    /// Discover and migrate EasyEffects presets and autoload device FX to Klang.
    Easyeffects {
        /// EasyEffects migration action.
        #[command(subcommand)]
        action: EasyEffectsMigrateCommand,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum EasyEffectsMigrateCommand {
    /// Discover local EasyEffects config directories, presets, and autoload rules.
    Discover {
        /// Optional explicit EasyEffects config directory (defaults to XDG + Flatpak paths).
        #[arg(long)]
        path: Option<PathBuf>,
    },
    /// Convert a single EasyEffects `.json` preset file and optionally apply it or save presets.
    Preset {
        /// Path to the EasyEffects `.json` preset file.
        file: PathBuf,
        /// Optional Klang target node (virtual node ID or hardware `node.name`) to apply onto.
        #[arg(long)]
        target: Option<String>,
        /// Optional direction override (`output` or `input`; auto-detected when omitted).
        #[arg(long, value_enum)]
        direction: Option<EasyEffectsDirectionArg>,
        /// Optional preset name prefix to save converted per-effect presets under `presets/<effect>/`.
        #[arg(long)]
        save_presets: Option<String>,
        /// Replace the target node's existing DSP chain instead of appending.
        #[arg(long)]
        replace: bool,
    },
    /// Migrate an entire EasyEffects config directory (presets + autoload device FX).
    All {
        /// Optional explicit EasyEffects config directory (defaults to XDG + Flatpak paths).
        #[arg(long)]
        path: Option<PathBuf>,
        /// Target Klang profile name for migrated `device_fx` entries (defaults to `"easyeffects"`).
        #[arg(long)]
        profile: Option<String>,
        /// Skip saving individual per-effect presets into `presets/<effect>/`.
        #[arg(long)]
        no_presets: bool,
        /// Immediately load and activate the migrated profile.
        #[arg(long)]
        load: bool,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum DevicesCommand {
    /// List configured hardware device bindings and their live PipeWire matches/fallbacks.
    List,
    /// Create or update a hardware device binding (`[devices.<alias>]`).
    Set {
        /// Logical alias slug (e.g. `headset`, `speakers`).
        alias: String,
        /// Optional direction filter (`sink` or `source`) for dual-direction hardware.
        #[arg(long)]
        kind: Option<VirtualKindArg>,
        /// Case-insensitive glob matching PipeWire `node.name`.
        #[arg(long)]
        node_name: Option<String>,
        /// Case-insensitive glob matching PipeWire `device.serial`.
        #[arg(long)]
        serial: Option<String>,
        /// Case-insensitive glob matching PipeWire `api.bluez5.address`.
        #[arg(long)]
        bluetooth: Option<String>,
        /// Case-insensitive glob matching PipeWire `node.description`.
        #[arg(long)]
        description: Option<String>,
        /// Ordered fallback aliases or PipeWire `node.name`s when disconnected (repeatable).
        #[arg(long)]
        fallback: Vec<String>,
    },
    /// Remove a configured hardware device binding by alias.
    Remove {
        /// Logical alias slug to remove.
        alias: String,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum PluginCommand {
    /// List all discovered integration plugins and their status.
    List,
    /// Show detailed status for a single plugin.
    Status {
        /// Plugin identifier.
        id: String,
    },
    /// Enable and start an integration plugin.
    Enable {
        /// Plugin identifier.
        id: String,
    },
    /// Disable and stop an integration plugin.
    Disable {
        /// Plugin identifier.
        id: String,
    },
    /// Reload a plugin manifest and restart it if enabled.
    Reload {
        /// Plugin identifier.
        id: String,
    },
    /// Show recent stderr log lines captured from a plugin.
    Logs {
        /// Plugin identifier.
        id: String,
        /// Maximum number of recent lines to display.
        #[arg(long, default_value_t = 100)]
        lines: usize,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum ScriptCommand {
    /// List discovered Luau automation scripts and their registered hooks.
    List,
    /// Reload all Luau automation scripts in `klangd`.
    Reload,
    /// Validate and lint a `.luau` script inside the sandbox without applying mutations.
    Check {
        /// Path to the `.luau` script file to check.
        file: PathBuf,
    },
    /// Print or write the canonical `klang.d.luau` type definition file for `luau-lsp`.
    Types {
        /// Optional output path to write `klang.d.luau` instead of stdout.
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum DspCommand {
    /// List discovered Tier 3 native CLAP and LV2 DSP plugins on the host.
    Plugins,
    /// Inspect exposed parameter metadata for a discovered CLAP or LV2 plugin.
    PluginParams {
        /// Plugin format (`clap` or `lv2`).
        #[arg(long, value_enum)]
        format: crate::args::DspPluginFormatArg,
        /// Stable plugin identifier (CLAP ID or LV2 URI).
        #[arg(long)]
        plugin: String,
    },
    /// Import an AutoEQ / EqualizerAPO `.txt` profile onto a node's Parametric EQ.
    ImportAutoeq {
        /// Target virtual node ID, hardware `node.name` (device FX), or numeric node ID.
        target: String,
        /// Path to the AutoEQ / EqualizerAPO `.txt` file.
        file: PathBuf,
        /// Also save the imported Parametric EQ as a reusable preset (`presets/parametric_eq/<name>.toml`).
        #[arg(long)]
        save_preset: Option<String>,
    },
    /// Export a node's Parametric EQ to AutoEQ / EqualizerAPO `.txt` format.
    ExportAutoeq {
        /// Target virtual node ID, hardware `node.name` (device FX), or numeric node ID.
        target: String,
        /// Optional output `.txt` file path (prints to stdout when omitted).
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum MidiCommand {
    /// Show MIDI availability, discovered ports, bindings, and presets.
    Status,
    /// Enable listening on a MIDI input port (by port ID or display name).
    Enable {
        /// Port ID (e.g. `20:0`) or display name.
        port: String,
    },
    /// Disable listening on a MIDI input port (by port ID or display name).
    Disable {
        /// Port ID (e.g. `20:0`) or display name.
        port: String,
    },
    /// Remove a MIDI binding by ID.
    Remove {
        /// Binding ID (e.g. `midi-1`).
        id: String,
    },
    /// Set the global ADC jitter idle deadband in 7-bit ticks (`0..=16`).
    Deadband {
        /// Deadband ticks (`0..=16`).
        ticks: u8,
    },
    /// Load a built-in hardware controller preset (e.g. `sz-minicontrol`).
    Preset {
        /// Preset ID.
        name: String,
    },
    /// Cancel any active MIDI Learn session.
    CancelLearn,
}

#[cfg(test)]
mod tests {
    use klang_protocol::ClientSource;

    use super::*;
    use crate::args::parse_source_env;

    #[test]
    fn parses_core_subcommands_and_negative_db() {
        let cli = Cli::try_parse_from(["klang", "--json", "gain", "comms", "-6.5"]).unwrap();
        assert!(cli.json);
        assert!(matches!(
            cli.command,
            Some(Command::Gain { ref target, db }) if target == "comms" && (db - (-6.5)).abs() < 1e-6
        ));

        let mute = Cli::try_parse_from(["klang", "mute", "mic"]).unwrap();
        assert!(matches!(
            mute.command,
            Some(Command::Mute {
                ref target,
                action: ToggleArg::Toggle
            }) if target == "mic"
        ));

        let create = Cli::try_parse_from([
            "klang",
            "virtual",
            "create",
            "comms",
            "Comms",
            "--kind",
            "sink",
            "--channels",
            "2",
        ])
        .unwrap();
        assert!(matches!(
            create.command,
            Some(Command::Virtual {
                action: VirtualCommand::Create { .. }
            })
        ));
    }

    #[expect(
        clippy::too_many_lines,
        reason = "single CLI parse regression covering the documented command surface"
    )]
    #[test]
    fn parses_skill_source_link_unlink_default_rules_and_batch() {
        let skill = Cli::try_parse_from(["klang", "--skill"]).unwrap();
        assert!(skill.skill);
        assert!(skill.command.is_none());
        assert!(skill.validate().is_ok());
        assert!(Cli::try_parse_from(["klang", "--skill", "--json"]).is_err());
        let skill_with_subcmd = Cli::try_parse_from(["klang", "--skill", "status"]).unwrap();
        assert!(skill_with_subcmd.validate().is_err());
        assert!(Cli::try_parse_from(["klang", "unlink"]).is_err());

        let sourced =
            Cli::try_parse_from(["klang", "--source", "agent", "--json", "status"]).unwrap();
        assert_eq!(sourced.source, Some(SourceArg::Agent));
        assert!(matches!(sourced.command, Some(Command::Status)));

        let link = Cli::try_parse_from(["klang", "link", "10", "20"]).unwrap();
        assert!(matches!(
            link.command,
            Some(Command::Link {
                output_node: 10,
                input_node: 20
            })
        ));

        let unlink_id = Cli::try_parse_from(["klang", "unlink", "--id", "42"]).unwrap();
        assert!(matches!(
            unlink_id.command,
            Some(Command::Unlink {
                id: Some(42),
                output_node: None,
                input_node: None
            })
        ));

        let default_sink = Cli::try_parse_from(["klang", "default", "sink", "7"]).unwrap();
        assert!(matches!(
            default_sink.command,
            Some(Command::Default {
                kind: VirtualKindArg::Sink,
                node_id: 7
            })
        ));

        let rules_add =
            Cli::try_parse_from(["klang", "rules", "add", "binary", "discord*", "comms"]).unwrap();
        assert!(matches!(
            rules_add.command,
            Some(Command::Rules {
                action: RulesCommand::Add { .. }
            })
        ));

        let route_rules = Cli::try_parse_from(["klang", "route", "rules"]).unwrap();
        assert!(matches!(
            route_rules.command,
            Some(Command::Route {
                action: RouteCommand::Rules { action: None }
            })
        ));
        let route_rules_list = Cli::try_parse_from(["klang", "route", "rules", "list"]).unwrap();
        assert!(matches!(
            route_rules_list.command,
            Some(Command::Route {
                action: RouteCommand::Rules {
                    action: Some(RulesCommand::List)
                }
            })
        ));
        let route_rules_add = Cli::try_parse_from([
            "klang", "route", "rules", "add", "binary", "discord*", "comms",
        ])
        .unwrap();
        assert!(matches!(
            route_rules_add.command,
            Some(Command::Route {
                action: RouteCommand::Rules {
                    action: Some(RulesCommand::Add { .. })
                }
            })
        ));
        let route_add_rule =
            Cli::try_parse_from(["klang", "route", "add-rule", "binary", "discord*", "comms"])
                .unwrap();
        assert!(matches!(
            route_add_rule.command,
            Some(Command::Route {
                action: RouteCommand::AddRule { .. }
            })
        ));

        let batch_stdin_file =
            Cli::try_parse_from(["klang", "batch", "--label", "Duck music", "--file", "-"])
                .unwrap();
        assert!(matches!(
            batch_stdin_file.command,
            Some(Command::Batch {
                file: Some(path),
                operations: None,
                ..
            }) if path == std::path::Path::new("-")
        ));
        let batch_stdin_positional =
            Cli::try_parse_from(["klang", "batch", "--label", "Duck music", "-"]).unwrap();
        assert!(matches!(
            batch_stdin_positional.command,
            Some(Command::Batch {
                file: None,
                operations: Some(ops),
                ..
            }) if ops == "-"
        ));

        let batch = Cli::try_parse_from([
            "klang",
            "batch",
            "--label",
            "Duck music",
            "--expected-revision",
            "5",
            "[]",
        ])
        .unwrap();
        assert!(matches!(
            batch.command,
            Some(Command::Batch {
                expected_revision: Some(5),
                operations: Some(_),
                ..
            })
        ));

        assert_eq!(parse_source_env("agent").unwrap(), ClientSource::Agent);
        assert!(parse_source_env("bogus").is_err());
    }

    #[test]
    fn parses_config_autoeq_and_easyeffects_migration_commands() {
        let cfg_export =
            Cli::try_parse_from(["klang", "config", "export", "--out", "backup.toml"]).unwrap();
        assert!(matches!(
            cfg_export.command,
            Some(Command::Config {
                action: ConfigCommand::Export { out: Some(_) }
            })
        ));

        let cfg_import = Cli::try_parse_from([
            "klang",
            "config",
            "import",
            "backup.toml",
            "--mode",
            "replace",
            "--no-reload",
        ])
        .unwrap();
        assert!(matches!(
            cfg_import.command,
            Some(Command::Config {
                action: ConfigCommand::Import {
                    mode: ImportModeArg::Replace,
                    no_reload: true,
                    ..
                }
            })
        ));

        let autoeq_in = Cli::try_parse_from([
            "klang",
            "dsp",
            "import-autoeq",
            "phones",
            "hd650.txt",
            "--save-preset",
            "hd650",
        ])
        .unwrap();
        assert!(matches!(
            autoeq_in.command,
            Some(Command::Dsp {
                action: DspCommand::ImportAutoeq {
                    save_preset: Some(_),
                    ..
                }
            })
        ));

        let ee_all = Cli::try_parse_from([
            "klang",
            "migrate",
            "easyeffects",
            "all",
            "--profile",
            "ee-migrated",
            "--load",
        ])
        .unwrap();
        assert!(matches!(
            ee_all.command,
            Some(Command::Migrate {
                action: MigrateCommand::Easyeffects {
                    action: EasyEffectsMigrateCommand::All { load: true, .. }
                }
            })
        ));

        let eng_info = Cli::try_parse_from(["klang", "engine", "info"]).unwrap();
        assert!(matches!(
            eng_info.command,
            Some(Command::Engine {
                action: EngineCommand::Info
            })
        ));

        let eng_restart = Cli::try_parse_from(["klang", "engine", "restart", "--no-wait"]).unwrap();
        assert!(matches!(
            eng_restart.command,
            Some(Command::Engine {
                action: EngineCommand::Restart { no_wait: true }
            })
        ));
    }

    #[test]
    fn parses_profile_lease_commands() {
        let prof_hold = Cli::try_parse_from([
            "klang",
            "profile",
            "hold",
            "gaming",
            "--priority",
            "-10",
            "--owner",
            "steam",
            "--ttl-secs",
            "90",
            "--",
            "gamemoderun",
            "--verbose",
            "echo",
            "hi",
        ])
        .unwrap();
        assert!(matches!(
            prof_hold.command,
            Some(Command::Profile {
                action: ProfileCommand::Hold {
                    ref profile,
                    ref owner,
                    priority: -10,
                    ttl_secs: 90,
                    ref command,
                }
            }) if profile == "gaming"
                && owner == "steam"
                && command == &["gamemoderun", "--verbose", "echo", "hi"]
        ));

        let prof_watch = Cli::try_parse_from([
            "klang",
            "profile",
            "watch",
            "--config-dir",
            "/tmp/klang-cfg",
        ])
        .unwrap();
        assert!(matches!(
            prof_watch.command,
            Some(Command::Profile {
                action: ProfileCommand::Watch {
                    config_dir: Some(_)
                }
            })
        ));
    }
}
