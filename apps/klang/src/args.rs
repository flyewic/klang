//! Clap `ValueEnum` argument wrappers and protocol conversions for `klang`.

use clap::ValueEnum;
use klang_protocol::{
    ClientSource, DspPluginFormat, EasyEffectsDirection, EventTopic, NodeKind, RuleMatchField,
    SettingsImportMode, ToggleAction, VirtualNodeKind,
};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum DspPluginFormatArg {
    Clap,
    Lv2,
}

impl From<DspPluginFormatArg> for DspPluginFormat {
    fn from(value: DspPluginFormatArg) -> Self {
        match value {
            DspPluginFormatArg::Clap => Self::Clap,
            DspPluginFormatArg::Lv2 => Self::Lv2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum ImportModeArg {
    Merge,
    Replace,
}

impl From<ImportModeArg> for SettingsImportMode {
    fn from(value: ImportModeArg) -> Self {
        match value {
            ImportModeArg::Merge => Self::Merge,
            ImportModeArg::Replace => Self::Replace,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum EasyEffectsDirectionArg {
    Output,
    Input,
}

impl From<EasyEffectsDirectionArg> for EasyEffectsDirection {
    fn from(value: EasyEffectsDirectionArg) -> Self {
        match value {
            EasyEffectsDirectionArg::Output => Self::Output,
            EasyEffectsDirectionArg::Input => Self::Input,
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
    Midi,
    Services,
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
            TopicArg::Midi => Self::Midi,
            TopicArg::Services => Self::Services,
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
        EventTopic::Midi,
        EventTopic::Services,
    ]
}
