use cpui::{Context, Offscreen};
use cpui_test::{Harness, Role, Setup};

use super::*;

/// Runs `state` in a headless window of `width` × `height` in the default dark theme.
fn harness(state: UiState, width: u32, height: u32) -> Harness<KlangApp> {
    Harness::with(
        Setup::new().size(width, height).theme(dark_theme()),
        KlangApp::new(state),
    )
}

#[test]
fn renders_mixer_scene_headlessly_with_zero_idle_repaint() {
    let mut h = harness(UiState::demo_console(), 1280, 820);
    h.frame();
    let idle = h.frame();

    assert!(!idle.repaint && idle.damaged < 1.0);
    h.get(Role::Slider, "Desktop gain");
    h.get(Role::Slider, "Headphones gain");
    h.get(Role::Button, "Route Desktop to Headphones");
}

/// Whether any label in the tree is named `name`, as a shown tooltip is.
fn shows_label(h: &Harness<KlangApp>, name: &str) -> bool {
    h.all(Role::Label).iter().any(|l| l.name() == Some(name))
}

#[test]
fn rail_and_route_pills_explain_themselves_on_hover() {
    let mut h = harness(UiState::demo_console(), 1280, 820);
    h.hover(Role::Button, "Mixer");
    assert!(!shows_label(&h, "Mixer · Ctrl+1"));
    h.advance(std::time::Duration::from_secs(1));
    assert!(
        shows_label(&h, "Mixer · Ctrl+1"),
        "rail tooltip with shortcut"
    );

    // A routing pill only reads `A1`; its tooltip names the route.
    h.hover(Role::Button, "Route Desktop to Headphones");
    h.advance(std::time::Duration::from_secs(1));
    assert!(shows_label(&h, "Route Desktop to Headphones"));
}

#[test]
fn settings_tray_switch_shows_only_with_a_tray_and_saves_when_flipped() {
    let mut state = UiState::demo_console();
    state.view = ActiveView::Settings;
    let plain = harness(state.clone(), 1280, 1200);
    assert!(plain.find(Role::Switch, "Tray icon").is_none());

    state.tray.supported = true;
    let mut h2 = harness(state, 1280, 1200);
    h2.click(Role::Switch, "Tray icon");
    assert!(!h2.app.state.tray.enabled);
    assert_eq!(h2.app.state.local_requests, [LocalRequest::SaveGuiState]);

    // A desktop with no status icon host says so where the switch is.
    h2.app.state.local_requests.clear();
    h2.app.state.tray.enabled = true;
    h2.app.state.tray.unavailable = Some("no StatusNotifierWatcher".to_owned());
    h2.frame();
    assert!(h2.all(Role::Label).iter().any(|l| {
        l.name()
            .is_some_and(|n| n.contains("no StatusNotifierWatcher"))
    }));
}

#[test]
fn renders_all_registered_scenes_and_exports_png_and_tree() {
    let dir = tempfile::tempdir().unwrap();
    for &(scene, _) in SCENES {
        let png = dir.path().join(format!("{scene}.png"));
        let tree = dir.path().join(format!("{scene}.json"));
        render_scene(&SnapOptions {
            scene,
            theme: "dark",
            themes: None,
            width: 1024.0,
            height: 680.0,
            ui_scale: 1.0,
            snap_path: Some(&png),
            tree_path: Some(&tree),
        })
        .unwrap();
        assert!(png.metadata().unwrap().len() > 100);
        assert!(tree.metadata().unwrap().len() > 100);
    }

    // Verify dark, slate-dark, and light themes actually render distinct pixels.
    let light_png = dir.path().join("mixer_light.png");
    let slate_png = dir.path().join("mixer_slate.png");
    render_scene(&SnapOptions {
        scene: "mixer",
        theme: "light",
        themes: None,
        width: 1024.0,
        height: 680.0,
        ui_scale: 1.0,
        snap_path: Some(&light_png),
        tree_path: None,
    })
    .unwrap();
    render_scene(&SnapOptions {
        scene: "mixer",
        theme: "slate-dark",
        themes: None,
        width: 1024.0,
        height: 680.0,
        ui_scale: 1.0,
        snap_path: Some(&slate_png),
        tree_path: None,
    })
    .unwrap();
    let dark_bytes = std::fs::read(dir.path().join("mixer.png")).unwrap();
    let light_bytes = std::fs::read(&light_png).unwrap();
    let slate_bytes = std::fs::read(&slate_png).unwrap();
    assert_ne!(dark_bytes, light_bytes, "light theme must differ from dark");
    assert_ne!(
        dark_bytes, slate_bytes,
        "slate-dark theme must differ from dark"
    );
}

