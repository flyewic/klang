//! The theme file schema shared by built-in and user themes (`themes/*.toml`).
//!
//! A theme file sets semantic colour tokens. Every token is optional: a theme either names an
//! `appearance` (`"dark"` or `"light"`, which picks the base metrics and default colours) or
//! `inherits` another theme and overrides only what it sets.
//!
//! ```toml
//! name = "Ocean"
//! inherits = "klang-dark"
//!
//! [colors]
//! accent = "#2bb3c0"
//!
//! [signal]
//! meter_low = "#2bb3c0"
//!
//! [strips]
//! blue = "#2bb3c0"
//! ```

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

/// Whether `id` is usable as a theme ID (and file name).
pub fn is_theme_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

/// Longest `inherits` chain followed before giving up.
pub const MAX_THEME_DEPTH: usize = 16;

/// An sRGB colour written as `#rrggbb` or `#rrggbbaa`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ThemeColor {
    /// Red, green, blue, and alpha bytes.
    pub rgba: [u8; 4],
}

impl ThemeColor {
    /// An opaque colour.
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self {
            rgba: [r, g, b, 0xff],
        }
    }
}

impl std::str::FromStr for ThemeColor {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let invalid = || format!("colour {s:?} must be #rrggbb or #rrggbbaa (hex digits)");
        let hex = s.strip_prefix('#').ok_or_else(invalid)?;
        if !matches!(hex.len(), 6 | 8) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid());
        }
        let byte = |i: usize| {
            hex.get(i..i + 2)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
                .unwrap_or(0xff)
        };
        let alpha = if hex.len() == 8 { byte(6) } else { 0xff };
        Ok(Self {
            rgba: [byte(0), byte(2), byte(4), alpha],
        })
    }
}

impl fmt::Display for ThemeColor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [red, green, blue, alpha] = self.rgba;
        if alpha == 0xff {
            write!(f, "#{red:02x}{green:02x}{blue:02x}")
        } else {
            write!(f, "#{red:02x}{green:02x}{blue:02x}{alpha:02x}")
        }
    }
}

