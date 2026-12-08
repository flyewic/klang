//! Klang UI themes: Dark Discord (default), Precision Slate Dark, and Precision Slate Light.

use cpui::{BaseColor, Color, Theme};

/// Snappy 80 ms transition duration across all Klang themes.
const MOTION_SECS: f32 = 0.08;

/// Selectable UI theme preset.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ThemeMode {
    /// Default Dark Discord palette (`#1a1a1e` canvas, `#121214` surface, `#5197ed` accent).
    #[default]
    DarkDiscord,
    /// Precision Slate dark palette.
    SlateDark,
    /// Precision Slate light palette.
    SlateLight,
}

impl ThemeMode {
    /// Human-readable display label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::DarkDiscord => "Klang Dark",
            Self::SlateDark => "Slate Dark",
            Self::SlateLight => "Slate Light",
        }
    }

    /// Parses a CLI `--theme` name (`"dark"`, `"slate-dark"`, `"light"`).
    pub fn from_name(name: &str) -> Self {
        match name {
            "light" | "slate-light" => Self::SlateLight,
            "slate-dark" => Self::SlateDark,
            _ => Self::DarkDiscord,
        }
    }
}

/// Dark Discord theme (`docs/design.md`).
pub fn dark_discord_theme() -> Theme {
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

/// Precision Slate dark theme.
pub fn slate_dark_theme() -> Theme {
    let mut t = Theme::dark()
        .with_base_color(BaseColor::Slate)
        .with_accent(Color::hex(0x3b_82_f6))
        .compact();
    t.motion = MOTION_SECS;
    t
}

/// Precision Slate light theme.
pub fn light_theme() -> Theme {
    let mut t = Theme::light()
        .with_base_color(BaseColor::Slate)
        .with_accent(Color::hex(0x25_63_eb))
        .compact();
    t.motion = MOTION_SECS;
    t
}

/// Default dark theme for Klang (Dark Discord).
pub fn dark_theme() -> Theme {
    dark_discord_theme()
}

/// Resolves a CPUI [`Theme`] from a [`ThemeMode`].
pub fn theme_for_mode(mode: ThemeMode) -> Theme {
    match mode {
        ThemeMode::DarkDiscord => dark_discord_theme(),
        ThemeMode::SlateDark => slate_dark_theme(),
        ThemeMode::SlateLight => light_theme(),
    }
}

/// Resolves a CPUI [`Theme`] from a CLI `--theme` name (`"dark"`, `"slate-dark"`, `"light"`).
pub fn theme_by_name(name: &str) -> Theme {
    match name {
        "light" | "slate-light" => light_theme(),
        "slate-dark" => slate_dark_theme(),
        _ => dark_discord_theme(),
    }
}

/// Resolves a strip accent color key to a semantic hue.
pub fn strip_accent(key: Option<&str>) -> Color {
    match key.unwrap_or("blue") {
        "emerald" => Color::hex(0x4d_93_75),
        "amber" => Color::hex(0xe6_cc_77),
        "violet" => Color::hex(0x8b_92_d8),
        "rose" => Color::hex(0xd9_73_9f),
        "cyan" => Color::hex(0x5e_aa_b5),
        _ => Color::hex(0x51_97_ed),
    }
}