#[test]
fn settings_offers_backup_profile_import_and_easyeffects_migration() {
    let mut state = UiState::demo_console();
    state.view = ActiveView::Settings;
    state.demo_easyeffects();
    let h = harness(state, 1280, 2400);
    let named = |role: Role, name: &str| {
        h.all(role)
            .iter()
            .filter(|e| e.name() == Some(name))
            .count()
    };
    h.get(Role::Button, "Export…");
    // Settings import and profile import each have one.
    assert_eq!(named(Role::Button, "Import…"), 2);
    h.get(Role::Button, "Export streaming");
    h.get(Role::RadioGroup, "Import mode");
    h.get(Role::Button, "Apply Bass Boost to");
    h.get(Role::TextInput, "Migration profile name");
    h.get(Role::Switch, "Save effect presets");
    h.get(Role::Button, "Migrate");
}

#[test]
fn patchbay_effects_show_effect_nodes_eq_canvas_and_controls() {
    let mut state = UiState::demo_console();
    state.select_virtual_for_dsp("desktop");
    state.view = ActiveView::Patchbay;
    let h = harness(state, 1280, 820);
    h.get(Role::Image, "Parametric EQ response");
    h.get(Role::Button, "Close effects");
    // The chain is drawn as effect nodes in the graph.
    assert!(
        h.all(Role::Button)
            .iter()
            .any(|e| e.name() == Some("Param EQ effect"))
    );
}

/// Asserts the patchbay is panned to `want`.
#[track_caller]
fn assert_pan(h: &Harness<KlangApp>, want: (f32, f32)) {
    let pan = h.app.state.patchbay.pan;
    assert!(
        (pan.0 - want.0).abs() < 1e-3 && (pan.1 - want.1).abs() < 1e-3,
        "expected {want:?}, got {pan:?}"
    );
}

#[test]
fn patchbay_pans_by_background_drag_middle_drag_and_wheel_in_narrow_window() {
    let mut state = UiState::demo_console();
    state.view = ActiveView::Patchbay;
    // Narrow window where the right column of the patchbay is cut off without panning.
    let mut h = harness(state, 640, 520);
    assert_eq!(h.app.state.patchbay.pan, (0.0, 0.0));

    // Empty background drag near bottom-left of the canvas pans the map 1:1.
    let start = (320.0, 440.0);
    h.drag_at(start, (start.0 - 120.0, start.1 - 60.0));
    assert_pan(&h, (-120.0, -60.0));

    // Middle-button drag pans even when starting over a node card, without moving nodes.
    let positions_before = h.app.state.patchbay.positions.clone();
    let (mid_start, mid_end) = ((200.0, 180.0), (120.0, 210.0));
    h.ctx.input.pointer = Some(mid_start);
    (h.ctx.input.middle_pressed, h.ctx.input.middle_down) = (true, true);
    h.frame();
    h.ctx.input.pointer = Some(mid_end);
    h.ctx.input.middle_down = true;
    h.frame();
    h.ctx.input.middle_released = true;
    h.frame();
    assert_pan(&h, (-200.0, -30.0));
    assert_eq!(h.app.state.patchbay.positions, positions_before);

    // Shift + vertical wheel pans horizontally; plain vertical wheel pans vertically.
    h.hold_shift(true);
    h.scroll_at((300.0, 300.0), 0.0, 40.0);
    h.hold_shift(false);
    assert_pan(&h, (-240.0, -30.0));
    h.scroll_at((300.0, 300.0), 0.0, 25.0);
    assert_pan(&h, (-240.0, -55.0));

    // Wheel outside the canvas viewport (in the top bar) does not pan the patchbay.
    h.scroll_at((200.0, 12.0), 0.0, 50.0);
    assert_pan(&h, (-240.0, -55.0));
}

