use cpui::{Context, Offscreen};

use super::*;

#[test]
fn renders_mixer_scene_headlessly_with_zero_idle_repaint() {
    let mut app = KlangApp::new(UiState::demo_console());
    let mut target = Offscreen::new(1280.0, 820.0, 1.0).unwrap();
    let mut ctx = Context::new(dark_theme());

    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    let idle = ctx.frame(&mut target, &mut app);

    assert!(!idle.repaint && idle.damaged < 1.0);
    let tree = dump_tree(&ctx);
    assert!(
        tree.iter()
            .any(|n| n.label.as_deref() == Some("Desktop gain"))
    );
    assert!(
        tree.iter()
            .any(|n| n.label.as_deref() == Some("Headphones gain"))
    );
    assert!(
        tree.iter()
            .any(|n| n.label.as_deref() == Some("Route Desktop to Headphones"))
    );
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
    let mut app = KlangApp::new(state);
    let mut target = Offscreen::new(1280.0, 2400.0, 1.0).unwrap();
    let mut ctx = Context::new(dark_theme());
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);

    let tree = dump_tree(&ctx);
    let has = |label: &str| tree.iter().any(|n| n.label.as_deref() == Some(label));
    for label in [
        "Export…",
        "Import…",
        "Export streaming",
        "Import mode",
        "Apply Bass Boost to",
        "Migration profile name",
        "Save effect presets",
        "Migrate",
    ] {
        assert!(has(label), "missing {label:?}");
    }
}

#[test]
fn patchbay_effects_show_effect_nodes_eq_canvas_and_controls() {
    let mut state = UiState::demo_console();
    state.select_virtual_for_dsp("desktop");
    state.view = ActiveView::Patchbay;
    let mut app = KlangApp::new(state);
    let mut target = Offscreen::new(1280.0, 820.0, 1.0).unwrap();
    let mut ctx = Context::new(dark_theme());
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);

    let tree = dump_tree(&ctx);
    assert!(
        tree.iter()
            .any(|n| n.label.as_deref() == Some("Parametric EQ response"))
    );
    assert!(
        tree.iter()
            .any(|n| n.label.as_deref() == Some("Close effects"))
    );
    // The chain is drawn as effect nodes in the graph.
    assert!(
        tree.iter()
            .any(|n| n.label.as_deref() == Some("Param EQ effect"))
    );
}

#[test]
fn patchbay_pans_by_background_drag_middle_drag_and_wheel_in_narrow_window() {
    let mut state = UiState::demo_console();
    state.view = ActiveView::Patchbay;
    let mut app = KlangApp::new(state);
    // Narrow window where the right column of the patchbay is cut off without panning.
    let mut target = Offscreen::new(640.0, 520.0, 1.0).unwrap();
    let mut ctx = Context::new(dark_theme());
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.state.patchbay.pan, (0.0, 0.0));

    // Empty background drag near bottom-left of the canvas pans the map 1:1.
    let start = (320.0, 440.0);
    ctx.input.pointer = Some(start);
    ctx.input.pressed = true;
    ctx.input.down = true;
    ctx.frame(&mut target, &mut app);

    ctx.input.pointer = Some((start.0 - 120.0, start.1 - 60.0));
    ctx.input.down = true;
    ctx.frame(&mut target, &mut app);

    ctx.input.pointer = Some((start.0 - 120.0, start.1 - 60.0));
    ctx.input.released = true;
    ctx.frame(&mut target, &mut app);
    assert!(
        (app.state.patchbay.pan.0 - (-120.0)).abs() < 1e-3
            && (app.state.patchbay.pan.1 - (-60.0)).abs() < 1e-3,
        "expected (-120, -60), got {:?}",
        app.state.patchbay.pan
    );

    // Middle-button drag pans even when starting over a node card, without moving nodes.
    let positions_before = app.state.patchbay.positions.clone();
    let mid_start = (200.0, 180.0);
    ctx.input.pointer = Some(mid_start);
    ctx.input.middle_pressed = true;
    ctx.input.middle_down = true;
    ctx.frame(&mut target, &mut app);

    ctx.input.pointer = Some((mid_start.0 - 80.0, mid_start.1 + 30.0));
    ctx.input.middle_down = true;
    ctx.frame(&mut target, &mut app);

    ctx.input.pointer = Some((mid_start.0 - 80.0, mid_start.1 + 30.0));
    ctx.input.middle_released = true;
    ctx.frame(&mut target, &mut app);
    assert!(
        (app.state.patchbay.pan.0 - (-200.0)).abs() < 1e-3
            && (app.state.patchbay.pan.1 - (-30.0)).abs() < 1e-3,
        "expected (-200, -30), got {:?}",
        app.state.patchbay.pan
    );
    assert_eq!(app.state.patchbay.positions, positions_before);

    // Shift + vertical wheel pans horizontally; plain vertical wheel pans vertically.
    ctx.input.pointer = Some((300.0, 300.0));
    ctx.input.shift = true;
    ctx.input.scroll = 40.0;
    ctx.frame(&mut target, &mut app);
    assert!(
        (app.state.patchbay.pan.0 - (-240.0)).abs() < 1e-3
            && (app.state.patchbay.pan.1 - (-30.0)).abs() < 1e-3,
        "expected (-240, -30), got {:?}",
        app.state.patchbay.pan
    );

    ctx.input.pointer = Some((300.0, 300.0));
    ctx.input.shift = false;
    ctx.input.scroll = 25.0;
    ctx.frame(&mut target, &mut app);
    assert!(
        (app.state.patchbay.pan.0 - (-240.0)).abs() < 1e-3
            && (app.state.patchbay.pan.1 - (-55.0)).abs() < 1e-3,
        "expected (-240, -55), got {:?}",
        app.state.patchbay.pan
    );

    // Wheel outside the canvas viewport (in the top bar) does not pan the patchbay.
    ctx.input.pointer = Some((200.0, 12.0));
    ctx.input.scroll = 50.0;
    ctx.frame(&mut target, &mut app);
    assert!(
        (app.state.patchbay.pan.0 - (-240.0)).abs() < 1e-3
            && (app.state.patchbay.pan.1 - (-55.0)).abs() < 1e-3,
        "expected pan unchanged outside viewport, got {:?}",
        app.state.patchbay.pan
    );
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
