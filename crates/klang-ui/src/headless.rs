//! Zero-GPU headless CPUI scene renderer for visual snapshot PNGs and AccessKit tree dumps.

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;
use std::time::{Duration, Instant};

use cpui::{Context, Offscreen, Theme};
use serde::Serialize;

use crate::shell::KlangApp;
use crate::state::{ActiveView, PortGrouping, StripDensity, UiState};
use crate::theme::ThemeCatalog;
use crate::{Result, UiError};

const MIN_SURFACE_DIM: f32 = 64.0;
const MAX_SURFACE_DIM: f32 = 8192.0;
/// Longest clock time spent letting animations settle before a snapshot.
const SETTLE_TIMEOUT: Duration = Duration::from_millis(400);
/// Clock step between settle frames, one 60 Hz refresh.
const FRAME_INTERVAL: Duration = Duration::from_micros(16_667);

/// Registered deterministic scene function.
pub type SceneFn = fn(&mut UiState);

/// Built-in headless test scenes.
pub const SCENES: &[(&str, SceneFn)] = &[
    ("mixer", |s| {
        *s = UiState::demo_console();
        s.select_virtual("desktop");
    }),
    ("mixer-rename", |s| {
        *s = UiState::demo_console();
        s.begin_rename("comms");
        if let Some(r) = &mut s.renaming {
            "Voice chat".clone_into(&mut r.draft);
        }
    }),
    ("mixer-compact", |s| {
        *s = UiState::demo_console();
        s.density = StripDensity::Compact;
    }),
    ("mixer-broadcast", |s| {
        *s = UiState::demo_console();
        s.density = StripDensity::Broadcast;
    }),
    ("mixer-empty", |s| {
        *s = UiState::demo_console();
        s.virtual_nodes.clear();
    }),
    ("patchbay", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Patchbay;
    }),
    ("patchbay-fx", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Patchbay;
        s.open_fx("mic", 2);
        s.patchbay.reveal = Some("mic".to_owned());
        s.selected_eq_band = 2;
    }),
    ("patchbay-fx-comp", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Patchbay;
        s.open_fx("comms", 0);
    }),
    ("patchbay-device-fx", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Patchbay;
        s.open_fx("alsa_output.usb-sennheiser", 0);
        s.patchbay.reveal = Some("alsa_output.usb-sennheiser".to_owned());
    }),
    ("patchbay-group", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Patchbay;
        s.apply_group_prefs(vec![(
            "Apps".to_owned(),
            vec!["virtual:desktop".to_owned(), "virtual:music".to_owned()],
        )]);
        if let Some(group) = s.patchbay.groups.first_mut() {
            group.pane.open(());
            group.pane.at = (150.0, 420.0);
            group.pane.size = (560.0, 360.0);
        }
    }),
    ("patchbay-zoomed-out", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Patchbay;
        s.patchbay.zoom = 0.6;
    }),
    ("patchbay-folded", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Patchbay;
        s.toggle_chain_folded("mic");
        s.toggle_chain_folded("comms");
        s.patchbay.grouping = PortGrouping::Bundled;
    }),
    ("patchbay-fx-floating", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Patchbay;
        s.patchbay.fx_floating = true;
        s.open_fx("mic", 2);
    }),
    ("patchbay-bundled", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Patchbay;
        s.patchbay.grouping = PortGrouping::Bundled;
    }),
    ("midi", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Midi;
    }),
    ("midi-learning", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Midi;
        s.midi.last_input = None;
        s.push_command(crate::state::UiCommand::StartMidiLearn {
            binding_id: Some("midi-5".to_owned()),
            action: None,
        });
    }),
    ("midi-mappings", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Midi;
        s.midi_ui.tab = crate::state::MidiTab::Mappings;
    }),
    ("midi-surface-assign", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Midi;
        s.midi_ui.surface = Some("sz-minicontrol".to_owned());
        s.midi_ui.control = Some("fader-2".to_owned());
    }),
    ("midi-surface-walk", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Midi;
        s.midi_ui.surface = Some("sz-minicontrol".to_owned());
        s.midi_ui.walking = true;
        s.push_command(crate::state::UiCommand::StartMidiCapture {
            surface_id: "sz-minicontrol".to_owned(),
            control_id: Some("knob-6".to_owned()),
        });
    }),
    ("midi-surface-shift", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Midi;
        s.midi_ui.surface = Some("sz-minicontrol".to_owned());
        s.midi_ui.layer = 1;
        s.midi.layer = 1;
        s.midi_ui.control = Some("fader-1".to_owned());
    }),
    ("midi-surface-setup", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Midi;
        s.midi.surfaces.clear();
        let preset_surface =
            |id: &str, name: &str, glob: &str, preset| klang_protocol::MidiSurface {
                port_match: Some(glob.to_owned()),
                ..crate::midi_layout::build_preset_surface(id.to_owned(), name.to_owned(), preset)
            };
        s.midi.surface_templates = vec![
            klang_protocol::MidiSurfaceTemplate {
                id: "sz-minicontrol".to_owned(),
                name: "SubZero MiniControl".to_owned(),
                description: "Left deck + crossfader, 9 strips, bottom transport".to_owned(),
                surface: klang_protocol::MidiSurface {
                    port_match: Some("SZ-MINICONTROL*".to_owned()),
                    ..crate::midi_surface::build_surface(
                        "sz-minicontrol".to_owned(),
                        "SubZero MiniControl".to_owned(),
                        &crate::state::SurfaceBuilder::default(),
                    )
                },
            },
            klang_protocol::MidiSurfaceTemplate {
                id: "akai-midimix".to_owned(),
                name: "Akai MIDIMix".to_owned(),
                description: "8 strips (3 knobs, mute, rec, fader) + master fader".to_owned(),
                surface: preset_surface(
                    "akai-midimix",
                    "Akai MIDIMix",
                    "*MIDI Mix*",
                    crate::midi_layout::FormFactorPreset::FaderBank8,
                ),
            },
            klang_protocol::MidiSurfaceTemplate {
                id: "akai-mpd218".to_owned(),
                name: "Akai MPD218".to_owned(),
                description: "6 rotary knobs + 4x4 velocity pad grid".to_owned(),
                surface: preset_surface(
                    "akai-mpd218",
                    "Akai MPD218",
                    "*MPD218*",
                    crate::midi_layout::FormFactorPreset::PadGrid4x4,
                ),
            },
            klang_protocol::MidiSurfaceTemplate {
                id: "behringer-xtouch-mini".to_owned(),
                name: "Behringer X-Touch Mini".to_owned(),
                description: "8 rotary encoders, 16 buttons, and master fader".to_owned(),
                surface: preset_surface(
                    "behringer-xtouch-mini",
                    "Behringer X-Touch Mini",
                    "*X-TOUCH MINI*",
                    crate::midi_layout::FormFactorPreset::RotaryDeck2x4,
                ),
            },
            klang_protocol::MidiSurfaceTemplate {
                id: "novation-launch-control-xl".to_owned(),
                name: "Novation Launch Control XL".to_owned(),
                description: "8 strips (3 knobs, fader, 2 buttons) + mode buttons".to_owned(),
                surface: preset_surface(
                    "novation-launch-control-xl",
                    "Novation Launch Control XL",
                    "*Launch Control XL*",
                    crate::midi_layout::FormFactorPreset::FaderBank8,
                ),
            },
            klang_protocol::MidiSurfaceTemplate {
                id: "arturia-beatstep".to_owned(),
                name: "Arturia BeatStep".to_owned(),
                description: "Master encoder + transport, 16 encoders, 16 pads".to_owned(),
                surface: preset_surface(
                    "arturia-beatstep",
                    "Arturia BeatStep",
                    "*BeatStep*",
                    crate::midi_layout::FormFactorPreset::KnobsAndTransport,
                ),
            },
        ];
    }),
    ("midi-surface-layout-editor", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Midi;
        let base = crate::midi_layout::build_preset_surface(
            "custom-pad-deck".to_owned(),
            "Custom Pad Deck".to_owned(),
            crate::midi_layout::FormFactorPreset::PadGrid4x4,
        );
        let (surface, added_id) = crate::midi_layout::add_control_at(
            &base,
            klang_protocol::MidiControlKind::Fader,
            Some((4, 1)),
        )
        .unwrap_or((base, "pad-1".to_owned()));
        s.midi.surfaces = vec![surface];
        s.midi_ui.surface = Some("custom-pad-deck".to_owned());
        s.midi_ui.control = Some(added_id);
        s.midi_ui.editing_layout = true;
    }),
    ("midi-surface-discover", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Midi;
        if let Some(surface) = s.midi.surfaces.first_mut() {
            surface.controls.retain(|c| c.col < 4 && c.row != 0);
        }
        s.midi_ui.surface = Some("sz-minicontrol".to_owned());
        s.push_command(crate::state::UiCommand::StartMidiCapture {
            surface_id: "sz-minicontrol".to_owned(),
            control_id: None,
        });
    }),
    ("midi-empty", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Midi;
        s.midi.ports.clear();
        s.midi.bindings.clear();
        s.midi.last_input = None;
    }),
    ("plugins", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Plugins;
    }),
    ("plugins-search", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Plugins;
        "lsp".clone_into(&mut s.plugins.query);
        s.plugins.selected = Some(crate::state::PluginKey {
            format: klang_protocol::DspPluginFormat::Clap,
            id: "in.lsp-plug.compressor_stereo".to_owned(),
        });
    }),
    ("plugins-empty", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Plugins;
        let mut plugins = crate::state::PluginLibrary::default();
        plugins.set_scan(crate::state::Fetch::Ready(Vec::new()));
        s.plugins = plugins;
    }),
    ("patchbay-fx-plugin", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Patchbay;
        s.open_fx("music", 0);
        s.patchbay.reveal = Some("music".to_owned());
    }),
    ("settings", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Settings;
    }),
    ("settings-new-profile", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Settings;
        s.transfer.create_draft = Some(crate::transfer::ProfileCreateDraft {
            name: "Late Night".to_owned(),
            ..crate::transfer::ProfileCreateDraft::default()
        });
    }),
    ("settings-migrate", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Settings;
        s.demo_easyeffects();
    }),
    ("settings-engine", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Settings;
        s.demo_engine("0.3.2", "0.3.2");
    }),
    ("settings-engine-restart", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Settings;
        s.demo_engine("0.4.0", "0.3.2");
    }),
    ("restart-banner", |s| {
        *s = UiState::demo_console();
        s.demo_engine("0.4.0", "0.3.2");
    }),
    ("mixer-app-picker", |s| {
        *s = UiState::demo_console();
        s.channel_picker.open("comms");
    }),
    ("mixer-app-picker-custom", |s| {
        *s = UiState::demo_console();
        s.channel_picker.open("comms");
        s.channel_picker.custom_open = true;
        s.channel_picker.custom_field = klang_protocol::RuleMatchField::MediaRole;
        "Game".clone_into(&mut s.channel_picker.custom_pattern);
    }),
    ("import-report", |s| {
        *s = UiState::demo_console();
        s.view = ActiveView::Settings;
        s.demo_transfer_report();
    }),
];

