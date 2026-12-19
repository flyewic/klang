//! Klang UI themes: built-in and user TOML themes resolved into CPUI themes plus signal colours.
//!
//! Built-in themes (`crates/klang-ui/themes/*.toml`) use the same schema as user files in
//! `$XDG_CONFIG_HOME/klang/themes/` and `/etc/klang/themes/` (see [`ThemeFile`]).
//! [`ThemeCatalog`] resolves `inherits` chains, falls back to the default built-in on errors,
//! and records a [`ThemeDiagnostic`] for everything it had to skip or repair.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use crate::theme_file::{ThemeAppearance, ThemeColor, ThemeFile, is_theme_id, resolve_theme_chain};
use cpui::{Color, Theme};

/// Snappy 80 ms transition duration across all Klang themes.
const MOTION_SECS: f32 = 0.08;

/// Theme used when nothing else is selected or a selection cannot be used.
pub const DEFAULT_THEME_ID: &str = "klang-dark";

/// Built-in themes in picker order, as TOML in the user-facing schema.
const BUILTIN_THEMES: [(&str, &str); 3] = [
    ("klang-dark", include_str!("../themes/klang-dark.toml")),
    ("slate-dark", include_str!("../themes/slate-dark.toml")),
    ("slate-light", include_str!("../themes/slate-light.toml")),
];

/// Maps short CLI names (`dark`, `light`) to theme IDs; other names pass through.
pub fn theme_alias(name: &str) -> &str {
    match name {
        "dark" | "dark-discord" => DEFAULT_THEME_ID,
        "light" => "slate-light",
        other => other,
    }
}

/// The built-in theme TOML for `id` (aliases accepted), for users to copy.
pub fn builtin_theme_toml(id: &str) -> Option<&'static str> {
    let id = theme_alias(id);
    BUILTIN_THEMES
        .iter()
        .find(|(builtin, _)| *builtin == id)
        .map(|(_, raw)| *raw)
}

/// Saturated colours reserved for signal.
#[derive(Debug, Clone, PartialEq)]
pub struct SignalPalette {
    /// Meter zone below -12 dBFS.
    pub meter_low: Color,
    /// Meter zone from -12 to -3 dBFS.
    pub meter_mid: Color,
    /// Meter zone above -3 dBFS.
    pub meter_high: Color,
    /// Gain-reduction bars.
    pub gain_reduction: Color,
    /// EQ and dynamics response curves.
    pub eq_curve: Color,
    /// Live spectrum behind the EQ.
    pub spectrum: Color,
    /// Patchbay sink nodes.
    pub node_sink: Color,
    /// Patchbay source nodes.
    pub node_source: Color,
    /// Patchbay playback streams.
    pub node_stream_out: Color,
    /// Patchbay capture streams.
    pub node_stream_in: Color,
    /// Channel strip accents by colour key.
    pub strips: BTreeMap<String, Color>,
}

impl SignalPalette {
    /// Resolves a channel's colour key to its accent (`blue` when unset or unknown).
    pub fn strip_accent(&self, key: Option<&str>) -> Color {
        key.and_then(|k| self.strips.get(k))
            .or_else(|| self.strips.get("blue"))
            .copied()
            .unwrap_or(self.eq_curve)
    }
}

/// Where a theme came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ThemeSource {
    /// Compiled into `klang-ui`.
    BuiltIn,
    /// The user's themes directory (or `--config-dir`).
    User,
    /// `/etc/klang/themes`.
    System,
}

/// A theme file found on disk, as handed to [`ThemeCatalog::with_files`].
#[derive(Debug, Clone)]
pub struct ThemeSourceFile {
    /// Theme ID (the file name without `.toml`; empty for a directory that could not be read).
    pub id: String,
    /// File or directory path.
    pub path: PathBuf,
    /// [`ThemeSource::User`] or [`ThemeSource::System`].
    pub source: ThemeSource,
    /// The file's TOML, or why it could not be read.
    pub toml: Result<String, String>,
}

