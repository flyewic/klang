//! Controller surfaces: declarative TOML templates, applying captures, and discover-mode layout.

use std::collections::{BTreeMap, HashSet};

use klang_config::{ConfigStore, MidiSurfaceConfig};
use klang_protocol::{
    MidiControl, MidiControlKind, MidiDetectedControl, MidiMatcher, MidiSurface,
    MidiSurfaceTemplate,
};
use tracing::warn;

use super::convert::surface_from_config;

const BUILTIN_TEMPLATE_TOMLS: &[(&str, &str)] = &[
    (
        "sz-minicontrol",
        include_str!("../../templates/sz-minicontrol.toml"),
    ),
    (
        "nanokontrol2",
        include_str!("../../templates/nanokontrol2.toml"),
    ),
    (
        "akai-midimix",
        include_str!("../../templates/akai-midimix.toml"),
    ),
    (
        "akai-mpd218",
        include_str!("../../templates/akai-mpd218.toml"),
    ),
    (
        "behringer-xtouch-mini",
        include_str!("../../templates/behringer-xtouch-mini.toml"),
    ),
    (
        "novation-launch-control-xl",
        include_str!("../../templates/novation-launch-control-xl.toml"),
    ),
    (
        "arturia-beatstep",
        include_str!("../../templates/arturia-beatstep.toml"),
    ),
    (
        "rotary-deck-6x12",
        include_str!("../../templates/rotary-deck-6x12.toml"),
    ),
];

/// Built-in declarative TOML templates embedded into `klang-control` (parsed once).
pub(crate) fn builtin_templates() -> Vec<MidiSurfaceTemplate> {
    static CACHE: std::sync::OnceLock<Vec<MidiSurfaceTemplate>> = std::sync::OnceLock::new();
    CACHE
        .get_or_init(|| {
            BUILTIN_TEMPLATE_TOMLS
                .iter()
                .filter_map(|&(id, raw)| match toml::from_str::<MidiSurfaceConfig>(raw) {
                    Ok(cfg) => Some(template_from_config(&cfg)),
                    Err(err) => {
                        warn!(template = id, error = %err, "failed to parse built-in MIDI surface template");
                        None
                    }
                })
                .collect()
        })
        .clone()
}

/// Built-in templates merged with user/system TOML templates from
/// `$XDG_CONFIG_HOME/klang/midi-templates/*.toml` (and `/etc/klang/midi-templates/` fallback).
///
/// User templates with the same `id` override built-in templates. Matchers remain template
/// guesses until confirmed by walking the board.
pub(crate) fn templates(store: &ConfigStore) -> Vec<MidiSurfaceTemplate> {
    let mut by_id: BTreeMap<String, MidiSurfaceTemplate> = BTreeMap::new();
    for t in builtin_templates() {
        by_id.insert(t.id.clone(), t);
    }
    let (disk, warnings) = store.discover_midi_templates();
    for msg in warnings {
        warn!("{msg}");
    }
    for cfg in disk {
        let t = template_from_config(&cfg);
        by_id.insert(t.id.clone(), t);
    }
    by_id.into_values().collect()
}

fn template_from_config(cfg: &MidiSurfaceConfig) -> MidiSurfaceTemplate {
    let surface = surface_from_config(cfg);
    let description = cfg
        .description
        .clone()
        .unwrap_or_else(|| format!("{} controls", surface.controls.len()));
    MidiSurfaceTemplate {
        id: surface.id.clone(),
        name: surface.name.clone(),
        description,
        surface,
    }
}

/// Matchers a capture session must ignore: every confirmed control except `except`.
pub(crate) fn confirmed_matchers(
    surface: &MidiSurface,
    except: Option<&str>,
) -> HashSet<MidiMatcher> {
    surface
        .controls
        .iter()
        .filter(|c| c.confirmed && Some(c.id.as_str()) != except)
        .filter_map(|c| c.matcher)
        .collect()
}

/// Writes a captured control into `surface.controls[control_id]`.
///
/// The template's shape is kept when it agrees with what was detected (a template fader stays a
/// fader even though faders and knobs look identical on the wire); a relative encoder or a
/// button contradicting the template wins. Unconfirmed guesses on other controls that collide
/// with the captured matcher are cleared. Returns `false` if the control does not exist.
pub(crate) fn apply_capture(
    surface: &mut MidiSurface,
    control_id: &str,
    port_name: &str,
    detected: MidiDetectedControl,
) -> bool {
    if !surface.controls.iter().any(|c| c.id == control_id) {
        return false;
    }
    for other in &mut surface.controls {
        if other.id != control_id && !other.confirmed && other.matcher == Some(detected.matcher) {
            other.matcher = None;
        }
    }
    let Some(c) = surface.controls.iter_mut().find(|c| c.id == control_id) else {
        return false;
    };
    c.matcher = Some(detected.matcher);
    c.confirmed = true;
    c.input = detected.input;
    c.kind = reconcile_kind(c.kind, detected.kind);
    if surface.device.is_none() {
        surface.device = Some(port_name.to_owned());
    }
    true
}

