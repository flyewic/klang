use klang_protocol::MidiCaptureEvent;

use super::*;

#[test]
fn auto_save_toggle_is_optimistic_and_queued() {
    let mut state = UiState::demo_console();
    state.push_command(UiCommand::SetAutoSave(false));
    assert_eq!(state.settings.as_ref().map(|s| s.auto_save), Some(false));
    assert!(matches!(
        state.drain_commands().as_slice(),
        [UiCommand::SetAutoSave(false)]
    ));

    // Without settings from `klangd` there is nothing to flip, but the request still goes.
    state.settings = None;
    state.push_command(UiCommand::SetAutoSave(true));
    assert!(state.settings.is_none());
    assert_eq!(state.drain_commands().len(), 1);
}

#[test]
fn rename_commits_trimmed_changes_and_skips_empty_or_unchanged_names() {
    let mut state = UiState::demo_console();
    state.begin_rename("comms");
    assert_eq!(
        state.renaming.as_ref().map(|r| r.draft.as_str()),
        Some("Comms")
    );

    if let Some(r) = &mut state.renaming {
        "  Voice chat ".clone_into(&mut r.draft);
    }
    state.commit_rename();
    assert!(state.renaming.is_none());
    assert_eq!(
        state.drain_commands(),
        [UiCommand::RenameVirtual {
            id: "comms".to_owned(),
            label: "Voice chat".to_owned(),
        }]
    );
    assert!(
        state
            .virtual_nodes
            .iter()
            .any(|v| v.id == "comms" && v.label == "Voice chat")
    );

    for draft in ["   ", "Voice chat"] {
        state.begin_rename("comms");
        if let Some(r) = &mut state.renaming {
            draft.clone_into(&mut r.draft);
        }
        state.commit_rename();
        assert_eq!(state.drain_commands(), []);
    }

    state.begin_rename("comms");
    state.cancel_rename();
    assert!(state.renaming.is_none());
    assert_eq!(state.drain_commands(), []);
}

#[test]
fn demo_links_are_channel_matched_and_reference_real_ports() {
    let state = UiState::demo_console();
    let port_ids: HashSet<PortId> = state.ports.iter().map(|p| p.id).collect();
    assert_ne!(state.links.len(), 0);
    for l in &state.links {
        assert!(port_ids.contains(&l.output_port), "{l:?}");
        assert!(port_ids.contains(&l.input_port), "{l:?}");
    }
    // Mono mic fans out to both channels of the virtual Mic source.
    assert_eq!(
        state
            .links
            .iter()
            .filter(|l| l.output_node == NodeId(2) && l.input_node == NodeId(104))
            .count(),
        2
    );
}

#[test]
fn hardware_devices_get_short_labels_in_order() {
    let state = UiState::demo_console();
    let outs = state.hardware_outputs();
    assert_eq!(outs.len(), 2);
    assert_eq!(outs[0].short, "A1");
    assert_eq!(outs[1].node.label, "Speakers");
    assert_eq!(state.hardware_inputs()[0].short, "I1");
}

#[test]
fn optimistic_updates_apply_gain_pan_and_effect_edits() {
    let mut state = UiState::demo_console();
    state.push_command(UiCommand::SetGain {
        target: "music".to_owned(),
        gain_db: -12.0,
    });
    state.push_command(UiCommand::SetPan {
        target: "music".to_owned(),
        pan: 0.5,
    });
    state.push_command(UiCommand::UpdateEffect {
        target: "comms".to_owned(),
        slot_id: "comp-1".to_owned(),
        effect: DspEffectParams::Limiter {
            ceiling_db: Decibels::ZERO,
            release_ms: 10.0,
        },
    });
    let music = state
        .virtual_nodes
        .iter()
        .find(|v| v.id == "music")
        .unwrap();
    assert!((music.gain_db.get() + 12.0).abs() < 1e-6);
    assert!((music.pan.get() - 0.5).abs() < 1e-6);
    let comms = state
        .virtual_nodes
        .iter()
        .find(|v| v.id == "comms")
        .unwrap();
    assert!(matches!(
        comms.dsp_chain[0].effect,
        DspEffectParams::Limiter { .. }
    ));
    assert_eq!(state.drain_commands().len(), 3);
}

