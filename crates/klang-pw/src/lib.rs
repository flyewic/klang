//! PipeWire backend (`pipewire-rs`), WirePlumber-safe metadata routing, and deterministic mock backend.

/// PipeWire node property marking nodes created and owned by `klangd`.
pub const MANAGED_PROPERTY: &str = "klang.managed";