const fn reconcile_kind(template: MidiControlKind, detected: MidiControlKind) -> MidiControlKind {
    use MidiControlKind::{Button, Encoder, Fader, Knob, Pad};
    match (template, detected) {
        (Fader | Knob, Knob) | (Button | Pad, Pad) => template,
        (_, Encoder) => Encoder,
        (Encoder, Knob) => Knob,
        (_, d) => d,
    }
}

/// Next free control ID of the form `{kind}-{n}`.
fn next_control_id(surface: &MidiSurface, kind: MidiControlKind) -> String {
    let stem = kind.label().to_lowercase();
    (1..=surface.controls.len() + 1)
        .map(|n| format!("{stem}-{n}"))
        .find(|id| surface.control(id).is_none())
        .unwrap_or_else(|| format!("{stem}-x"))
}

/// Adds a control discovered by moving it, then lays out every discovered control again.
///
/// `discovered` lists the IDs discovered in this session (layout only rearranges those, below
/// any controls the surface already had). Returns the new control's ID.
pub(crate) fn add_discovered(
    surface: &mut MidiSurface,
    discovered: &mut Vec<String>,
    port_name: &str,
    detected: MidiDetectedControl,
) -> String {
    let id = next_control_id(surface, detected.kind);
    surface.controls.push(MidiControl {
        id: id.clone(),
        label: None,
        kind: detected.kind,
        col: 0,
        row: 0,
        row_span: 1,
        col_span: 1,
        matcher: Some(detected.matcher),
        confirmed: true,
        input: detected.input,
        feedback: None,
    });
    discovered.push(id.clone());
    if surface.device.is_none() {
        surface.device = Some(port_name.to_owned());
    }
    auto_layout(surface, discovered);
    id
}

/// Ordering class of a row: knobs and encoders on top, buttons in the middle, faders at the
/// bottom, as on nearly every channel-strip controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum RowClass {
    Rotary,
    Button,
    Fader,
}

