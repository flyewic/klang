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