#[cfg(target_os = "linux")]
#[test]
fn client_side_chrome_renders_transparent_rounded_corners_on_linux() {
    let mut app = KlangApp::new(UiState::demo_console())
        .with_window_chrome(WindowChrome::ClientSide { minimize: true });
    let mut target = Offscreen::new_transparent(820.0, 540.0, 1.0).unwrap();
    let mut ctx = Context::new(dark_theme());
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);

    let snap = target.snapshot();
    let w = usize::try_from(snap.width).unwrap();
    let h = usize::try_from(snap.height).unwrap();
    let alpha = |x: usize, y: usize| snap.pixels[y * w + x].to_be_bytes()[0];
    assert_eq!(alpha(0, 0), 0, "top-left corner should be transparent");
    assert_eq!(alpha(w - 1, 0), 0, "top-right corner should be transparent");
    assert_eq!(
        alpha(0, h - 1),
        0,
        "bottom-left corner should be transparent"
    );
    assert_eq!(
        alpha(w - 1, h - 1),
        0,
        "bottom-right corner should be transparent"
    );
    assert_eq!(alpha(w / 2, h / 2), 255, "window interior should be opaque");
}

/// Renders `state` on a tall surface (so the whole Settings column fits) and returns its labels.
fn labels(state: UiState) -> Vec<String> {
    let mut app = KlangApp::new(state);
    let mut target = Offscreen::new(1280.0, 2800.0, 1.0).unwrap();
    let mut ctx = Context::new(dark_theme());
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    dump_tree(&ctx)
        .into_iter()
        .flat_map(|n| [n.label, n.value])
        .flatten()
        .collect()
}

fn engine_state(gui: &str, engine: &str) -> UiState {
    let mut state = UiState::demo_console();
    state.demo_engine(gui, engine);
    state
}

const PENDING: &str = "Klang 0.4.0 is installed, the engine is running 0.3.2.";

#[test]
fn engine_card_shows_build_details_and_restart() {
    let mut state = engine_state("0.3.2", "0.3.2");
    state.view = ActiveView::Settings;
    let labels = labels(state);
    let has = |label: &str| labels.iter().any(|l| l == label);
    for label in [
        "ENGINE",
        "klangd 0.3.2",
        "System package",
        "systemd",
        "3 h 12 min",
        "Restart engine",
        "Updated by your package manager (pacman, an AUR helper, ...).",
    ] {
        assert!(has(label), "missing {label:?} in {labels:?}");
    }
    assert!(!has(PENDING));
    assert!(!has("Dismiss"), "no banner without a pending restart");
    assert!(
        !has("Open releases page"),
        "package installs do not link releases"
    );
}

#[test]
fn manual_install_links_the_releases_page() {
    let mut state = engine_state("0.3.2", "0.3.2");
    state.view = ActiveView::Settings;
    if let Fetch::Ready(info) = &mut state.engine.info {
        info.install_source = klang_protocol::InstallSource::Manual;
        info.supervisor = klang_protocol::Supervisor::None;
    }
    let labels = labels(state);
    assert!(labels.iter().any(|l| l == "Open releases page"));
    assert!(labels.iter().any(|l| l == "Not supervised"));
    assert!(labels.iter().any(|l| l == "Manual install"));
}

#[test]
fn pending_restart_shows_banner_and_card_notice() {
    let mut state = engine_state("0.4.0", "0.3.2");
    state.view = ActiveView::Settings;
    let labels = labels(state);
    let notices = labels.iter().filter(|l| *l == PENDING).count();
    assert_eq!(
        notices, 2,
        "banner and Engine card both explain: {labels:?}"
    );
    assert!(labels.iter().any(|l| l == "Dismiss"));
    // Two buttons (banner and card) plus the card's row title.
    let restart = labels.iter().filter(|l| *l == "Restart engine").count();
    assert_eq!(restart, 3, "banner and card each offer a restart");
}

#[test]
fn dismissed_banner_stays_hidden_and_restarting_hides_it() {
    let mut dismissed = engine_state("0.4.0", "0.3.2");
    dismissed.dismiss_restart_banner();
    assert!(!labels(dismissed).iter().any(|l| l == PENDING));

    let mut restarting = engine_state("0.4.0", "0.3.2");
    restarting.push_command(UiCommand::RestartEngine);
    assert_eq!(restarting.drain_commands(), [UiCommand::RestartEngine]);
    restarting.view = ActiveView::Settings;
    let labels = labels(restarting);
    assert!(!labels.iter().any(|l| l == PENDING));
    assert!(labels.iter().any(|l| l.starts_with("Restarting engine...")));
}