#[test]
fn device_fx_drawer_targets_the_device_and_returns_to_channels() {
    let mut state = UiState::demo_console();
    state.open_device_fx("alsa_output.usb-sennheiser");
    let target = state
        .fx_target()
        .map(|t| (t.id.to_owned(), t.dsp_chain.len()));
    assert_eq!(target, Some(("alsa_output.usb-sennheiser".to_owned(), 1)));
    assert_eq!(state.fft_node_id, Some(NodeId(1)));

    state.push_command(UiCommand::UpdateEffect {
        target: "alsa_output.usb-sennheiser".to_owned(),
        slot_id: "hp-eq".to_owned(),
        effect: DspEffectParams::Limiter {
            ceiling_db: Decibels::ZERO,
            release_ms: 50.0,
        },
    });
    let device = state.nodes.iter().find(|n| n.id == NodeId(1));
    assert!(device.is_some_and(|n| matches!(
        n.dsp_chain.first().map(|s| &s.effect),
        Some(DspEffectParams::Limiter { .. })
    )));

    // Selecting a channel moves the open drawer to that channel.
    state.select_virtual("desktop");
    assert_eq!(state.fx_device, None);
    assert_eq!(state.fx_target().map(|t| t.id), Some("desktop"));
    assert!(state.dsp_drawer_open);

    // A device that disappears closes its drawer.
    state.open_device_fx("alsa_output.usb-sennheiser");
    let snap = DaemonSnapshot {
        revision: state.revision,
        status: klang_protocol::AudioStatus {
            pipewire_connected: true,
            sample_rate: 48_000,
            quantum: 256,
            latency_ms: 5.3,
            xruns: 0,
            dsp_cpu_percent: 0.0,
            active_profile: None,
            revision: state.revision,
        },
        nodes: state
            .nodes
            .iter()
            .filter(|n| n.id != NodeId(1))
            .cloned()
            .collect(),
        links: Vec::new(),
        virtual_nodes: state.virtual_nodes.clone(),
        apps: Vec::new(),
        rules: Vec::new(),
        profiles: Vec::new(),
        default_sink: None,
        default_source: None,
    };
    state.apply_snapshot(snap);
    assert_eq!(state.fx_device, None);
    assert!(!state.dsp_drawer_open);
}

#[test]
fn plugin_library_filters_by_format_and_search() {
    let mut state = UiState::demo_console();
    let total = state.plugins.plugins().len();
    assert_eq!(state.plugins.visible().count(), total);
    state.plugins.filter = FormatFilter::Clap;
    assert!(
        state
            .plugins
            .visible()
            .all(|p| p.format == DspPluginFormat::Clap)
    );
    state.plugins.filter = FormatFilter::All;
    "calf studio".clone_into(&mut state.plugins.query);
    assert_eq!(state.plugins.visible().count(), 2);
    "COMPRESSOR_STEREO".clone_into(&mut state.plugins.query);
    assert_eq!(state.plugins.visible().count(), 1);
    assert_eq!(
        state
            .plugins
            .display_name(DspPluginFormat::Clap, "com.example.missing/thing"),
        "thing"
    );
}

#[test]
fn plugin_scan_requests_once_and_rescans_keep_the_list() {
    let mut state = UiState::demo_console();
    state.plugins = PluginLibrary::default();
    state.ensure_plugin_scan();
    state.ensure_plugin_scan();
    assert_eq!(state.drain_commands(), vec![UiCommand::ScanPlugins]);
    assert!(state.plugins.scanning);

    let info = DspPluginInfo {
        id: "b".to_owned(),
        name: "Beta".to_owned(),
        format: DspPluginFormat::Lv2,
        bundle_path: "/b.lv2".to_owned(),
        vendor: None,
        version: None,
    };
    let alpha = DspPluginInfo {
        id: "a".to_owned(),
        name: "alpha".to_owned(),
        ..info.clone()
    };
    state.apply_plugin_scan(Ok(vec![info, alpha]));
    assert!(!state.plugins.scanning);
    let names: Vec<_> = state
        .plugins
        .plugins()
        .iter()
        .map(|p| p.name.as_str())
        .collect();
    assert_eq!(names, ["alpha", "Beta"]);
    assert_eq!(
        state.plugins.selected.as_ref().map(|k| k.id.as_str()),
        Some("a")
    );

    state.push_command(UiCommand::ScanPlugins);
    state.apply_plugin_scan(Err("boom".to_owned()));
    assert_eq!(
        state.plugins.plugins().len(),
        2,
        "a failed rescan keeps the list"
    );
    assert!(state.toast.as_deref().is_some_and(|t| t.contains("boom")));

    state.reset_plugin_cache();
    assert!(matches!(state.plugins.scan(), Fetch::Idle));
}