/// A fully resolved theme.
#[derive(Debug, Clone)]
pub struct KlangTheme {
    /// Stable ID (built-in name or file name without `.toml`).
    pub id: String,
    /// Display name.
    pub name: String,
    /// Where it came from.
    pub source: ThemeSource,
    /// File it was loaded from, for external themes.
    pub path: Option<PathBuf>,
    /// Dark or light.
    pub appearance: ThemeAppearance,
    /// CPUI chrome tokens and metrics.
    pub ui: Theme,
    /// Signal colours.
    pub signal: SignalPalette,
}

/// Something wrong with a theme file, and what was done about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeDiagnostic {
    /// Theme ID (empty for a directory that could not be read).
    pub theme: String,
    /// Offending file or directory.
    pub path: Option<PathBuf>,
    /// What went wrong and the fallback taken.
    pub message: String,
}

impl std::fmt::Display for ThemeDiagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.path {
            Some(path) => write!(f, "{}: {}", path.display(), self.message),
            None => write!(f, "theme {:?}: {}", self.theme, self.message),
        }
    }
}

/// Built-in and external themes, resolved and ready to apply.
#[derive(Debug, Clone)]
pub struct ThemeCatalog {
    themes: Vec<Arc<KlangTheme>>,
    diagnostics: Vec<ThemeDiagnostic>,
}

impl Default for ThemeCatalog {
    fn default() -> Self {
        Self::builtin()
    }
}

impl ThemeCatalog {
    /// Only the built-in themes.
    pub fn builtin() -> Self {
        Self::with_files(Vec::new())
    }

    /// Built-in themes plus `files` found on disk. Invalid files, reserved IDs, and broken
    /// `inherits` chains become [`ThemeDiagnostic`]s; a theme whose parent is missing or cyclic
    /// is resolved on top of the default built-in instead.
    pub fn with_files(files: Vec<ThemeSourceFile>) -> Self {
        let mut diagnostics = Vec::new();
        let mut sources: Sources = BTreeMap::new();
        let mut order: Vec<String> = Vec::new();
        for (id, raw) in BUILTIN_THEMES {
            match ThemeFile::from_toml(raw) {
                Ok(file) => {
                    sources.insert(id.to_owned(), (file, ThemeSource::BuiltIn, None));
                    order.push(id.to_owned());
                }
                Err(err) => diagnostics.push(ThemeDiagnostic {
                    theme: id.to_owned(),
                    path: None,
                    message: format!("built-in theme is invalid: {err}"),
                }),
            }
        }
        let mut external: Vec<(String, String)> = Vec::new();
        for found in files {
            let path = Some(found.path.clone());
            let checked = id_problem(&found.id, &sources).map_or(found.toml, Err);
            let file = match checked.and_then(|raw| ThemeFile::from_toml(&raw)) {
                Ok(file) => file,
                Err(message) => {
                    diagnostics.push(ThemeDiagnostic {
                        theme: found.id,
                        path,
                        message: format!("{message}; theme skipped"),
                    });
                    continue;
                }
            };
            let source = found.source;
            let name = file.name.clone().unwrap_or_else(|| found.id.clone());
            external.push((name, found.id.clone()));
            sources.insert(found.id, (file, source, path));
        }
        external.sort();
        order.extend(external.into_iter().map(|(_, id)| id));

        let default_flat = sources
            .get(DEFAULT_THEME_ID)
            .map_or_else(ThemeFile::default, |(file, _, _)| file.clone());
        let mut themes = Vec::with_capacity(order.len());
        for id in order {
            let Some((file, source, path)) = sources.get(&id) else {
                continue;
            };
            let flat = match resolve_theme_chain(&id, |key| sources.get(key).map(|s| &s.0)) {
                Ok(flat) => flat,
                Err(err) => {
                    diagnostics.push(ThemeDiagnostic {
                        theme: id.clone(),
                        path: path.clone(),
                        message: format!("{err}; using Klang Dark as its base"),
                    });
                    let mut own = file.clone();
                    own.inherits = None;
                    own.over(&default_flat)
                }
            };
            themes.push(Arc::new(build_theme(id, *source, path.clone(), &flat)));
        }
        Self {
            themes,
            diagnostics,
        }
    }