/// Options for rendering a deterministic headless scene.
#[derive(Debug, Clone)]
pub struct SnapOptions<'a> {
    /// Registered scene name in [`SCENES`].
    pub scene: &'a str,
    /// Theme ID or alias (`"dark"`, `"slate-dark"`, `"light"`, or an external theme's ID).
    pub theme: &'a str,
    /// Themes to choose from (built-ins only when `None`).
    pub themes: Option<&'a ThemeCatalog>,
    /// Logical width in points.
    pub width: f32,
    /// Logical height in points.
    pub height: f32,
    /// Interface scale factor (`0.75..=2.0`, `1.0` = 100%).
    pub ui_scale: f32,
    /// Optional PNG output path.
    pub snap_path: Option<&'a Path>,
    /// Optional AccessKit JSON output path.
    pub tree_path: Option<&'a Path>,
}

/// Serializable node from CPUI's AccessKit tree for headless UI verification.
#[derive(Debug, Serialize)]
pub struct TreeNode {
    /// Stable AccessKit node identifier.
    pub id: u64,
    /// ARIA / AccessKit role name.
    pub role: String,
    /// Accessible label, if present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Accessible value, if present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// Bounding box `[x0, y0, x1, y1]` in logical pixels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bounds: Option<[f64; 4]>,
    /// Child node IDs.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<u64>,
}

