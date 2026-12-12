//! Channel app picker state, custom auto-routing rule drafts, and client-side rule matching.

use klang_protocol::{AppStreamInfo, RoutingRule, RuleMatchField};

use crate::floating::FloatingPane;

/// Common PipeWire `media.role` values offered as quick chips in the custom rule builder.
pub(crate) const COMMON_MEDIA_ROLES: &[&str] =
    &["Game", "Music", "Communication", "Movie", "Production"];

/// An installed desktop application discovered from `.desktop` files, used so users can create
/// channel routing rules even when an app is not currently playing audio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledApp {
    /// Human-readable display name (`Name=` in `.desktop`).
    pub name: String,
    /// Executable basename (`Exec=` in `.desktop`, e.g. `"firefox"`, `"discord"`).
    pub binary: String,
}

/// Floating panel state for picking apps and managing auto-routing rules on one channel strip.
#[derive(Debug, Clone)]
pub struct ChannelPickerState {
    /// Reusable floating pane state holding the target virtual node ID and window geometry.
    pub pane: FloatingPane<String>,
    /// Search / quick-add filter text.
    pub search: String,
    /// Whether the custom rule builder footer is expanded.
    pub custom_open: bool,
    /// Selected match field in the custom rule builder.
    pub custom_field: RuleMatchField,
    /// Pattern text in the custom rule builder.
    pub custom_pattern: String,
    /// Whether any text input in the floating panel currently has focus.
    pub text_focused: bool,
}

impl Default for ChannelPickerState {
    fn default() -> Self {
        Self {
            pane: FloatingPane::new((200.0, 96.0), (360.0, 480.0), (310.0, 320.0)),
            search: String::new(),
            custom_open: false,
            custom_field: RuleMatchField::Binary,
            custom_pattern: String::new(),
            text_focused: false,
        }
    }
}

impl ChannelPickerState {
    /// Target virtual node ID currently open in the floating panel (`None` when closed).
    pub fn target(&self) -> Option<&str> {
        self.pane.target().map(String::as_str)
    }

    /// Opens the floating panel for `target_id` (or toggles it closed if already open on the
    /// same channel).
    pub fn toggle(&mut self, target_id: &str) {
        if self.pane.toggle(target_id.to_owned()) {
            self.search.clear();
            self.custom_pattern.clear();
        }
    }

    /// Opens the floating panel on `target_id` and resets the filter/custom draft.
    pub fn open(&mut self, target_id: &str) {
        self.pane.open(target_id.to_owned());
        self.search.clear();
        self.custom_pattern.clear();
    }

    /// Closes the floating panel.
    pub fn close(&mut self) {
        self.pane.close();
        self.text_focused = false;
    }
}

/// Draft state for the "+ Add rule" form in Settings -> Auto-routing rules.
#[derive(Debug, Clone)]
pub struct SettingsRuleDraft {
    /// Match field (`Binary`, `AppName`, `MediaRole`).
    pub match_field: RuleMatchField,
    /// Glob or exact pattern to match.
    pub pattern: String,
    /// Selected target virtual node ID.
    pub target: String,
    /// Whether the pattern input currently has focus.
    pub text_focused: bool,
}

impl Default for SettingsRuleDraft {
    fn default() -> Self {
        Self {
            match_field: RuleMatchField::Binary,
            pattern: String::new(),
            target: String::new(),
            text_focused: false,
        }
    }
}

/// Short human label for a [`RuleMatchField`].
pub(crate) const fn match_field_label(field: RuleMatchField) -> &'static str {
    match field {
        RuleMatchField::Binary => "Binary",
        RuleMatchField::AppName => "App name",
        RuleMatchField::MediaRole => "Media role",
    }
}

/// Compact badge label for a [`RuleMatchField`].
pub(crate) const fn match_field_chip(field: RuleMatchField) -> &'static str {
    match field {
        RuleMatchField::Binary => "bin",
        RuleMatchField::AppName => "app",
        RuleMatchField::MediaRole => "role",
    }
}

/// Case-insensitive glob matching (`*` and `?`), mirroring `klang-pw` auto-routing rules.
pub(crate) fn glob_matches(pattern: &str, value: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let v: Vec<char> = value.chars().collect();
    let (mut pat_idx, mut val_idx) = (0, 0);
    let mut star_pat: Option<usize> = None;
    let mut star_val = 0;

    while val_idx < v.len() {
        if p.get(pat_idx) == Some(&'*') {
            star_pat = Some(pat_idx);
            pat_idx += 1;
            star_val = val_idx;
            continue;
        }
        if let (Some(&pc), Some(&vc)) = (p.get(pat_idx), v.get(val_idx))
            && (pc == '?' || pc.to_lowercase().eq(vc.to_lowercase()))
        {
            pat_idx += 1;
            val_idx += 1;
            continue;
        }
        if let Some(sp) = star_pat {
            pat_idx = sp + 1;
            star_val += 1;
            val_idx = star_val;
            continue;
        }
        return false;
    }

    while p.get(pat_idx) == Some(&'*') {
        pat_idx += 1;
    }
    pat_idx == p.len()
}

