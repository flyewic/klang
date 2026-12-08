//! Clap CLI command and argument definitions for `klang`.

use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};
use klang_protocol::{
    ClientSource, EventTopic, NodeKind, RuleMatchField, ToggleAction, VirtualNodeKind,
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
        /// Read JSON operations array from a file instead of positional arg or stdin.
        #[arg(long, conflicts_with = "operations")]
        file: Option<PathBuf>,
        /// Inline JSON array of `{"method": "...", "params": {...}}` operations (reads stdin if omitted).
        operations: Option<String>,
    },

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
    /// List persistent auto-routing rules.
    Rules,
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum SourceArg {
    Cli,
    Agent,
    Gui,
    Control,
    Script,
}

impl From<SourceArg> for ClientSource {
    fn from(value: SourceArg) -> Self {
        match value {
            SourceArg::Cli => Self::Cli,
            SourceArg::Agent => Self::Agent,
            SourceArg::Gui => Self::Gui,
            SourceArg::Control => Self::Control,
            SourceArg::Script => Self::Script,
        }
    }
}

/// Parses a `KLANG_SOURCE` environment variable string into a [`ClientSource`].
pub(crate) fn parse_source_env(raw: &str) -> anyhow::Result<ClientSource> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "cli" => Ok(ClientSource::Cli),
        "agent" => Ok(ClientSource::Agent),
        "gui" => Ok(ClientSource::Gui),
        "control" => Ok(ClientSource::Control),
        "script" => Ok(ClientSource::Script),
        other => anyhow::bail!(
            "invalid KLANG_SOURCE {other:?}; expected one of: cli, agent, gui, control, script"
        ),
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum NodeKindArg {
    Sink,
    Source,
    StreamOut,
    StreamIn,
    VirtualSink,
    VirtualSource,
}

impl From<NodeKindArg> for NodeKind {
    fn from(value: NodeKindArg) -> Self {
        match value {
            NodeKindArg::Sink => Self::Sink,
            NodeKindArg::Source => Self::Source,
            NodeKindArg::StreamOut => Self::StreamOut,
            NodeKindArg::StreamIn => Self::StreamIn,
            NodeKindArg::VirtualSink => Self::VirtualSink,
            NodeKindArg::VirtualSource => Self::VirtualSource,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum VirtualKindArg {
    Sink,
    Source,
}

impl From<VirtualKindArg> for VirtualNodeKind {
    fn from(value: VirtualKindArg) -> Self {
        match value {
            VirtualKindArg::Sink => Self::Sink,
            VirtualKindArg::Source => Self::Source,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum ToggleArg {
    On,
    Off,
    Toggle,
}

impl From<ToggleArg> for ToggleAction {
    fn from(value: ToggleArg) -> Self {
        match value {
            ToggleArg::On => Self::Enable,
            ToggleArg::Off => Self::Disable,
            ToggleArg::Toggle => Self::Toggle,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum RuleFieldArg {
    Binary,
    AppName,
    MediaRole,
}

impl From<RuleFieldArg> for RuleMatchField {
    fn from(value: RuleFieldArg) -> Self {
        match value {
            RuleFieldArg::Binary => Self::Binary,
            RuleFieldArg::AppName => Self::AppName,
            RuleFieldArg::MediaRole => Self::MediaRole,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum TopicArg {
    Graph,
    Virtual,
    Route,
    Mixer,
    Dsp,
    Profile,
    History,
    Status,
}

impl From<TopicArg> for EventTopic {
    fn from(value: TopicArg) -> Self {
        match value {
            TopicArg::Graph => Self::Graph,
            TopicArg::Virtual => Self::Virtual,
            TopicArg::Route => Self::Route,
            TopicArg::Mixer => Self::Mixer,
            TopicArg::Dsp => Self::Dsp,
            TopicArg::Profile => Self::Profile,
            TopicArg::History => Self::History,
            TopicArg::Status => Self::Status,
        }
    }
}

/// Returns all [`EventTopic`] variants for `klang watch` with no explicit filter.
pub(crate) fn all_topics() -> Vec<EventTopic> {
    vec![
        EventTopic::Graph,
        EventTopic::Virtual,
        EventTopic::Route,
        EventTopic::Mixer,
        EventTopic::Dsp,
        EventTopic::Profile,
        EventTopic::History,
        EventTopic::Status,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