/// Rejects surface sizes outside `MIN_SURFACE_DIM..=MAX_SURFACE_DIM`.
pub(crate) fn check_surface_dims(width: f32, height: f32) -> Result<()> {
    if !width.is_finite()
        || !height.is_finite()
        || width < MIN_SURFACE_DIM
        || height < MIN_SURFACE_DIM
        || width > MAX_SURFACE_DIM
        || height > MAX_SURFACE_DIM
    {
        return Err(UiError::InvalidDimensions(format!(
            "{width}x{height} out of supported range ({MIN_SURFACE_DIM}..={MAX_SURFACE_DIM})"
        )));
    }
    Ok(())
}

/// Renders a named scene headlessly on the CPU (zero GPU/display) and writes PNG / JSON outputs.
///
/// # Errors
/// Returns an error if the scene is unknown, offscreen rendering fails, or writing fails.
pub fn render_scene(opts: &SnapOptions<'_>) -> Result<()> {
    check_surface_dims(opts.width, opts.height)?;
    let (_, apply) = SCENES
        .iter()
        .find(|(name, _)| *name == opts.scene)
        .ok_or_else(|| UiError::UnknownScene(opts.scene.to_owned()))?;

    let mut state = UiState::default();
    apply(&mut state);
    if let Some(catalog) = opts.themes {
        state.install_themes(catalog.clone());
    }
    if !state.set_theme(opts.theme) {
        return Err(UiError::UnknownTheme(opts.theme.to_owned()));
    }
    state.set_ui_scale(opts.ui_scale);
    let theme = state.theme.ui;
    let mut app = KlangApp::new(state);
    render_app(
        &mut app,
        &theme,
        opts.width,
        opts.height,
        opts.snap_path,
        opts.tree_path,
    )
}

