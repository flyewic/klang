//! Headless daemon engine composing PipeWire, inline DSP, configuration, protocol, and unified undo/redo.

mod engine;
mod state;
mod telemetry;

#[cfg(test)]
mod tests;

pub use engine::{
    DispatchOutcome, KlangEngine, inspect_external_dsp_plugin_params, list_external_dsp_plugins,
};
pub use state::{EngineState, StreamTargetRecord};
pub use telemetry::{TelemetryHub, TelemetrySample};

/// Summary of the core subsystem identifiers wired into `klang-engine`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EngineBanner {
    /// Wire protocol version string.
    pub protocol: &'static str,
    /// Configuration directory name.
    pub config_dir: &'static str,
    /// PipeWire property marking Klang-managed nodes.
    pub managed_property: &'static str,
    /// Default DSP sample rate in Hz.
    pub sample_rate_hz: u32,
    /// Number of built-in DSP effects registered.
    pub builtin_effects: usize,
}

/// Returns a summary of the core subsystem identifiers wired into `klang-engine`.
pub fn engine_banner() -> EngineBanner {
    let builtin_effects = klang_effects::EffectRegistry::with_builtins()
        .descriptors()
        .len();
    EngineBanner {
        protocol: klang_protocol::PROTOCOL_VERSION,
        config_dir: klang_config::CONFIG_DIR_NAME,
        managed_property: klang_pw::MANAGED_PROPERTY,
        sample_rate_hz: klang_dsp::DEFAULT_SAMPLE_RATE_HZ,
        builtin_effects,
    }
}
