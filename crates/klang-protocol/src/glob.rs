//! Case-insensitive wildcard matching shared by routing rules and MIDI port filters.
//!
//! Supports `*` (zero or more characters) and `?` (exactly one character). Unicode inputs are
//! compared by lowercase mapping per character, while ASCII inputs take a byte-level fast path.

/// Case-insensitive ASCII/Unicode wildcard matcher supporting `*` (0+ chars) and `?` (1 char).
pub fn glob_matches_ignore_case(pattern: &str, text: &str) -> bool {
    if pattern.is_ascii() && text.is_ascii() {
        return glob_matches(pattern.as_bytes(), text.as_bytes(), b'*', b'?', |a, b| {
            a.eq_ignore_ascii_case(&b)
        });
    }

    let pat: Vec<char> = pattern.chars().collect();
    let chars: Vec<char> = text.chars().collect();
    glob_matches(&pat, &chars, '*', '?', |a, b| {
        a.to_lowercase().eq(b.to_lowercase())
    })
}

fn glob_matches<T: Copy + PartialEq>(
    pat: &[T],
    text: &[T],
    star: T,
    question: T,
    eq: impl Fn(T, T) -> bool,
) -> bool {
    let (mut p_idx, mut t_idx) = (0_usize, 0_usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0_usize;

    while let Some(&tc) = text.get(t_idx) {
        match pat.get(p_idx).copied() {
            Some(pc) if pc == star => {
                star_idx = Some(p_idx);
                match_idx = t_idx;
                p_idx += 1;
            }
            Some(pc) if pc == question => {
                p_idx += 1;
                t_idx += 1;
            }
            Some(pc) if eq(pc, tc) => {
                p_idx += 1;
                t_idx += 1;
            }
            _ => {
                if let Some(s) = star_idx {
                    p_idx = s + 1;
                    match_idx += 1;
                    t_idx = match_idx;
                } else {
                    return false;
                }
            }
        }
    }

    while pat.get(p_idx).copied() == Some(star) {
        p_idx += 1;
    }

    p_idx == pat.len()
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