/// Groups `ids` into rows of consecutively numbered controls of the same family and stacks
/// them into channel strips; singles go to an extras column on the right.
fn auto_layout(surface: &mut MidiSurface, ids: &[String]) {
    let first_row = surface
        .controls
        .iter()
        .filter(|c| !ids.contains(&c.id))
        .map(|c| c.row + 1)
        .max()
        .unwrap_or(0);

    // (family key, number, id) for every discovered control.
    let mut items: Vec<(Family, u8, String)> = surface
        .controls
        .iter()
        .filter(|c| ids.contains(&c.id))
        .filter_map(|c| {
            let m = c.matcher?;
            let (num, msg) = match m {
                MidiMatcher::Cc {
                    channel,
                    controller,
                } => (controller, (0, channel)),
                MidiMatcher::Note { channel, note } => (note, (1, channel)),
                MidiMatcher::PitchBend { channel } => (channel, (2, 0)),
                MidiMatcher::ProgramChange { channel } => (channel, (3, 0)),
            };
            let class = match c.kind {
                MidiControlKind::Knob | MidiControlKind::Fader => FamilyKind::Absolute,
                MidiControlKind::Encoder => FamilyKind::Encoder,
                MidiControlKind::Button | MidiControlKind::Pad => FamilyKind::Button,
            };
            Some((
                Family {
                    kind: class,
                    msg_type: msg.0,
                    channel: msg.1,
                },
                num,
                c.id.clone(),
            ))
        })
        .collect();
    items.sort();

    // Split into runs of consecutive numbers within a family.
    let mut runs: Vec<(Family, Vec<String>, u8)> = Vec::new();
    let mut prev: Option<(Family, u8)> = None;
    for (family, num, id) in items {
        let continues = prev.is_some_and(|(f, n)| f == family && num == n.wrapping_add(1));
        if continues && let Some(run) = runs.last_mut() {
            run.1.push(id);
        } else {
            runs.push((family, vec![id], num));
        }
        prev = Some((family, num));
    }

    let (rows, singles): (Vec<_>, Vec<_>) = runs.into_iter().partition(|r| r.1.len() >= 2);
    // The lowest-numbered absolute row is the faders (true for most controllers, which number
    // faders first); other absolute rows are knobs. Pitch-bend faders are always faders.
    let fader_run = rows
        .iter()
        .filter(|r| r.0.kind == FamilyKind::Absolute)
        .min_by_key(|r| r.2)
        .map(|r| r.1.clone());
    let mut ordered: Vec<(RowClass, u8, Vec<String>)> = rows
        .into_iter()
        .map(|(family, run_ids, first)| {
            let class = match family.kind {
                FamilyKind::Button => RowClass::Button,
                FamilyKind::Absolute if Some(&run_ids) == fader_run.as_ref() => RowClass::Fader,
                FamilyKind::Encoder | FamilyKind::Absolute => RowClass::Rotary,
            };
            (class, first, run_ids)
        })
        .collect();
    ordered.sort_by_key(|r| (r.0, r.1));

    let width = ordered.iter().map(|r| r.2.len()).max().unwrap_or(0);
    let mut row = first_row;
    for (class, _, run_ids) in &ordered {
        for (col, id) in run_ids.iter().enumerate() {
            if let Some(c) = surface.controls.iter_mut().find(|c| c.id == *id) {
                c.col = u8::try_from(col).unwrap_or(u8::MAX);
                c.row = row;
                if c.kind == MidiControlKind::Knob || c.kind == MidiControlKind::Fader {
                    c.kind = if *class == RowClass::Fader {
                        MidiControlKind::Fader
                    } else {
                        MidiControlKind::Knob
                    };
                }
            }
        }
        row = row.saturating_add(1);
    }

    // Singles stack in an extras column to the right (wrapping into further columns).
    let extras_col = u8::try_from(width).unwrap_or(u8::MAX);
    let column_height = u8::try_from(ordered.len().max(3)).unwrap_or(3);
    for (idx, (_, run_ids, _)) in singles.iter().enumerate() {
        let idx = u8::try_from(idx).unwrap_or(u8::MAX);
        if let Some(c) = surface
            .controls
            .iter_mut()
            .find(|c| run_ids.contains(&c.id))
        {
            c.col = extras_col.saturating_add(idx / column_height);
            c.row = first_row.saturating_add(idx % column_height);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum FamilyKind {
    Absolute,
    Encoder,
    Button,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Family {
    kind: FamilyKind,
    msg_type: u8,
    channel: u8,
}

#[cfg(test)]
mod tests {
    use klang_protocol::MidiInputMode;

    use super::*;

    fn cc(controller: u8) -> MidiMatcher {
        MidiMatcher::Cc {
            channel: 0,
            controller,
        }
    }

    fn nanokontrol2() -> MidiSurfaceTemplate {
        builtin_templates()
            .into_iter()
            .find(|t| t.id == "nanokontrol2")
            .unwrap()
    }

    fn detected(controller: u8, kind: MidiControlKind) -> MidiDetectedControl {
        MidiDetectedControl {
            matcher: cc(controller),
            kind,
            input: MidiInputMode::Absolute,
        }
    }

    fn empty() -> MidiSurface {
        MidiSurface {
            id: "x".to_owned(),
            name: "X".to_owned(),
            port_match: None,
            device: None,
            shift: None,
            controls: Vec::new(),
        }
    }

    #[test]
    fn templates_validate_and_have_unique_matchers() {
        let list = builtin_templates();
        assert_eq!(list.len(), BUILTIN_TEMPLATE_TOMLS.len());
        for t in list {
            assert!(!t.surface.controls.is_empty(), "{} has no controls", t.id);
            super::super::convert::validate_surface(&t.surface).unwrap();
            let mut seen = HashSet::new();
            for c in &t.surface.controls {
                if let Some(m) = c.matcher {
                    assert!(seen.insert(m), "{} reuses {m:?}", t.id);
                }
            }
        }
    }

    #[test]
    fn discovery_in_random_order_builds_strips() {
        // nanoKONTROL2-like: faders CC 0..3, knobs CC 16..19, mute buttons CC 48..51, and a lone
        // play button (CC 41), moved in a scrambled order.
        let mut s = empty();
        let mut found = Vec::new();
        let order = [
            (17, MidiControlKind::Knob),
            (2, MidiControlKind::Knob),
            (48, MidiControlKind::Button),
            (41, MidiControlKind::Button),
            (0, MidiControlKind::Knob),
            (19, MidiControlKind::Knob),
            (51, MidiControlKind::Button),
            (1, MidiControlKind::Knob),
            (16, MidiControlKind::Knob),
            (49, MidiControlKind::Button),
            (3, MidiControlKind::Knob),
            (18, MidiControlKind::Knob),
            (50, MidiControlKind::Button),
        ];
        for (num, kind) in order {
            add_discovered(&mut s, &mut found, "Port", detected(num, kind));
        }
        let at = |num: u8| {
            let c = s
                .controls
                .iter()
                .find(|c| c.matcher == Some(cc(num)))
                .unwrap();
            (c.kind, c.col, c.row)
        };
        // Knobs on top, buttons in the middle, faders at the bottom; strip i = column i.
        assert_eq!(at(16), (MidiControlKind::Knob, 0, 0));
        assert_eq!(at(19), (MidiControlKind::Knob, 3, 0));
        assert_eq!(at(48), (MidiControlKind::Button, 0, 1));
        assert_eq!(at(51), (MidiControlKind::Button, 3, 1));
        assert_eq!(at(0), (MidiControlKind::Fader, 0, 2));
        assert_eq!(at(3), (MidiControlKind::Fader, 3, 2));
        // The lone transport button lands in the extras column.
        assert_eq!(at(41), (MidiControlKind::Button, 4, 0));
        assert_eq!(s.device.as_deref(), Some("Port"));
    }

    #[test]
    fn capture_keeps_template_shape_and_clears_colliding_guesses() {
        let mut s = nanokontrol2().surface;
        // The user's unit sends CC 17 for knob 1 (template guessed 16, and 17 for knob 2).
        assert!(apply_capture(
            &mut s,
            "knob-1",
            "nanoKONTROL2 MIDI 1",
            detected(17, MidiControlKind::Knob)
        ));
        let k1 = s.control("knob-1").unwrap();
        assert_eq!(k1.matcher, Some(cc(17)));
        assert!(k1.confirmed);
        assert_eq!(k1.kind, MidiControlKind::Knob);
        assert_eq!(s.control("knob-2").unwrap().matcher, None);
        // A template fader stays a fader.
        apply_capture(&mut s, "fader-1", "p", detected(0, MidiControlKind::Knob));
        assert_eq!(s.control("fader-1").unwrap().kind, MidiControlKind::Fader);
        // An encoder overrides a template knob.
        apply_capture(
            &mut s,
            "knob-3",
            "p",
            detected(18, MidiControlKind::Encoder),
        );
        assert_eq!(s.control("knob-3").unwrap().kind, MidiControlKind::Encoder);
        assert_eq!(s.device.as_deref(), Some("nanoKONTROL2 MIDI 1"));
        let ignore = confirmed_matchers(&s, Some("knob-1"));
        assert!(!ignore.contains(&cc(17)));
        assert!(ignore.contains(&cc(0)));
        assert!(!apply_capture(
            &mut s,
            "nope",
            "p",
            detected(1, MidiControlKind::Knob)
        ));
    }

    #[test]
    fn all_builtin_templates_parse_validate_and_have_unique_ids() {
        let mut seen_ids = HashSet::new();
        for &(file_id, raw) in BUILTIN_TEMPLATE_TOMLS {
            let cfg: MidiSurfaceConfig = toml::from_str(raw)
                .unwrap_or_else(|err| panic!("built-in template {file_id} failed to parse: {err}"));
            cfg.validate().unwrap_or_else(|err| {
                panic!("built-in template {file_id} failed validation: {err}")
            });
            assert_eq!(cfg.id, file_id);
            assert!(
                seen_ids.insert(cfg.id.clone()),
                "duplicate template id {}",
                cfg.id
            );
            assert!(
                !cfg.controls.is_empty(),
                "built-in template {file_id} has no controls"
            );
            assert!(
                cfg.port_match.as_deref().is_some_and(|p| !p.is_empty()),
                "built-in template {file_id} is missing port_match"
            );
            let mut occupied: HashSet<(u8, u8)> = HashSet::new();
            for c in &cfg.controls {
                let cs = c.col_span.max(1);
                let rs = c.row_span.max(1);
                for dc in 0..cs {
                    for dr in 0..rs {
                        let cell = (c.col + dc, c.row + dr);
                        assert!(
                            occupied.insert(cell),
                            "built-in template {file_id} has overlapping controls at {cell:?} (control {})",
                            c.id
                        );
                    }
                }
            }
        }
        assert!(
            builtin_templates().len() >= 8,
            "expected at least 8 built-in templates"
        );
    }
}