fn render_app(
    app: &mut KlangApp,
    theme: &Theme,
    width: f32,
    height: f32,
    snap_path: Option<&Path>,
    tree_path: Option<&Path>,
) -> Result<()> {
    let mut target =
        Offscreen::new(width, height, 2.0).map_err(|err| UiError::Cpui(err.to_string()))?;
    let mut ctx = Context::new(*theme);
    ctx.set_zoom(app.state.ui_scale);
    // Frames run on a clock of our own, so snapshots match from run to run on any machine.
    let start = Instant::now();
    let mut elapsed = Duration::ZERO;
    ctx.input.time = Some(start);
    ctx.frame(&mut target, app);
    let mut out = ctx.frame(&mut target, app);
    // Let short entrance animations (dialogs, popovers) settle so snapshots show them whole.
    while out.repaint && elapsed < SETTLE_TIMEOUT {
        elapsed += FRAME_INTERVAL;
        ctx.input.time = Some(start + elapsed);
        out = ctx.frame(&mut target, app);
    }

    if let Some(path) = snap_path {
        write_png(&target, path)?;
    }
    if let Some(path) = tree_path {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let tree = dump_tree(&ctx);
        let json = serde_json::to_string_pretty(&tree)?;
        std::fs::write(path, json)?;
    }
    Ok(())
}

/// Extracts the current AccessKit semantic tree from `ctx`.
pub fn dump_tree(ctx: &Context) -> Vec<TreeNode> {
    let update = ctx.accessibility();
    update
        .nodes
        .into_iter()
        .map(|(id, node)| {
            let bounds = node.bounds().map(|b| [b.x0, b.y0, b.x1, b.y1]);
            TreeNode {
                id: id.0,
                role: format!("{:?}", node.role()),
                label: node.label().map(str::to_owned),
                value: node.value().map(str::to_owned),
                bounds,
                children: node.children().iter().map(|c| c.0).collect(),
            }
        })
        .collect()
}