    /// Every usable theme: built-ins first, then external themes by name.
    pub fn themes(&self) -> &[Arc<KlangTheme>] {
        &self.themes
    }

    /// Problems found while loading.
    pub fn diagnostics(&self) -> &[ThemeDiagnostic] {
        &self.diagnostics
    }

    /// The theme with `id` (aliases accepted).
    pub fn get(&self, id: &str) -> Option<&Arc<KlangTheme>> {
        let id = theme_alias(id);
        self.themes.iter().find(|t| t.id == id)
    }

    /// The default built-in theme.
    pub fn default_theme(&self) -> Arc<KlangTheme> {
        self.get(DEFAULT_THEME_ID)
            .or_else(|| self.themes.first())
            .cloned()
            .unwrap_or_else(|| {
                Arc::new(build_theme(
                    DEFAULT_THEME_ID.to_owned(),
                    ThemeSource::BuiltIn,
                    None,
                    &ThemeFile::default(),
                ))
            })
    }
}

type Sources = BTreeMap<String, (ThemeFile, ThemeSource, Option<PathBuf>)>;

/// Why an external theme file's ID cannot be used: invalid, reserved for a built-in (or one
/// of its aliases), or already taken by an earlier file.
fn id_problem(id: &str, sources: &Sources) -> Option<String> {
    if id.is_empty() {
        return None;
    }
    if !is_theme_id(id) {
        return Some(format!(
            "{id:?} is not a valid theme ID (lowercase letters, digits, `-`, `_`); rename the file"
        ));
    }
    let builtin = theme_alias(id);
    if builtin != id || matches!(sources.get(id), Some((_, ThemeSource::BuiltIn, _))) {
        return Some(format!(
            "{id:?} is reserved for the built-in theme {builtin:?}; rename the file and use \
             `inherits = {builtin:?}` to build on it"
        ));
    }
    match sources.get(id) {
        Some((_, _, Some(first))) => Some(format!(
            "duplicate theme ID {id:?} (already loaded from {})",
            first.display()
        )),
        _ => None,
    }
}

fn color(token: ThemeColor) -> Color {
    let [red, green, blue, alpha] = token.rgba;
    Color::hex(u32::from_be_bytes([0, red, green, blue])).alpha(f32::from(alpha) / 255.0)
}