#[test]
fn stale_gui_banner_asks_to_restart_klang_not_the_engine() {
    let labels = labels(engine_state("0.3.2", "0.4.0"));
    assert!(
        labels
            .iter()
            .any(|l| l.ends_with("Restart Klang to finish updating."))
    );
    assert!(!labels.iter().any(|l| l == "Restart engine"));
}

#[test]
fn channel_app_picker_floating_panel_lists_rules_active_installed_and_custom_builder() {
    let mut state = UiState::demo_console();
    state.channel_picker.open("comms");
    state.channel_picker.custom_open = true;
    state.channel_picker.custom_field = klang_protocol::RuleMatchField::MediaRole;
    state.channel_picker.custom_pattern = "Game".to_owned();

    let labels = labels(state);
    assert!(
        labels.iter().any(|l| l == "Apps · Comms"),
        "expected floating panel title: {labels:?}"
    );
    assert!(labels.iter().any(|l| l == "ACTIVE NOW"));
    assert!(labels.iter().any(|l| l == "INSTALLED APPS"));
    assert!(labels.iter().any(|l| l == "Steam"));
    assert!(labels.iter().any(|l| l == "Custom rule"));
    assert!(labels.iter().any(|l| l == "Media role"));
    assert!(labels.iter().any(|l| l == "Add rule"));
}

#[test]
fn settings_rules_card_renders_inline_add_rule_controls() {
    let mut state = UiState::demo_console();
    state.view = ActiveView::Settings;
    let labels = labels(state);
    assert!(labels.iter().any(|l| l == "AUTO-ROUTING RULES"));
    assert!(labels.iter().any(|l| l == "Add rule"));
}

#[test]
fn patchbay_groups_picked_nodes_into_a_card_that_opens_in_a_panel() {
    let mut state = UiState::demo_console();
    state.view = ActiveView::Patchbay;
    let mut h = harness(state, 1440, 900);
    let group_disabled = |hn: &Harness<KlangApp>| hn.get(Role::Button, "Group").node.is_disabled();
    assert!(group_disabled(&h), "nothing picked yet");

    h.hold_shift(true);
    h.click(Role::Group, "Desktop");
    h.click(Role::Group, "Music");
    h.hold_shift(false);
    assert!(!group_disabled(&h));
    // Picking does not open effects.
    assert!(!h.app.state.dsp_drawer_open);

    h.click(Role::Button, "Group");
    assert_eq!(h.app.state.patchbay.groups.len(), 1);
    assert!(
        h.find(Role::Group, "Desktop").is_none(),
        "members fold into the card"
    );
    h.get(Role::Group, "Group 1");

    // Double-click opens the panel with the members inside.
    h.double_click(Role::Group, "Group 1");
    assert!(h.app.state.patchbay.groups[0].pane.is_open());
    h.get(Role::Group, "Desktop");
    h.get(Role::Group, "Music");
    h.click(Role::Button, "Ungroup");
    assert_eq!(h.app.state.patchbay.groups.len(), 0);
    h.get(Role::Group, "Desktop");

    // Ctrl+G groups too, and the expand button on the card opens it.
    h.hold_shift(true);
    h.click(Role::Group, "Desktop");
    h.click(Role::Group, "Music");
    h.hold_shift(false);
    h.shortcut(cpui::Shortcut::command('g'));
    h.click(Role::Button, "Open Group 1");
    assert!(h.app.state.patchbay.groups[0].pane.is_open());
}

#[test]
fn effects_panel_pops_out_over_the_patchbay_and_docks_back() {
    let mut state = UiState::demo_console();
    state.select_virtual_for_dsp("desktop");
    state.view = ActiveView::Patchbay;
    let mut h = harness(state, 1440, 900);
    h.click(Role::Button, "Pop out effects");
    assert!(h.app.state.patchbay.fx_floating);
    h.get(Role::Image, "Parametric EQ response");
    assert!(h.find(Role::Button, "Close effects").is_none());

    h.click(Role::Button, "Dock effects");
    assert!(!h.app.state.patchbay.fx_floating);
    h.get(Role::Button, "Close effects");
}

