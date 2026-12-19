//! Native real-time CLAP and LV2 plugin host implementing [`klang_dsp::ExternalPluginHost`].
//!
//! Uses safe Rust wrappers (`clack-host` + `clack-extensions` for CLAP, `livi` for LV2)
//! behind [`klang_dsp::ExternalPluginHost`] and [`klang_dsp::ExternalAudioProcessor`].

mod audio;
mod clap_host;
mod isolated;
mod lv2_host;

pub use isolated::{IsolatedPluginHost, run_dsp_worker, run_dsp_worker_with_host};

use klang_dsp::{
    ExternalAudioProcessor, ExternalParamDescriptor, ExternalPluginDescriptor, ExternalPluginError,
    ExternalPluginFormat, ExternalPluginHost, ExternalPluginState, discover_external_dsp_plugins,
};

use self::clap_host::ClapHost;
use self::lv2_host::Lv2Host;

/// Native CLAP and LV2 plugin host wired into `klangd`.
#[derive(Debug)]
pub struct NativePluginHost {
    clap: ClapHost,
    lv2: Lv2Host,
}

impl Default for NativePluginHost {
    fn default() -> Self {
        Self::new()
    }
}

impl NativePluginHost {
    /// Creates a new [`NativePluginHost`] backed by `clack-host` (CLAP) and `livi` (LV2).
    pub fn new() -> Self {
        Self {
            clap: ClapHost::new(),
            lv2: Lv2Host::new(),
        }
    }
}

impl ExternalPluginHost for NativePluginHost {
    fn discover(&self) -> Vec<ExternalPluginDescriptor> {
        // Pure-Rust bundle/URI discovery without loading native libraries so in-process and
        // isolated hosts report identical plugin identifiers.
        discover_external_dsp_plugins()
    }

    fn inspect_params(
        &self,
        format: ExternalPluginFormat,
        plugin_id: &str,
    ) -> Result<Vec<ExternalParamDescriptor>, ExternalPluginError> {
        match format {
            ExternalPluginFormat::Clap => self.clap.inspect_params(plugin_id),
            ExternalPluginFormat::Lv2 => Lv2Host::inspect_params(plugin_id),
        }
    }

    fn instantiate(
        &self,
        state: &ExternalPluginState,
        sample_rate_hz: f32,
        max_block_size: usize,
    ) -> Result<Box<dyn ExternalAudioProcessor>, ExternalPluginError> {
        match state.format {
            ExternalPluginFormat::Clap => {
                self.clap.instantiate(state, sample_rate_hz, max_block_size)
            }
            ExternalPluginFormat::Lv2 => {
                self.lv2.instantiate(state, sample_rate_hz, max_block_size)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn native_host_reports_typed_errors_for_missing_and_invalid_plugins() {
        let host = NativePluginHost::new();
        let clap_err = host
            .inspect_params(ExternalPluginFormat::Clap, "com.klang.nonexistent")
            .unwrap_err();
        assert!(matches!(clap_err, ExternalPluginError::NotFound(_)));

        let nul_err = host
            .inspect_params(ExternalPluginFormat::Clap, "bad\0id")
            .unwrap_err();
        assert!(matches!(nul_err, ExternalPluginError::InvalidId(_)));

        let lv2_err = host
            .inspect_params(
                ExternalPluginFormat::Lv2,
                "http://klang.invalid/nonexistent",
            )
            .unwrap_err();
        assert!(matches!(lv2_err, ExternalPluginError::NotFound(_)));
    }

    #[test]
    fn native_and_isolated_discovery_report_identical_ids() {
        let native = NativePluginHost::new();
        let isolated = IsolatedPluginHost::new(PathBuf::from("/nonexistent"), Vec::new());
        assert_eq!(native.discover(), isolated.discover());
    }
}