impl Serialize for ThemeColor {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for ThemeColor {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// Base look a root theme starts from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeAppearance {
    /// Light text on dark surfaces.
    Dark,
    /// Dark text on light surfaces.
    Light,
}

macro_rules! token_table {
    ($(#[$meta:meta])* $name:ident { $($(#[$fmeta:meta])* $field:ident),* $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(deny_unknown_fields)]
        pub struct $name {
            $(
                $(#[$fmeta])*
                #[serde(default, skip_serializing_if = "Option::is_none")]
                pub $field: Option<ThemeColor>,
            )*
        }

        impl $name {
            /// Fills every unset token from `base`.
            #[must_use]
            pub fn or(self, base: &Self) -> Self {
                Self { $($field: self.$field.or(base.$field)),* }
            }

            /// Names of every token in this table.
            pub const FIELDS: &'static [&'static str] = &[$(stringify!($field)),*];
        }
    };
}

token_table! {
    /// Chrome tokens: surfaces, 1 px hairlines, text, accents, and status colours.
    ThemeColors {
        /// Window canvas.
        background,
        /// Primary text.
        foreground,
        /// Cards, panels, and strips.
        surface,
        /// Wells, tracks, and inactive fills.
        muted,
        /// Secondary text.
        muted_foreground,
        /// 1 px hairlines.
        border,
        /// Emphasised hairlines.
        border_strong,
        /// Interactive accent.
        accent,
        /// Accent while hovered.
        accent_hover,
        /// Accent while pressed.
        accent_active,
        /// Text on the accent.
        accent_foreground,
        /// Secondary buttons.
        secondary,
        /// Text on secondary buttons.
        secondary_foreground,
        /// Destructive actions and errors.
        danger,
        /// Danger while hovered.
        danger_hover,
        /// Danger while pressed.
        danger_active,
        /// Text on danger.
        danger_foreground,
        /// Success and online states.
        success,
        /// Text on success.
        success_foreground,
        /// Warnings and pending states.
        warning,
        /// Text on warning.
        warning_foreground,
        /// Focus ring.
        ring,
        /// Drop shadows.
        shadow,
        /// Modal backdrop.
        scrim,
        /// Tooltip background.
        tooltip,
        /// Tooltip text.
        tooltip_foreground,
        /// Text selection.
        selection,
        /// Switch thumb color when off.
        switch_thumb_off,
    }
}

token_table! {
    /// Signal tokens: the only saturated colours in the UI.
    SignalColors {
        /// Meter zone below -12 dBFS.
        meter_low,
        /// Meter zone from -12 to -3 dBFS.
        meter_mid,
        /// Meter zone above -3 dBFS.
        meter_high,
        /// Gain-reduction bars.
        gain_reduction,
        /// EQ and dynamics response curves.
        eq_curve,
        /// Live spectrum behind the EQ.
        spectrum,
        /// Patchbay sink nodes.
        node_sink,
        /// Patchbay source nodes.
        node_source,
        /// Patchbay playback streams.
        node_stream_out,
        /// Patchbay capture streams.
        node_stream_in,
    }
}

/// One theme file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThemeFile {
    /// Display name (defaults to the file name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Theme ID this one starts from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherits: Option<String>,
    /// Base look of a root theme (inherited when unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appearance: Option<ThemeAppearance>,
    /// Chrome tokens.
    #[serde(default, skip_serializing_if = "is_default")]
    pub colors: ThemeColors,
    /// Signal tokens.
    #[serde(default, skip_serializing_if = "is_default")]
    pub signal: SignalColors,
    /// Channel strip accents by colour key (`blue`, `emerald`, `amber`, `violet`, `rose`,
    /// `cyan`, or any key a channel uses).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub strips: BTreeMap<String, ThemeColor>,
}

fn is_default<T: Default + PartialEq>(v: &T) -> bool {
    *v == T::default()
}

impl ThemeFile {
    /// Parses and validates theme TOML.
    ///
    /// # Errors
    /// Returns a message with the TOML line and column for syntax errors, unknown tokens, and
    /// bad colours, or the problem [`ThemeFile::validate`] found.
    pub fn from_toml(raw: &str) -> Result<Self, String> {
        let file: Self = toml::from_str(raw)
            .map_err(|err| format!("{}{}", err.message(), location(raw, &err)))?;
        file.validate()?;
        Ok(file)
    }

    /// Serializes as TOML.
    ///
    /// # Errors
    /// Returns the serializer's message if serialization fails.
    pub fn to_toml(&self) -> Result<String, String> {
        toml::to_string_pretty(self).map_err(|err| err.to_string())
    }

    /// Checks the fields that parsing cannot.
    ///
    /// # Errors
    /// Returns a message describing the first problem.
    pub fn validate(&self) -> Result<(), String> {
        if self.inherits.is_none() && self.appearance.is_none() {
            return Err(
                "set `inherits` (e.g. \"klang-dark\") or `appearance` (\"dark\" or \"light\")"
                    .to_owned(),
            );
        }
        if let Some(parent) = &self.inherits
            && !is_theme_id(parent)
        {
            return Err(format!(
                "`inherits = {parent:?}` is not a theme ID (lowercase letters, digits, `-`, `_`)"
            ));
        }
        if self.name.as_deref().is_some_and(|n| n.trim().is_empty()) {
            return Err("`name` must not be empty".to_owned());
        }
        Ok(())
    }

    /// This theme's tokens on top of `parent` (this file wins, `inherits` is dropped).
    #[must_use]
    pub fn over(self, parent: &Self) -> Self {
        let mut strips = parent.strips.clone();
        strips.extend(self.strips);
        Self {
            // A display name is not inherited: an unnamed theme is shown by its file ID.
            name: self.name,
            inherits: None,
            appearance: self.appearance.or(parent.appearance),
            colors: self.colors.or(&parent.colors),
            signal: self.signal.or(&parent.signal),
            strips,
        }
    }
}

fn location(raw: &str, err: &toml::de::Error) -> String {
    let Some(span) = err.span() else {
        return String::new();
    };
    let before = raw.get(..span.start).unwrap_or(raw);
    let line = before.matches('\n').count() + 1;
    let col = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    format!(" (line {line}, column {col})")
}

/// Why an `inherits` chain could not be followed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThemeChainError {
    /// A theme in the chain inherits one that does not exist.
    UnknownParent {
        /// Theme naming the parent.
        theme: String,
        /// Missing parent ID.
        parent: String,
    },
    /// The chain loops back on itself.
    Cycle(Vec<String>),
    /// The chain is longer than [`MAX_THEME_DEPTH`].
    TooDeep,
}