#[test]
fn patchbay_zooms_around_the_pointer_with_ctrl_scroll() {
    let mut state = UiState::demo_console();
    state.view = ActiveView::Patchbay;
    let mut h = harness(state, 1440, 900);
    let at = h.get(Role::Group, "Desktop").center();

    // Ctrl+wheel down zooms out; the point under the pointer stays put.
    h.ctx.input.command = true;
    h.scroll_at(at, 0.0, 120.0);
    h.ctx.input.command = false;
    let zoom = h.app.state.patchbay.zoom;
    assert!(zoom < 1.0, "zoomed out, got {zoom}");
    let moved = h.get(Role::Group, "Desktop").center();
    assert!((moved.0 - at.0).abs() < 40.0 && (moved.1 - at.1).abs() < 40.0);

    // Clicks still land on what is drawn at the new zoom.
    h.hold_shift(true);
    h.click(Role::Group, "Music");
    h.hold_shift(false);
    assert_eq!(h.app.state.patchbay.selection.len(), 1);

    // Plain wheel still pans, and Center resets zoom too.
    h.scroll_at(at, 0.0, 40.0);
    assert!((h.app.state.patchbay.zoom - zoom).abs() < 1e-6);
    h.click(Role::Button, "Center");
    assert!((h.app.state.patchbay.zoom - 1.0).abs() < 1e-6);
}

#[test]
fn patchbay_folds_an_effect_chain_into_one_card_and_back() {
    let mut state = UiState::demo_console();
    state.view = ActiveView::Patchbay;
    let mut h = harness(state, 1440, 900);
    h.get(Role::Button, "Gate effect");

    h.click(Role::Button, "Fold Mic effects into one card");
    assert!(h.app.state.patchbay.folded_chains.contains("mic"));
    assert!(h.find(Role::Button, "Gate effect").is_none());
    assert!(
        !h.app.state.dsp_drawer_open,
        "folding does not open effects"
    );

    // The card opens the chain's effects, and its button unfolds it.
    h.click(Role::Button, "4 effects");
    assert!(h.app.state.dsp_drawer_open);
    h.click(Role::Button, "Show Mic effects one by one");
    assert_eq!(h.app.state.patchbay.folded_chains.len(), 0);
    h.get(Role::Button, "Gate effect");
}

#[test]
fn patchbay_toolbar_hint_stays_inside_toolbar_on_narrow_viewports() {
    for width in [900, 720, 600] {
        let mut state = UiState::demo_console();
        state.view = ActiveView::Patchbay;
        let h = harness(state, width, 600);
        let refresh = h.get(Role::Button, "Refresh").rect();
        for prefix in ["Drag background or middle-drag", "Patchbay"] {
            let label = h
                .all(Role::Label)
                .into_iter()
                .find(|l| l.name().is_some_and(|n| n.starts_with(prefix)))
                .unwrap_or_else(|| panic!("width {width}: missing label starting with {prefix:?}"));
            let lr = label.rect();
            assert!(
                lr.h <= 24.0,
                "width {width}: {prefix:?} wrapped to height {} (expected single line)",
                lr.h
            );
            assert!(
                lr.y + lr.h <= refresh.y + refresh.h + 12.0,
                "width {width}: {prefix:?} bottom {} overflowed below toolbar (refresh bottom {})",
                lr.y + lr.h,
                refresh.y + refresh.h
            );
        }
        let counts = h
            .all(Role::Label)
            .into_iter()
            .find(|l| l.name().is_some_and(|n| n.contains("nodes ·")))
            .expect("patchbay toolbar counts label");
        assert!(
            counts.rect().h <= 24.0,
            "width {width}: counts wrapped to height {}",
            counts.rect().h
        );
    }
}

#[test]
fn settings_performance_card_shows_latency_and_service_memory() {
    let mut state = UiState::demo_console();
    state.demo_engine("0.3.2", "0.3.2");
    state.view = ActiveView::Settings;
    let h = harness(state, 1280, 1400);
    let labels: Vec<String> = h
        .all(Role::Label)
        .into_iter()
        .filter_map(|l| l.name().map(str::to_owned))
        .collect();
    assert!(labels.iter().any(|n| n == "PERFORMANCE"));
    assert!(labels.iter().any(|n| n == "Audio latency"));
    assert!(labels.iter().any(|n| n == "Memory"));
    assert!(labels.iter().any(|n| n == "klangd"));
    assert!(labels.iter().any(|n| n == "klang-control"));
    assert!(labels.iter().any(|n| n == "klang-gui"));
}