#[test]
fn plugin_params_are_requested_once_and_usages_found() {
    let mut state = UiState::demo_console();
    state.drain_commands();
    state.request_plugin_params(DspPluginFormat::Clap, "in.lsp-plug.gate_stereo");
    state.request_plugin_params(DspPluginFormat::Clap, "in.lsp-plug.gate_stereo");
    assert_eq!(state.drain_commands().len(), 1);

    // The drawer on the demo's Dragonfly slot already has cached params: no request.
    state.open_fx("music", 0);
    state.drain_commands();
    state.ensure_fx_plugin_params();
    assert_eq!(state.drain_commands().len(), 0);

    let key = PluginKey {
        format: DspPluginFormat::Lv2,
        id: "urn:dragonfly:room".to_owned(),
    };
    let usages = state.plugin_usages(&key);
    assert_eq!(usages.len(), 1);
    assert_eq!((usages[0].target.as_str(), usages[0].slot), ("music", 0));

    state.browse_plugins("mic");
    assert_eq!(state.view, ActiveView::Plugins);
    assert_eq!(state.plugins.insert_target.as_deref(), Some("mic"));
}

#[test]
fn midi_commands_update_state_optimistically() {
    let mut state = UiState::demo_console();
    state.push_command(UiCommand::SetMidiPortEnabled {
        port_id: "24:0".to_owned(),
        enabled: true,
    });
    assert!(state.midi.ports.iter().all(|p| p.enabled));

    let mut b = state.midi.bindings[0].clone();
    b.enabled = false;
    state.push_command(UiCommand::UpdateMidiBinding(b));
    assert!(!state.midi.bindings[0].enabled);

    state.push_command(UiCommand::StartMidiLearn {
        binding_id: Some("midi-2".to_owned()),
        action: None,
    });
    state.push_command(UiCommand::RemoveMidiBinding {
        id: "midi-2".to_owned(),
    });
    assert!(state.midi.learning.is_none());
    assert!(
        state
            .midi
            .bindings
            .iter()
            .all(|binding| binding.id != "midi-2")
    );

    state.push_command(UiCommand::SetMidiDeadband(40));
    assert_eq!(state.midi.idle_deadband, 16);
    assert_eq!(state.drain_commands().len(), 5);
}

#[test]
fn midi_rename_commits_label_and_clears_empty_names() {
    let mut state = UiState::demo_console();
    state.begin_midi_rename("midi-1");
    assert!(state.editing_text());
    if let Some(r) = &mut state.midi_renaming {
        "  Mic ".clone_into(&mut r.draft);
    }
    state.commit_midi_rename();
    assert_eq!(state.midi.bindings[0].label.as_deref(), Some("Mic"));

    state.begin_midi_rename("midi-1");
    if let Some(r) = &mut state.midi_renaming {
        r.draft.clear();
    }
    state.commit_midi_rename();
    assert_eq!(state.midi.bindings[0].label, None);
    assert_eq!(state.drain_commands().len(), 2);
}

#[test]
fn selecting_another_strip_resets_drawer_slot() {
    let mut state = UiState::demo_console();
    state.select_virtual_for_dsp("mic");
    state.selected_dsp_slot = 3;
    state.select_virtual("desktop");
    assert_eq!(state.selected_dsp_slot, 0);
    assert!(state.dsp_drawer_open);
    assert_eq!(state.fft_node_id, Some(NodeId(101)));
}

#[test]
fn start_midi_learn_clears_active_surface_capture() {
    let mut state = UiState::demo_console();
    state.midi_ui.walking = true;
    state.midi_ui.rewalking = true;
    state.push_command(UiCommand::StartMidiCapture {
        surface_id: "sz-minicontrol".to_owned(),
        control_id: Some("knob-1".to_owned()),
    });
    assert!(state.midi.capture.is_some());
    assert!(state.midi.learning.is_none());

    state.push_command(UiCommand::StartMidiLearn {
        binding_id: Some("midi-1".to_owned()),
        action: None,
    });
    assert!(state.midi.capture.is_none());
    assert!(state.midi.learning.is_some());
    assert!(!state.midi_ui.walking);
    assert!(!state.midi_ui.rewalking);

    // The symmetric path: starting a capture cancels an in-progress learn.
    state.push_command(UiCommand::CancelMidiLearn);
    assert!(state.midi.learning.is_none());
    state.push_command(UiCommand::StartMidiLearn {
        binding_id: None,
        action: None,
    });
    state.push_command(UiCommand::StartMidiCapture {
        surface_id: "sz-minicontrol".to_owned(),
        control_id: None,
    });
    assert!(state.midi.learning.is_none());
    assert!(state.midi.capture.is_some());
    state.push_command(UiCommand::CancelMidiCapture);
    assert!(state.midi.capture.is_none());
    assert!(!state.midi_ui.walking);
    assert!(!state.midi_ui.rewalking);
}