/// Turns a flattened theme file into CPUI tokens and signal colours.
fn build_theme(
    id: String,
    source: ThemeSource,
    path: Option<PathBuf>,
    flat: &ThemeFile,
) -> KlangTheme {
    let appearance = flat.appearance.unwrap_or(ThemeAppearance::Dark);
    let mut ui = match appearance {
        ThemeAppearance::Dark => Theme::dark(),
        ThemeAppearance::Light => Theme::light(),
    }
    .compact();
    ui.motion = MOTION_SECS;
    let c = &flat.colors;
    for (slot, value) in [
        (&mut ui.background, c.background),
        (&mut ui.foreground, c.foreground),
        (&mut ui.surface, c.surface),
        (&mut ui.muted, c.muted),
        (&mut ui.muted_foreground, c.muted_foreground),
        (&mut ui.border, c.border),
        (&mut ui.border_strong, c.border_strong),
        (&mut ui.accent, c.accent),
        (&mut ui.accent_hover, c.accent_hover),
        (&mut ui.accent_active, c.accent_active),
        (&mut ui.accent_foreground, c.accent_foreground),
        (&mut ui.secondary, c.secondary),
        (&mut ui.secondary_foreground, c.secondary_foreground),
        (&mut ui.danger, c.danger),
        (&mut ui.danger_hover, c.danger_hover),
        (&mut ui.danger_active, c.danger_active),
        (&mut ui.danger_foreground, c.danger_foreground),
        (&mut ui.success, c.success),
        (&mut ui.success_foreground, c.success_foreground),
        (&mut ui.warning, c.warning),
        (&mut ui.warning_foreground, c.warning_foreground),
        (&mut ui.ring, c.ring),
        (&mut ui.shadow, c.shadow),
        (&mut ui.scrim, c.scrim),
        (&mut ui.tooltip, c.tooltip),
        (&mut ui.tooltip_foreground, c.tooltip_foreground),
        (&mut ui.selection, c.selection),
        (&mut ui.switch_thumb_off, c.switch_thumb_off),
    ] {
        if let Some(value) = value {
            *slot = color(value);
        }
    }
    let s = &flat.signal;
    let or = |value: Option<ThemeColor>, fallback: Color| value.map_or(fallback, color);
    let mut strips: BTreeMap<String, Color> = [
        ("blue", 0x51_97_ed),
        ("emerald", 0x4d_93_75),
        ("amber", 0xe6_cc_77),
        ("violet", 0x8b_92_d8),
        ("rose", 0xd9_73_9f),
        ("cyan", 0x5e_aa_b5),
    ]
    .into_iter()
    .map(|(k, rgb)| (k.to_owned(), Color::hex(rgb)))
    .collect();
    strips.extend(flat.strips.iter().map(|(k, v)| (k.clone(), color(*v))));
    let signal = SignalPalette {
        meter_low: or(s.meter_low, ui.success),
        meter_mid: or(s.meter_mid, ui.warning),
        meter_high: or(s.meter_high, ui.danger),
        gain_reduction: or(s.gain_reduction, ui.warning),
        eq_curve: or(s.eq_curve, ui.accent),
        spectrum: or(s.spectrum, ui.muted_foreground.alpha(0.12)),
        node_sink: or(s.node_sink, Color::hex(0x5e_aa_b5)),
        node_source: or(s.node_source, Color::hex(0xe6_cc_77)),
        node_stream_out: or(s.node_stream_out, Color::hex(0x8a_8f_98)),
        node_stream_in: or(s.node_stream_in, Color::hex(0xb0_8e_d8)),
        strips,
    };
    KlangTheme {
        name: flat.name.clone().unwrap_or_else(|| id.clone()),
        id,
        source,
        path,
        appearance,
        ui,
        signal,
    }
}

/// CPUI theme of a built-in theme by ID or CLI alias (`dark`, `light`); the default otherwise.
pub fn theme_by_name(name: &str) -> Theme {
    let catalog = ThemeCatalog::builtin();
    catalog
        .get(name)
        .map_or_else(|| catalog.default_theme().ui, |t| t.ui)
}

/// Default dark theme for Klang (Klang Dark).
pub fn dark_theme() -> Theme {
    theme_by_name(DEFAULT_THEME_ID)
}

/// Default light theme for Klang (Slate Light).
pub fn light_theme() -> Theme {
    theme_by_name("slate-light")
}

#[cfg(test)]
mod tests {
    use cpui::BaseColor;

    use super::*;

    fn found(id: &str, raw: &str) -> ThemeSourceFile {
        ThemeSourceFile {
            id: id.to_owned(),
            path: PathBuf::from(format!("/themes/{id}.toml")),
            source: ThemeSource::User,
            toml: Ok(raw.to_owned()),
        }
    }