/// Returns `true` when `(field, pattern)` matches `app`.
pub(crate) fn field_pattern_matches_app(
    field: RuleMatchField,
    pattern: &str,
    app: &AppStreamInfo,
) -> bool {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return false;
    }
    let candidate = match field {
        RuleMatchField::Binary => app.binary.as_deref(),
        RuleMatchField::AppName => Some(app.app_name.as_str()),
        RuleMatchField::MediaRole => app.media_role.as_deref(),
    };
    candidate.is_some_and(|val| glob_matches(trimmed, val))
}

/// Returns the best pattern and match field for creating a rule from an active stream.
pub(crate) fn rule_spec_for_app(app: &AppStreamInfo) -> (RuleMatchField, String) {
    if let Some(bin) = app
        .binary
        .as_deref()
        .map(str::trim)
        .filter(|b| !b.is_empty())
    {
        (RuleMatchField::Binary, bin.to_owned())
    } else {
        (RuleMatchField::AppName, app.app_name.clone())
    }
}

/// Finds an existing rule in `rules` targeting `target` that matches `(field, pattern)`.
pub(crate) fn find_exact_rule<'a>(
    rules: &'a [RoutingRule],
    target: &str,
    field: RuleMatchField,
    pattern: &str,
) -> Option<&'a RoutingRule> {
    rules.iter().find(|r| {
        r.target == target
            && r.match_field == field
            && r.pattern.eq_ignore_ascii_case(pattern.trim())
    })
}

/// Counts how many active streams in `apps` match `(field, pattern)`.
pub(crate) fn count_matching_apps(
    apps: &[AppStreamInfo],
    field: RuleMatchField,
    pattern: &str,
) -> usize {
    apps.iter()
        .filter(|app| field_pattern_matches_app(field, pattern, app))
        .count()
}

#[cfg(test)]
mod tests {
    use klang_protocol::{NodeId, StreamDirection};

    use super::*;

    fn sample_app(name: &str, binary: Option<&str>, role: Option<&str>) -> AppStreamInfo {
        AppStreamInfo {
            node_id: NodeId(10),
            app_name: name.to_owned(),
            direction: StreamDirection::StreamOut,
            media_name: None,
            binary: binary.map(str::to_owned),
            media_role: role.map(str::to_owned),
            gain_db: 0.0,
            muted: false,
            pid: None,
            icon_name: None,
            target_node_id: None,
            target_virtual_id: None,
        }
    }

    #[test]
    fn glob_matches_case_insensitively_with_wildcards() {
        assert!(glob_matches("firefox", "Firefox"));
        assert!(glob_matches("*chrom*", "google-chrome-stable"));
        assert!(glob_matches("wine?.exe", "wine6.exe"));
        assert!(!glob_matches("wine?.exe", "wine64.exe"));
        assert!(glob_matches("game", "Game"));
        assert!(glob_matches("*a", "*ba"));
        assert!(glob_matches("?", "İ"));
        assert!(!glob_matches("spotify", "discord"));
    }

    #[test]
    fn field_pattern_matches_expected_stream_metadata() {
        let discord = sample_app("Discord", Some("Discord"), Some("Communication"));
        let game = sample_app("Hades II", Some("Hades2.exe"), Some("Game"));

        assert!(field_pattern_matches_app(
            RuleMatchField::Binary,
            "discord",
            &discord
        ));
        assert!(field_pattern_matches_app(
            RuleMatchField::MediaRole,
            "Game",
            &game
        ));
        assert!(field_pattern_matches_app(
            RuleMatchField::AppName,
            "hades*",
            &game
        ));
        assert!(!field_pattern_matches_app(
            RuleMatchField::Binary,
            "",
            &discord
        ));
        assert_eq!(
            count_matching_apps(&[discord, game], RuleMatchField::MediaRole, "Game"),
            1
        );
    }

    #[test]
    fn picker_toggle_opens_switches_and_closes() {
        let mut picker = ChannelPickerState::default();
        assert_eq!(picker.target(), None);
        picker.toggle("comms");
        assert_eq!(picker.target(), Some("comms"));
        picker.search = "disc".to_owned();
        picker.toggle("music");
        assert_eq!(picker.target(), Some("music"));
        assert_eq!(picker.search, "");
        picker.toggle("music");
        assert_eq!(picker.target(), None);
    }
}
