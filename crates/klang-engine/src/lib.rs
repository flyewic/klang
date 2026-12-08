//! Headless daemon engine composing PipeWire, inline DSP, configuration, protocol, and unified undo/redo.

mod engine;
mod state;

#[cfg(test)]
mod tests;

pub use engine::{DispatchOutcome, KlangEngine};
pub use state::EngineState;

/// Returns a summary of the core subsystem identifiers wired into `klang-engine`.
pub fn engine_banner() -> (&'static str, &'static str, &'static str, u32, usize) {
    let effects = klang_effects::EffectRegistry::with_builtins()
        .descriptors()
        .len();
    (
        klang_protocol::PROTOCOL_VERSION,
        klang_config::CONFIG_DIR_NAME,
        klang_pw::MANAGED_PROPERTY,
        klang_dsp::DEFAULT_SAMPLE_RATE_HZ,
        effects,
    )
}