impl fmt::Display for ThemeChainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownParent { theme, parent } => {
                write!(f, "{theme:?} inherits unknown theme {parent:?}")
            }
            Self::Cycle(chain) => write!(f, "inheritance cycle: {}", chain.join(" → ")),
            Self::TooDeep => write!(f, "inheritance chain is deeper than {MAX_THEME_DEPTH}"),
        }
    }
}

impl std::error::Error for ThemeChainError {}

/// Flattens `id`'s `inherits` chain into one file with no parent.
///
/// # Errors
/// Returns [`ThemeChainError`] for unknown parents, cycles, or over-deep chains.
pub fn resolve_theme_chain<'a>(
    id: &str,
    lookup: impl Fn(&str) -> Option<&'a ThemeFile>,
) -> Result<ThemeFile, ThemeChainError> {
    let mut chain: Vec<&ThemeFile> = Vec::new();
    let mut ids: Vec<String> = vec![id.to_owned()];
    loop {
        let current = ids.last().map_or(id, String::as_str);
        let Some(file) = lookup(current) else {
            let theme = ids
                .len()
                .checked_sub(2)
                .and_then(|i| ids.get(i))
                .map_or(id, String::as_str);
            return Err(ThemeChainError::UnknownParent {
                theme: theme.to_owned(),
                parent: current.to_owned(),
            });
        };
        chain.push(file);
        let Some(parent) = &file.inherits else {
            break;
        };
        if ids.iter().any(|seen| seen == parent) {
            ids.push(parent.clone());
            return Err(ThemeChainError::Cycle(ids));
        }
        if ids.len() >= MAX_THEME_DEPTH {
            return Err(ThemeChainError::TooDeep);
        }
        ids.push(parent.clone());
    }
    let mut flat = ThemeFile::default();
    for file in chain.into_iter().rev() {
        flat = file.clone().over(&flat);
    }
    Ok(flat)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_parse_and_print_both_forms() {
        let c: ThemeColor = "#1A2b3c".parse().unwrap();
        assert_eq!(c.rgba, [0x1a, 0x2b, 0x3c, 0xff]);
        assert_eq!(c.to_string(), "#1a2b3c");
        let translucent: ThemeColor = "#1a2b3c80".parse().unwrap();
        assert_eq!(translucent.rgba, [0x1a, 0x2b, 0x3c, 0x80]);
        assert_eq!(translucent.to_string(), "#1a2b3c80");
        for bad in ["1a2b3c", "#12345", "#gg0000", "#1a2b3c8", "red"] {
            assert!(bad.parse::<ThemeColor>().is_err(), "{bad}");
        }
    }

    #[test]
    fn parse_errors_name_the_problem_and_line() {
        let bad_colour =
            ThemeFile::from_toml("inherits = \"klang-dark\"\n[colors]\naccent = \"blue\"\n")
                .unwrap_err();
        assert!(
            bad_colour.contains("#rrggbb") && bad_colour.contains("line 3"),
            "{bad_colour}"
        );
        let typo =
            ThemeFile::from_toml("inherits = \"klang-dark\"\n[colors]\naccnet = \"#ffffff\"\n")
                .unwrap_err();
        assert!(typo.contains("accnet"), "{typo}");
        let rootless = ThemeFile::from_toml("name = \"Lost\"\n").unwrap_err();
        assert!(rootless.contains("inherits"), "{rootless}");
    }

    fn themes(entries: &[(&str, &str)]) -> BTreeMap<String, ThemeFile> {
        entries
            .iter()
            .map(|(id, raw)| ((*id).to_owned(), ThemeFile::from_toml(raw).unwrap()))
            .collect()
    }

    #[test]
    fn inherits_overrides_only_what_it_sets() {
        let all = themes(&[
            (
                "base",
                "appearance = \"dark\"\nname = \"Base\"\n[colors]\naccent = \"#111111\"\nsurface = \"#222222\"\n[strips]\nblue = \"#0000ff\"\n",
            ),
            (
                "mid",
                "inherits = \"base\"\n[colors]\naccent = \"#333333\"\n[strips]\nrose = \"#ff00ff\"\n",
            ),
            (
                "top",
                "inherits = \"mid\"\nname = \"Top\"\n[signal]\nmeter_low = \"#00ff00\"\n",
            ),
        ]);
        let flat = resolve_theme_chain("top", |id| all.get(id)).unwrap();
        assert_eq!(flat.name.as_deref(), Some("Top"));
        assert_eq!(flat.appearance, Some(ThemeAppearance::Dark));
        assert_eq!(flat.inherits, None);
        assert_eq!(flat.colors.accent.unwrap().to_string(), "#333333");
        assert_eq!(flat.colors.surface.unwrap().to_string(), "#222222");
        assert_eq!(flat.signal.meter_low.unwrap().to_string(), "#00ff00");
        assert_eq!(flat.strips.len(), 2);
        let unnamed = resolve_theme_chain("mid", |id| all.get(id)).unwrap();
        assert_eq!(unnamed.name, None, "display names are not inherited");
    }

    #[test]
    fn error_columns_count_characters() {
        // `strips = { "blå" = "#ffffff", teal = ` is 37 characters but 38 bytes.
        let err = ThemeFile::from_toml(
            "inherits = \"klang-dark\"\nstrips = { \"blå\" = \"#ffffff\", teal = \"blue\" }\n",
        )
        .unwrap_err();
        assert!(err.contains("line 2, column 38"), "{err}");
    }

    #[test]
    fn chain_errors_are_reported() {
        let all = themes(&[
            ("a", "inherits = \"b\"\n"),
            ("b", "inherits = \"a\"\n"),
            ("orphan", "inherits = \"nowhere\"\n"),
        ]);
        assert_eq!(
            resolve_theme_chain("a", |id| all.get(id)),
            Err(ThemeChainError::Cycle(vec![
                "a".into(),
                "b".into(),
                "a".into()
            ]))
        );
        assert_eq!(
            resolve_theme_chain("orphan", |id| all.get(id)),
            Err(ThemeChainError::UnknownParent {
                theme: "orphan".into(),
                parent: "nowhere".into()
            })
        );
    }

    #[test]
    fn theme_files_roundtrip_through_toml() {
        let file = ThemeFile::from_toml(
            "name = \"X\"\nappearance = \"light\"\n[colors]\nring = \"#11223344\"\n[strips]\nteal = \"#00ffee\"\n",
        )
        .unwrap();
        assert_eq!(
            ThemeFile::from_toml(&file.to_toml().unwrap()).unwrap(),
            file
        );
    }
}

#[cfg(test)]
mod prop_tests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        /// Every colour prints in a form that parses back to itself.
        #[test]
        fn colours_roundtrip(rgba in any::<[u8; 4]>()) {
            let colour = ThemeColor { rgba };
            prop_assert_eq!(colour.to_string().parse::<ThemeColor>(), Ok(colour));
        }

        /// User theme files are untrusted: any text yields a theme or a message, never a panic.
        #[test]
        fn theme_files_never_panic(raw in "\\PC{0,200}") {
            drop(ThemeFile::from_toml(&raw));
        }

        /// Structured garbage inside a valid shape is still handled.
        #[test]
        fn colour_values_never_panic(value in "\\PC{0,12}") {
            let raw = format!("inherits = \"klang-dark\"\n[colors]\naccent = {value:?}\n");
            drop(ThemeFile::from_toml(&raw));
        }
    }
}