    fn legacy_klang_dark() -> Theme {
        let mut t = Theme::dark().compact();
        t.background = Color::hex(0x1a_1a_1e);
        t.surface = Color::hex(0x12_12_14);
        t.muted = Color::hex(0x24_24_28);
        t.foreground = Color::hex(0xc8_c7_c7);
        t.muted_foreground = Color::hex(0x84_84_8c);
        t.border = Color::hex(0x22_22_25);
        t.border_strong = Color::hex(0x32_32_38);
        t.accent = Color::hex(0x51_97_ed);
        t.accent_hover = Color::hex(0x66_a5_f0);
        t.accent_active = Color::hex(0x3d_84_dc);
        t.accent_foreground = Color::hex(0x12_12_14);
        t.secondary = Color::hex(0x24_24_28);
        t.secondary_foreground = Color::hex(0xbf_ba_aa);
        t.danger = Color::hex(0xcb_76_76);
        t.danger_hover = Color::hex(0xd6_88_88);
        t.danger_active = Color::hex(0xb8_63_63);
        t.danger_foreground = Color::hex(0x12_12_14);
        t.success = Color::hex(0x4d_93_75);
        t.success_foreground = Color::hex(0x12_12_14);
        t.warning = Color::hex(0xe6_cc_77);
        t.warning_foreground = Color::hex(0x12_12_14);
        t.ring = Color::hex(0x51_97_ed).alpha(0.35);
        t.tooltip = Color::hex(0x24_24_28);
        t.tooltip_foreground = Color::hex(0xbf_ba_aa);
        t.selection = Color::hex(0xee_ee_ee).alpha(24.0 / 255.0);
        t.motion = MOTION_SECS;
        t
    }

    fn colours(t: &Theme) -> [Color; 27] {
        [
            t.background,
            t.foreground,
            t.surface,
            t.muted,
            t.muted_foreground,
            t.border,
            t.border_strong,
            t.accent,
            t.accent_hover,
            t.accent_active,
            t.accent_foreground,
            t.secondary,
            t.secondary_foreground,
            t.danger,
            t.danger_hover,
            t.danger_active,
            t.danger_foreground,
            t.success,
            t.success_foreground,
            t.warning,
            t.warning_foreground,
            t.ring,
            t.shadow,
            t.scrim,
            t.tooltip,
            t.tooltip_foreground,
            t.selection,
        ]
    }

    fn assert_close(a: &Theme, b: &Theme) {
        for (i, (x, y)) in colours(a).iter().zip(colours(b)).enumerate() {
            for (p, q) in [(x.r, y.r), (x.g, y.g), (x.b, y.b), (x.a, y.a)] {
                assert!((p - q).abs() <= 0.6 / 255.0, "token {i}: {x:?} vs {y:?}");
            }
        }
        assert!((a.radius - b.radius).abs() < f32::EPSILON);
        assert!((a.control_height - b.control_height).abs() < f32::EPSILON);
    }