#[test]
fn midi_setup_picker_lists_user_and_builtin_templates() {
    let mut state = UiState::demo_console();
    state.view = ActiveView::Midi;
    state.midi.surfaces.clear();
    state.midi.surface_templates = vec![
        klang_protocol::MidiSurfaceTemplate {
            id: "akai-midimix".to_owned(),
            name: "Akai MIDIMix".to_owned(),
            description: "8 strips + master fader".to_owned(),
            surface: midi_layout::build_preset_surface(
                "akai-midimix".to_owned(),
                "Akai MIDIMix".to_owned(),
                midi_layout::FormFactorPreset::FaderBank8,
            ),
        },
        klang_protocol::MidiSurfaceTemplate {
            id: "my-custom-deck".to_owned(),
            name: "My Custom Deck".to_owned(),
            description: "User TOML template".to_owned(),
            surface: midi_layout::build_preset_surface(
                "my-custom-deck".to_owned(),
                "My Custom Deck".to_owned(),
                midi_layout::FormFactorPreset::RotaryDeck2x4,
            ),
        },
    ];
    let mut h = harness(state, 1440, 960);
    h.get(Role::Button, "Use the Akai MIDIMix template");
    h.click(Role::Button, "Use the My Custom Deck template");
    let created = h
        .app
        .state
        .midi
        .surfaces
        .iter()
        .find(|s| s.name == "My Custom Deck")
        .expect("clicking user template creates surface");
    assert_eq!(created.controls.len(), 8);
}

#[test]
fn midi_layout_editor_creates_preset_and_edits_controls_on_board() {
    let mut state = UiState::demo_console();
    state.view = ActiveView::Midi;
    state.midi.surfaces.clear();
    state.midi.ports.clear();
    let mut h = harness(state, 1440, 960);

    // Quick-start preset creates a 4x4 pad grid and opens Edit layout mode.
    h.click(Role::Button, "Create 4x4 Pad Grid board");
    assert!(h.app.state.midi_ui.editing_layout);
    assert_eq!(h.app.state.midi.surfaces.len(), 1);
    assert_eq!(h.app.state.midi.surfaces[0].controls.len(), 16);

    // Add a fader via the layout editor toolbar.
    h.click(Role::Button, "Add Fader");
    assert_eq!(h.app.state.midi.surfaces[0].controls.len(), 17);
    let added_id = h
        .app
        .state
        .midi_ui
        .control
        .clone()
        .expect("newly added fader is selected");
    assert_eq!(
        h.app.state.midi.surfaces[0]
            .control(&added_id)
            .unwrap()
            .kind,
        klang_protocol::MidiControlKind::Fader
    );

    // Rename the selected control inline with a multi-word label (spaces must survive).
    h.click(Role::TextInput, "Control label");
    assert!(
        h.app.state.editing_text(),
        "focusing Control label must suppress global shortcuts via editing_text()"
    );
    h.type_text("Mic Gain");
    assert!(
        h.app.state.midi.surfaces[0]
            .control(&added_id)
            .unwrap()
            .label
            .as_deref()
            .is_some_and(|l| l.contains("Mic Gain")),
        "multi-word label must keep spaces while typing"
    );

    // Move the selected fader by clicking an open + cell (col 4, row 1 -> column 5 row 2).
    h.click(Role::Button, "Move selected control to column 5 row 2");
    let moved = h.app.state.midi.surfaces[0].control(&added_id).unwrap();
    assert_eq!((moved.col, moved.row), (4, 1));

    // Duplicate the selected control from the inspector.
    h.click(Role::Button, "Duplicate control");
    assert_eq!(h.app.state.midi.surfaces[0].controls.len(), 18);

    // Delete the duplicated control.
    h.click(Role::Button, "Delete control");
    assert_eq!(h.app.state.midi.surfaces[0].controls.len(), 17);

    // Append a new strip column on the right.
    let before = h.app.state.midi.surfaces[0].controls.len();
    h.click(Role::Button, "+ Strip");
    assert!(h.app.state.midi.surfaces[0].controls.len() > before);

    // Starting Walk exits layout editing mode cleanly.
    h.click(Role::Button, "Walk the board");
    assert!(!h.app.state.midi_ui.editing_layout);
}