fn write_png(target: &Offscreen, path: &Path) -> Result<()> {
    let snap = target.snapshot();
    if snap.width == 0 || snap.height == 0 {
        return Err(UiError::InvalidDimensions(format!(
            "offscreen target has zero size ({}x{})",
            snap.width, snap.height
        )));
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let mut rgba = Vec::with_capacity(snap.pixels.len() * 4);
    for &px in &snap.pixels {
        let [a, r, g, b] = px.to_be_bytes();
        rgba.extend_from_slice(&[r, g, b, a]);
    }
    let file = File::create(path)?;
    let mut encoder = png::Encoder::new(BufWriter::new(file), snap.width, snap.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&rgba)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{ThemeSource, ThemeSourceFile};

    /// Renders `state` and returns the 1x ARGB pixels.
    fn pixels(state: UiState) -> Vec<u32> {
        let theme = state.theme.ui;
        let mut app = KlangApp::new(state);
        let mut target = Offscreen::new(1024.0, 680.0, 1.0).unwrap();
        let mut ctx = Context::new(theme);
        ctx.frame(&mut target, &mut app);
        ctx.frame(&mut target, &mut app);
        target.snapshot().pixels.clone()
    }

    fn count(px: &[u32], rgb: u32) -> usize {
        let want = 0xff00_0000 | rgb;
        px.iter().filter(|&&p| p == want).count()
    }

    fn catalog_from(dir: &Path, files: &[(&str, &str)]) -> ThemeCatalog {
        ThemeCatalog::with_files(
            files
                .iter()
                .map(|(id, raw)| ThemeSourceFile {
                    id: (*id).to_owned(),
                    path: dir.join(format!("{id}.toml")),
                    source: ThemeSource::User,
                    toml: Ok((*raw).to_owned()),
                })
                .collect(),
        )
    }

    #[test]
    fn external_theme_paints_chrome_and_signal() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = catalog_from(
            dir.path(),
            &[(
                "neon",
                "name = \"Neon\"\ninherits = \"klang-dark\"\n\
                 [colors]\nbackground = \"#203040\"\nsurface = \"#102030\"\n\
                 [signal]\nmeter_low = \"#00ff7f\"\n",
            )],
        );
        assert!(
            catalog.diagnostics().is_empty(),
            "{:?}",
            catalog.diagnostics()
        );
        assert_eq!(catalog.get("neon").unwrap().source, ThemeSource::User);

        let mut stock = UiState::demo_console();
        stock.install_themes(catalog);
        let mut neon = stock.clone();
        assert!(neon.set_theme("neon"));

        let stock_px = pixels(stock);
        let neon_px = pixels(neon);
        let total = neon_px.len();
        assert!(count(&neon_px, 0x20_30_40) + count(&neon_px, 0x10_20_30) > total / 4);
        assert!(
            count(&neon_px, 0x00_ff_7f) > 20,
            "mixer meters use signal.meter_low"
        );
        assert_eq!(count(&stock_px, 0x20_30_40), 0);
        assert_eq!(count(&stock_px, 0x00_ff_7f), 0);
    }

    #[test]
    fn malformed_theme_renders_with_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = catalog_from(
            dir.path(),
            &[(
                "broken",
                "inherits = \"klang-dark\"\n[colors]\nbackground = \"blue\"\n",
            )],
        );
        let [diag] = catalog.diagnostics() else {
            panic!("expected one diagnostic: {:?}", catalog.diagnostics());
        };
        assert_eq!(
            diag.path.as_deref(),
            Some(dir.path().join("broken.toml").as_path())
        );
        assert!(diag.message.contains("#rrggbb"), "{}", diag.message);

        let mut state = UiState::demo_console();
        state.install_themes(catalog);
        state.apply_startup_theme(Some("broken"));
        assert_eq!(state.theme_id(), "klang-dark");
        assert!(state.toast.is_some());
        let px = pixels(state);
        assert!(count(&px, 0x1a_1a_1e) > 0, "default chrome painted");
    }

    #[test]
    fn scenes_render_with_external_themes() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = catalog_from(
            dir.path(),
            &[(
                "paper",
                "appearance = \"light\"\n[colors]\naccent = \"#aa3300\"\n",
            )],
        );
        for &(scene, _) in SCENES.iter().take(4) {
            let png = dir.path().join(format!("{scene}.png"));
            render_scene(&SnapOptions {
                scene,
                theme: "paper",
                themes: Some(&catalog),
                width: 800.0,
                height: 600.0,
                ui_scale: 1.0,
                snap_path: Some(&png),
                tree_path: None,
            })
            .unwrap();
            assert!(png.metadata().unwrap().len() > 100);
        }
        assert!(matches!(
            render_scene(&SnapOptions {
                scene: "mixer",
                theme: "nope",
                themes: Some(&catalog),
                width: 800.0,
                height: 600.0,
                ui_scale: 1.0,
                snap_path: None,
                tree_path: None,
            }),
            Err(UiError::UnknownTheme(_))
        ));
    }
}
