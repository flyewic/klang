//! Persistent application auto-routing rule matcher.

use crate::model::PwNode;

/// Stream metadata field inspected by a [`MatchRule`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RuleField {
    /// Matches `application.process.binary`.
    Binary,
    /// Matches `application.name`.
    AppName,
    /// Matches `media.role`.
    MediaRole,
}

/// Persistent rule mapping matching application streams to a target node name or ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchRule {
    /// Stream metadata field to inspect.
    pub field: RuleField,
    /// Case-insensitive pattern supporting `*` and `?` wildcards.
    pub pattern: String,
    /// Target virtual or hardware node identifier (e.g. `"klang.sink.comms"`).
    pub target: String,
}

/// Returns the first matching rule's target for `stream`, or `None` if no rule matches.
pub fn match_stream_to_target<'a>(stream: &PwNode, rules: &'a [MatchRule]) -> Option<&'a str> {
    for rule in rules {
        let candidate = match rule.field {
            RuleField::Binary => stream.binary.as_deref(),
            RuleField::AppName => stream.application_name.as_deref(),
            RuleField::MediaRole => stream.media_role.as_deref(),
        };
        if let Some(value) = candidate
            && glob_matches_ignore_case(&rule.pattern, value)
        {
            return Some(rule.target.as_str());
        }
    }
    None
}

/// Case-insensitive ASCII/Unicode wildcard matcher supporting `*` (0+ chars) and `?` (1 char).
pub fn glob_matches_ignore_case(pattern: &str, text: &str) -> bool {
    if pattern.is_ascii() && text.is_ascii() {
        return glob_matches_ascii_ignore_case(pattern.as_bytes(), text.as_bytes());
    }

    let pat: Vec<char> = pattern.chars().collect();
    let chars: Vec<char> = text.chars().collect();

    let (mut p_idx, mut t_idx) = (0_usize, 0_usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0_usize;

    while let Some(&tc) = chars.get(t_idx) {
        match pat.get(p_idx).copied() {
            Some('*') => {
                star_idx = Some(p_idx);
                match_idx = t_idx;
                p_idx += 1;
            }
            Some('?') => {
                p_idx += 1;
                t_idx += 1;
            }
            Some(pc) if pc.to_lowercase().eq(tc.to_lowercase()) => {
                p_idx += 1;
                t_idx += 1;
            }
            _ => {
                if let Some(star) = star_idx {
                    p_idx = star + 1;
                    match_idx += 1;
                    t_idx = match_idx;
                } else {
                    return false;
                }
            }
        }
    }

    while pat.get(p_idx).copied() == Some('*') {
        p_idx += 1;
    }

    p_idx == pat.len()
}

fn glob_matches_ascii_ignore_case(pat: &[u8], text: &[u8]) -> bool {
    let (mut p_idx, mut t_idx) = (0_usize, 0_usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0_usize;

    while let Some(&tc) = text.get(t_idx) {
        match pat.get(p_idx).copied() {
            Some(b'*') => {
                star_idx = Some(p_idx);
                match_idx = t_idx;
                p_idx += 1;
            }
            Some(b'?') => {
                p_idx += 1;
                t_idx += 1;
            }
            Some(pc) if pc.eq_ignore_ascii_case(&tc) => {
                p_idx += 1;
                t_idx += 1;
            }
            _ => {
                if let Some(star) = star_idx {
                    p_idx = star + 1;
                    match_idx += 1;
                    t_idx = match_idx;
                } else {
                    return false;
                }
            }
        }
    }

    while pat.get(p_idx).copied() == Some(b'*') {
        p_idx += 1;
    }

    p_idx == pat.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{MediaClass, NodeId};

    fn sample_stream(app: &str, bin: &str, role: Option<&str>) -> PwNode {
        PwNode {
            id: NodeId(100),
            name: app.to_owned(),
            description: app.to_owned(),
            media_class: MediaClass::StreamOutputAudio,
            klang_managed: false,
            passive: false,
            application_name: Some(app.to_owned()),
            binary: Some(bin.to_owned()),
            media_role: role.map(ToOwned::to_owned),
            target_object: None,
            device_serial: None,
            bluetooth_address: None,
            gain_db: 0.0,
            muted: false,
        }
    }

    #[test]
    fn glob_matches_case_insensitively_with_wildcards() {
        assert!(glob_matches_ignore_case("discord*", "DiscordCanary"));
        assert!(glob_matches_ignore_case("*firefox*", "org.mozilla.Firefox"));
        assert!(glob_matches_ignore_case("obs-?", "obs-1"));
        assert!(!glob_matches_ignore_case("obs-?", "obs-12"));
        assert!(!glob_matches_ignore_case("spotify", "firefox"));
    }

    #[test]
    fn glob_preserves_unicode_char_boundaries_for_single_char_wildcard() {
        // U+0130 ('İ') expands to two chars when lowercased ('i' + U+0307).
        assert!(glob_matches_ignore_case("?", "İ"));
        assert!(glob_matches_ignore_case("a?b", "aİb"));
        assert!(glob_matches_ignore_case("İ", "İ"));
    }

    #[test]
    fn glob_star_always_acts_as_wildcard_even_on_literal_star_text() {
        assert!(glob_matches_ignore_case("*a", "*ba"));
        assert!(glob_matches_ignore_case("*a", "***ba"));
        assert!(glob_matches_ignore_case("**a", "ba"));
        assert!(glob_matches_ignore_case("*", "*"));
        assert!(glob_matches_ignore_case("", ""));
        assert!(glob_matches_ignore_case("*", ""));
        assert!(!glob_matches_ignore_case("?*", ""));
        assert!(!glob_matches_ignore_case("*a", "*b"));
    }

    #[test]
    fn matches_first_applicable_rule_by_field() {
        let rules = vec![
            MatchRule {
                field: RuleField::Binary,
                pattern: "discord*".to_owned(),
                target: "klang.sink.comms".to_owned(),
            },
            MatchRule {
                field: RuleField::MediaRole,
                pattern: "music".to_owned(),
                target: "klang.sink.media".to_owned(),
            },
        ];

        let discord = sample_stream("Discord", "DiscordPTB", Some("Communication"));
        assert_eq!(
            match_stream_to_target(&discord, &rules),
            Some("klang.sink.comms")
        );

        let spotify = sample_stream("Spotify", "spotify", Some("Music"));
        assert_eq!(
            match_stream_to_target(&spotify, &rules),
            Some("klang.sink.media")
        );

        let browser = sample_stream("Firefox", "firefox", Some("Browser"));
        assert_eq!(match_stream_to_target(&browser, &rules), None);
    }
}