#[test]
fn ui_scale_helpers_clamp_and_step_presets() {
    assert_eq!(clamp_ui_scale(f32::NAN), UI_SCALE_DEFAULT);
    assert_eq!(clamp_ui_scale(f32::INFINITY), UI_SCALE_DEFAULT);
    assert_eq!(clamp_ui_scale(0.25), UI_SCALE_MIN);
    assert_eq!(clamp_ui_scale(3.5), UI_SCALE_MAX);
    assert_eq!(ui_scale_percent(1.25), 125);
    assert_eq!(ui_scale_percent(1.18), 118);

    let mut state = UiState::default();
    assert_eq!(state.ui_scale, 1.0);
    assert!(state.is_default_ui_scale());

    // `set_ui_scale` updates without emitting SaveUiScale.
    state.set_ui_scale(1.18);
    assert!((state.ui_scale - 1.18).abs() < 1e-4);
    assert_eq!(state.local_requests, []);

    // Stepping up from an arbitrary hand-edited scale lands on the next preset.
    state.step_ui_scale_up();
    assert_eq!(state.ui_scale, 1.25);
    assert_eq!(state.drain_local_requests(), [LocalRequest::SaveUiScale]);

    // Stepping down from an arbitrary hand-edited scale lands on the previous preset.
    state.set_ui_scale(1.18);
    state.step_ui_scale_down();
    assert_eq!(state.ui_scale, 1.1);
    assert_eq!(state.drain_local_requests(), [LocalRequest::SaveUiScale]);

    // Clamping at boundaries is a no-op with no extra save request.
    state.set_ui_scale(UI_SCALE_MAX);
    assert!(!state.can_step_ui_scale_up());
    state.step_ui_scale_up();
    assert_eq!(state.local_requests, []);

    state.set_ui_scale(UI_SCALE_MIN);
    assert!(!state.can_step_ui_scale_down());
    state.step_ui_scale_down();
    assert_eq!(state.local_requests, []);

    state.reset_ui_scale();
    assert_eq!(state.ui_scale, UI_SCALE_DEFAULT);
    assert_eq!(state.drain_local_requests(), [LocalRequest::SaveUiScale]);
    state.reset_ui_scale();
    assert_eq!(state.local_requests, []);
}

#[test]
fn ui_scale_shortcuts_step_reset_and_respect_text_editing() {
    use cpui::Shortcut;

    let mut h = harness(UiState::demo_console(), 1280, 820);
    assert_eq!(h.app.state.ui_scale, 1.0);
    assert_eq!(h.ctx.zoom(), 1.0);

    // Ctrl+=, Ctrl+Shift+=, and Ctrl++ all zoom in across keyboard layouts.
    h.shortcut(Shortcut::command('='));
    assert_eq!(h.app.state.ui_scale, 1.1);
    assert_eq!(h.ctx.zoom(), 1.1);
    assert_eq!(
        h.app.state.drain_local_requests(),
        [LocalRequest::SaveUiScale]
    );

    h.shortcut(Shortcut::command('=').shift());
    assert_eq!(h.app.state.ui_scale, 1.25);
    assert_eq!(h.ctx.zoom(), 1.25);

    h.shortcut(Shortcut::command('+'));
    assert_eq!(h.app.state.ui_scale, 1.5);
    assert_eq!(h.ctx.zoom(), 1.5);

    h.shortcut(Shortcut::command('-'));
    assert_eq!(h.app.state.ui_scale, 1.25);
    assert_eq!(h.ctx.zoom(), 1.25);

    h.shortcut(Shortcut::command('0'));
    assert_eq!(h.app.state.ui_scale, 1.0);
    assert_eq!(h.ctx.zoom(), 1.0);

    // While editing text, zoom shortcuts must not hijack input.
    h.app.state.renaming = Some(RenameDraft {
        id: "desktop".to_owned(),
        draft: "Desktop".to_owned(),
    });
    h.app.state.local_requests.clear();
    h.shortcut(Shortcut::command('='));
    assert_eq!(h.app.state.ui_scale, 1.0);
    assert_eq!(h.app.state.local_requests, []);
}