    #[test]
    fn builtin_toml_matches_the_original_palettes() {
        let catalog = ThemeCatalog::builtin();
        assert!(
            catalog.diagnostics().is_empty(),
            "{:?}",
            catalog.diagnostics()
        );
        let ids: Vec<_> = catalog.themes().iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["klang-dark", "slate-dark", "slate-light"]);
        assert_close(&catalog.get("klang-dark").unwrap().ui, &legacy_klang_dark());
        let slate = Theme::dark()
            .with_base_color(BaseColor::Slate)
            .with_accent(Color::hex(0x3b_82_f6))
            .compact();
        assert_close(&catalog.get("slate-dark").unwrap().ui, &slate);
        let light = Theme::light()
            .with_base_color(BaseColor::Slate)
            .with_accent(Color::hex(0x25_63_eb))
            .compact();
        assert_close(&catalog.get("light").unwrap().ui, &light);
        assert_eq!(
            catalog
                .get("dark")
                .unwrap()
                .signal
                .strip_accent(Some("rose")),
            Color::hex(0xd9_73_9f)
        );
    }

    #[test]
    fn partial_theme_overrides_only_its_tokens() {
        let catalog = ThemeCatalog::with_files(vec![found(
            "ocean",
            "name = \"Ocean\"\ninherits = \"klang-dark\"\n[colors]\naccent = \"#2bb3c0\"\n\
             [signal]\nmeter_low = \"#00ff00\"\n[strips]\nblue = \"#123456\"\n",
        )]);
        assert_eq!(catalog.diagnostics(), []);
        let base = catalog.get("klang-dark").unwrap();
        let ocean = catalog.get("ocean").unwrap();
        assert_eq!(ocean.name, "Ocean");
        assert_eq!(ocean.source, ThemeSource::User);
        assert_eq!(ocean.ui.accent, Color::hex(0x2b_b3_c0));
        assert_eq!(ocean.ui.background, base.ui.background);
        assert_eq!(ocean.ui.surface, base.ui.surface);
        assert_eq!(ocean.signal.meter_low, Color::hex(0x00_ff_00));
        assert_eq!(ocean.signal.meter_high, base.signal.meter_high);
        assert_eq!(ocean.signal.strip_accent(None), Color::hex(0x12_34_56));
        assert_eq!(
            ocean.signal.strip_accent(Some("rose")),
            base.signal.strip_accent(Some("rose"))
        );
        assert_eq!(catalog.themes().last().unwrap().id, "ocean");
    }

    #[test]
    fn broken_themes_fall_back_with_diagnostics() {
        let bad = found(
            "bad",
            "inherits = \"klang-dark\"\n[colors]\naccent = \"blue\"\n",
        );
        let catalog = ThemeCatalog::with_files(vec![
            bad,
            found(
                "orphan",
                "inherits = \"nowhere\"\n[colors]\naccent = \"#ff0000\"\n",
            ),
            found("loop-a", "inherits = \"loop-b\"\n"),
            found("loop-b", "inherits = \"loop-a\"\n"),
            found("klang-dark", "appearance = \"light\"\n"),
            found("dark", "appearance = \"light\"\n"),
            found("Bad Name", "appearance = \"light\"\n"),
            found("orphan", "appearance = \"light\"\n"),
        ]);
        let messages: Vec<String> = catalog
            .diagnostics()
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(messages.len(), 8, "{messages:#?}");
        assert!(
            messages
                .iter()
                .any(|m| m.contains("\"dark\" is reserved") && m.contains("klang-dark"))
        );
        assert!(messages.iter().any(|m| m.contains("not a valid theme ID")));
        assert!(
            messages
                .iter()
                .any(|m| m.contains("duplicate theme ID \"orphan\""))
        );
        assert!(catalog.get("Bad Name").is_none());
        // `dark` still means the built-in, not the user's dark.toml.
        assert_eq!(catalog.get("dark").unwrap().id, "klang-dark");
        assert!(
            messages
                .iter()
                .any(|m| m.contains("bad.toml") && m.contains("skipped"))
        );
        assert!(
            messages
                .iter()
                .any(|m| m.contains("unknown theme \"nowhere\""))
        );
        assert!(messages.iter().any(|m| m.contains("cycle")));
        assert!(
            messages
                .iter()
                .any(|m| m.contains("\"klang-dark\" is reserved"))
        );
        assert!(catalog.get("bad").is_none());
        // Repaired themes still load, on top of the default.
        let orphan = catalog.get("orphan").unwrap();
        assert_eq!(orphan.ui.accent, Color::hex(0xff_00_00));
        assert_eq!(orphan.ui.background, catalog.default_theme().ui.background);
        assert!(catalog.get("loop-a").is_some());
        // The built-in was not replaced.
        assert_eq!(
            catalog.get("klang-dark").unwrap().appearance,
            ThemeAppearance::Dark
        );
    }

    #[test]
    fn root_themes_start_from_their_appearance() {
        let catalog = ThemeCatalog::with_files(vec![found(
            "paper",
            "appearance = \"light\"\n[colors]\naccent = \"#aa3300\"\n",
        )]);
        let paper = catalog.get("paper").unwrap();
        assert_eq!(paper.name, "paper");
        assert_eq!(paper.appearance, ThemeAppearance::Light);
        assert_eq!(paper.ui.background, Theme::light().compact().background);
        // Signal tokens it does not set derive from its own chrome.
        assert_eq!(paper.signal.eq_curve, Color::hex(0xaa_33_00));
    }
}
