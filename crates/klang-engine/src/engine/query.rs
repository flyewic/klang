//! Read-only status, snapshot, and active stream query builders.

use std::collections::{BTreeMap, HashMap};

use klang_protocol::{
    AppStreamInfo, AudioStatus, DaemonSnapshot, DspSlot, NodeId, NodeInfo, ProfileSummary,
    RpcError, StreamDirection,
};
use klang_pw::{GraphSnapshot, MediaClass};

use super::KlangEngine;
use super::convert::{build_port_counts, convert_link, convert_node, map_pw_err};

impl KlangEngine {
    pub(super) fn build_status(&self) -> Result<AudioStatus, RpcError> {
        let snap = self.backend.snapshot().map_err(map_pw_err)?;
        Ok(self.build_status_from_snap(&snap))
    }

    pub(super) fn build_status_from_snap(&self, snap: &GraphSnapshot) -> AudioStatus {
        AudioStatus {
            pipewire_connected: self.backend.is_live(),
            sample_rate: snap.sample_rate,
            quantum: snap.quantum,
            latency_ms: snap.latency_ms(),
            xruns: self.backend.xrun_count(),
            dsp_cpu_percent: self.total_dsp_cpu_percent(),
            active_profile: self.state.active_profile.clone(),
            revision: self.revision,
        }
    }

    pub(super) fn build_snapshot(&self) -> Result<DaemonSnapshot, RpcError> {
        let snap = self.backend.snapshot().map_err(map_pw_err)?;
        let profiles = self
            .store
            .list_profiles()
            .unwrap_or_default()
            .into_iter()
            .map(|name| ProfileSummary {
                active: self.state.active_profile.as_deref() == Some(name.as_str()),
                name,
            })
            .collect();
        let port_counts = build_port_counts(&snap.ports);
        let effective_chains = self.effective_device_chains(&snap);
        Ok(DaemonSnapshot {
            revision: self.revision,
            status: self.build_status_from_snap(&snap),
            nodes: snap
                .nodes
                .iter()
                .map(|n| Self::node_info(n, &port_counts, &effective_chains))
                .collect(),
            links: snap.links.iter().map(convert_link).collect(),
            virtual_nodes: self.state.virtual_nodes.clone(),
            apps: self.collect_apps(&snap),
            rules: self.state.rules.clone(),
            profiles,
            default_sink: snap.default_sink.map(|id| NodeId(id.0)),
            default_source: snap.default_source.map(|id| NodeId(id.0)),
        })
    }

    /// Converts a PipeWire node, attaching its effective device FX chain for hardware sinks and
    /// sources (profile `[[device_fx]]` taking precedence over `[devices.<alias>]`).
    pub(super) fn node_info(
        n: &klang_pw::PwNode,
        port_counts: &HashMap<klang_pw::NodeId, (usize, usize)>,
        effective_chains: &BTreeMap<String, Vec<DspSlot>>,
    ) -> NodeInfo {
        let mut info = convert_node(n, port_counts);
        if matches!(
            n.media_class,
            MediaClass::AudioSink | MediaClass::AudioSource
        ) && let Some(chain) = effective_chains.get(&n.name)
        {
            info.dsp_chain.clone_from(chain);
        }
        info
    }

    pub(super) fn collect_apps(&self, snap: &GraphSnapshot) -> Vec<AppStreamInfo> {
        snap.nodes
            .iter()
            .filter(|n| {
                matches!(
                    n.media_class,
                    MediaClass::StreamOutputAudio | MediaClass::StreamInputAudio
                )
            })
            .map(|n| {
                let target_node_id = if n.media_class == MediaClass::StreamInputAudio {
                    snap.links
                        .iter()
                        .find(|l| l.input_node == n.id)
                        .map(|l| NodeId(l.output_node.0))
                } else {
                    snap.links
                        .iter()
                        .find(|l| l.output_node == n.id)
                        .map(|l| NodeId(l.input_node.0))
                };
                let target_virtual_id = target_node_id.and_then(|tid| {
                    self.state
                        .virtual_nodes
                        .iter()
                        .find(|v| v.node_id == Some(tid))
                        .map(|v| v.id.clone())
                });
                let direction = if n.media_class == MediaClass::StreamInputAudio {
                    StreamDirection::StreamIn
                } else {
                    StreamDirection::StreamOut
                };
                AppStreamInfo {
                    node_id: NodeId(n.id.0),
                    app_name: n.application_name.clone().unwrap_or_else(|| n.name.clone()),
                    direction,
                    media_name: n.media_name.clone(),
                    binary: n.binary.clone(),
                    media_role: n.media_role.clone(),
                    gain_db: n.gain_db,
                    muted: n.muted,
                    pid: n.pid,
                    icon_name: n.icon_name.clone(),
                    target_node_id,
                    target_virtual_id,
                }
            })
            .collect()
    }
}