#[test]
fn settings_interface_scale_controls_step_select_and_reset() {
    let mut state = UiState::demo_console();
    state.view = ActiveView::Settings;
    let mut h = harness(state, 1280, 960);

    h.click(Role::Button, "Zoom in");
    h.settle();
    assert_eq!(h.app.state.ui_scale, 1.1);
    assert_eq!(h.ctx.zoom(), 1.1);
    assert_eq!(
        h.app.state.drain_local_requests(),
        [LocalRequest::SaveUiScale]
    );

    // Selecting a preset from the dropdown applies and saves it.
    h.click(Role::ComboBox, "Interface scale");
    h.settle();
    h.click(Role::ListBoxOption, "150%");
    h.settle();
    assert_eq!(h.app.state.ui_scale, 1.5);
    assert_eq!(h.ctx.zoom(), 1.5);
    assert_eq!(
        h.app.state.drain_local_requests(),
        [LocalRequest::SaveUiScale]
    );

    h.click(Role::Button, "Zoom out");
    h.settle();
    assert_eq!(h.app.state.ui_scale, 1.25);

    h.click(Role::Button, "Reset");
    h.settle();
    assert_eq!(h.app.state.ui_scale, 1.0);
    assert_eq!(h.ctx.zoom(), 1.0);

    // A non-preset custom scale from gui.toml still displays cleanly in the dropdown.
    h.app.state.set_ui_scale(1.18);
    h.settle();
    let combo = h.get(Role::ComboBox, "Interface scale");
    assert_eq!(combo.node.value(), Some("118%"));
}

#[test]
fn scaled_mixer_and_patchbay_interactions_work_with_zero_idle_repaint() {
    let mut state = UiState::demo_console();
    state.set_ui_scale(1.5);
    let mut h = harness(state, 1920, 1080);
    h.settle();
    assert_eq!(h.ctx.zoom(), 1.5);
    let idle = h.frame();
    assert!(!idle.repaint && idle.damaged < 1.0);

    // Clicking a routing pill and dragging a custom canvas gain fader at 150%.
    h.click(Role::Button, "Route Desktop to Headphones");
    assert!(h.app.state.drain_commands().iter().any(|c| matches!(
        c,
        UiCommand::UnlinkNodes { .. } | UiCommand::LinkNodes { .. }
    )));

    let fader = h.get(Role::Slider, "Desktop gain").rect();
    let mid_x = fader.x + fader.w * 0.5;
    let before_db = h.app.state.virtual_nodes[0].gain_db.get();
    h.drag_at(
        (mid_x, fader.y + fader.h * 0.4),
        (mid_x, fader.y + fader.h * 0.8),
    );
    assert!(
        (h.app.state.virtual_nodes[0].gain_db.get() - before_db).abs() > 0.5,
        "fader drag must respond accurately at 150% scale"
    );

    // Switch to Patchbay at 150% and verify panning and effect-node clicks work cleanly.
    h.click(Role::Button, "Patchbay");
    h.settle();
    assert_eq!(h.app.state.view, ActiveView::Patchbay);
    assert_eq!(h.app.state.patchbay.pan, (0.0, 0.0));
    h.drag_at((640.0, 620.0), (540.0, 580.0));
    assert_pan(&h, (-100.0, -40.0));
    h.click(Role::Button, "Center");
    h.settle();
    assert_pan(&h, (0.0, 0.0));
    let eq_node = h
        .all(Role::Button)
        .into_iter()
        .find(|e| e.name() == Some("Param EQ effect"))
        .expect("demo patchbay has a Param EQ effect node")
        .center();
    h.click_at(eq_node);
    h.settle();
    h.get(Role::Image, "Parametric EQ response");
    let patchbay_idle = h.frame();
    assert!(!patchbay_idle.repaint && patchbay_idle.damaged < 1.0);

    // Switch to 200% and verify idle stability plus headless snapshot difference.
    h.app.state.choose_ui_scale(2.0);
    h.settle();
    assert_eq!(h.ctx.zoom(), 2.0);
    let idle_200 = h.frame();
    assert!(!idle_200.repaint && idle_200.damaged < 1.0);

    let dir = tempfile::tempdir().unwrap();
    let png_100 = dir.path().join("mixer_100.png");
    let png_150 = dir.path().join("mixer_150.png");
    render_scene(&SnapOptions {
        scene: "mixer",
        theme: "dark",
        themes: None,
        width: 1280.0,
        height: 820.0,
        ui_scale: 1.0,
        snap_path: Some(&png_100),
        tree_path: None,
    })
    .unwrap();
    render_scene(&SnapOptions {
        scene: "mixer",
        theme: "dark",
        themes: None,
        width: 1280.0,
        height: 820.0,
        ui_scale: 1.5,
        snap_path: Some(&png_150),
        tree_path: None,
    })
    .unwrap();
    assert_ne!(
        std::fs::read(&png_100).unwrap(),
        std::fs::read(&png_150).unwrap(),
        "scaled headless snapshot must differ from 100%"
    );
}