fn capture_event(
    state: &UiState,
    surface_id: &str,
    control_id: &str,
    seq: u64,
) -> MidiCaptureEvent {
    use klang_protocol::MidiDetectedControl;

    let control = state
        .midi
        .surfaces
        .iter()
        .find(|s| s.id == surface_id)
        .and_then(|s| s.control(control_id))
        .expect("captured control exists");
    MidiCaptureEvent {
        seq,
        surface_id: surface_id.to_owned(),
        control_id: control_id.to_owned(),
        detected: MidiDetectedControl {
            matcher: control.matcher.expect("demo control has a matcher"),
            kind: control.kind,
            input: control.input,
        },
    }
}

#[test]
fn rewalk_on_fully_learned_surface_advances_and_wraps_in_walk_order() {
    let mut state = UiState::demo_console();
    let mut surface = state.midi.surfaces[0].clone();
    for control in &mut surface.controls {
        control.confirmed = true;
    }
    state.midi.surfaces[0] = surface.clone();
    assert!(surface.controls.iter().all(|c| c.confirmed));
    let order: Vec<String> = walk_order(&surface).iter().map(|c| c.id.clone()).collect();
    let first = order[0].clone();
    let second = order[1].clone();
    let last = order[order.len() - 1].clone();
    assert!(order.len() > 2);

    state.midi_ui.surface = Some(surface.id.clone());
    state.midi_ui.walking = true;
    state.midi_ui.rewalking = true;
    state.midi.capture = Some(MidiCaptureState {
        surface_id: surface.id.clone(),
        control_id: Some(first.clone()),
    });
    state.drain_commands();

    // After the first learned control captures, re-walk moves to the next one in walk order.
    state.midi.capture = None;
    state.midi.last_capture = Some(capture_event(&state, &surface.id, &first, 1));
    state.apply_midi(state.midi.clone());
    assert!(state.midi_ui.walking);
    assert!(state.midi_ui.rewalking);
    assert_eq!(
        state
            .midi
            .capture
            .as_ref()
            .and_then(|c| c.control_id.as_deref()),
        Some(second.as_str())
    );
    assert!(matches!(
        state.drain_commands().as_slice(),
        [UiCommand::StartMidiCapture { control_id: Some(id), .. }] if id == &second
    ));

    // Capturing the last control wraps back to the first, even though all are confirmed.
    state.midi.capture = None;
    state.midi.last_capture = Some(capture_event(&state, &surface.id, &last, 2));
    state.apply_midi(state.midi.clone());
    assert_eq!(
        state
            .midi
            .capture
            .as_ref()
            .and_then(|c| c.control_id.as_deref()),
        Some(first.as_str())
    );
}

#[test]
fn initial_walk_still_skips_learned_controls_and_stops_when_all_learned() {
    let mut state = UiState::demo_console();
    let mut surface = state.midi.surfaces[0].clone();
    let order: Vec<String> = walk_order(&surface).iter().map(|c| c.id.clone()).collect();
    for control in &mut surface.controls {
        control.confirmed = control.id == order[0] || control.id == order[2];
    }
    let first_unconfirmed = order[1].clone();
    let next_unconfirmed = order[3].clone();
    state.midi.surfaces[0] = surface.clone();
    state.midi_ui.surface = Some(surface.id.clone());
    state.midi_ui.walking = true;
    state.midi_ui.rewalking = false;
    state.drain_commands();

    state.midi.capture = None;
    state.midi.last_capture = Some(capture_event(&state, &surface.id, &first_unconfirmed, 1));
    state.apply_midi(state.midi.clone());
    assert_eq!(
        state
            .midi
            .capture
            .as_ref()
            .and_then(|c| c.control_id.as_deref()),
        Some(next_unconfirmed.as_str())
    );

    // Mark every control learned and capture the last one: initial walking ends.
    for control in &mut state.midi.surfaces[0].controls {
        control.confirmed = true;
    }
    state.midi.capture = None;
    state.midi.last_capture = Some(capture_event(&state, &surface.id, &next_unconfirmed, 2));
    state.apply_midi(state.midi.clone());
    assert!(state.midi.capture.is_none());
    assert!(!state.midi_ui.walking);
    assert!(!state.midi_ui.rewalking);
}

#[test]
fn toast_seq_bumps_on_repeated_message_and_clear() {
    let mut state = UiState::default();
    assert_eq!(state.toast_seq(), 0);
    state.clear_toast();
    assert_eq!(state.toast_seq(), 0);

    state.set_toast("Disconnected");
    assert_eq!(state.toast.as_deref(), Some("Disconnected"));
    assert_eq!(state.toast_seq(), 1);

    // Re-emitting the same message still bumps toast_seq so a dismissed toast re-opens.
    state.set_toast("Disconnected");
    assert_eq!(state.toast_seq(), 2);

    state.clear_toast();
    assert_eq!(state.toast, None);
    assert_eq!(state.toast_seq(), 3);

    state.clear_toast();
    assert_eq!(state.toast_seq(), 3);
}
