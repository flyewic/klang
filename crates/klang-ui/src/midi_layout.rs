//! Form-factor presets and grid-editing operations for custom [`MidiSurface`] boards.

use klang_protocol::{
    MidiControl, MidiControlKind, MidiInputMode, MidiRelativeEncoding, MidiSurface,
};

/// Maximum grid column index (0-based) offered in the interactive layout editor.
pub(crate) const MAX_EDITOR_COL: u8 = 23;
/// Maximum grid row index (0-based) offered in the interactive layout editor.
pub(crate) const MAX_EDITOR_ROW: u8 = 15;

/// Quick-start controller form-factor presets for custom boards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FormFactorPreset {
    PadGrid4x4,
    FaderBank8,
    KnobsAndTransport,
    RotaryDeck2x4,
}

impl FormFactorPreset {
    pub(crate) const ALL: [Self; 4] = [
        Self::PadGrid4x4,
        Self::FaderBank8,
        Self::KnobsAndTransport,
        Self::RotaryDeck2x4,
    ];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::PadGrid4x4 => "4x4 Pad Grid",
            Self::FaderBank8 => "8 Faders + Mutes",
            Self::KnobsAndTransport => "8 Knobs + Transport",
            Self::RotaryDeck2x4 => "2x4 Encoders",
        }
    }

    pub(crate) const fn default_name(self) -> &'static str {
        match self {
            Self::PadGrid4x4 => "4x4 Pad Grid",
            Self::FaderBank8 => "8x1 Fader Bank",
            Self::KnobsAndTransport => "Knobs & Transport",
            Self::RotaryDeck2x4 => "Rotary Deck",
        }
    }
}

fn new_control(
    id: String,
    label: Option<String>,
    kind: MidiControlKind,
    col: u8,
    row: u8,
) -> MidiControl {
    let input = if kind == MidiControlKind::Encoder {
        MidiInputMode::Relative {
            encoding: MidiRelativeEncoding::default(),
        }
    } else {
        MidiInputMode::Absolute
    };
    MidiControl {
        id,
        label,
        kind,
        col,
        row,
        row_span: 1,
        col_span: 1,
        matcher: None,
        confirmed: false,
        input,
        feedback: None,
    }
}

/// Builds a fresh [`MidiSurface`] from one of the quick-start form-factor presets.
pub(crate) fn build_preset_surface(
    id: String,
    name: String,
    preset: FormFactorPreset,
) -> MidiSurface {
    let mut controls = Vec::new();
    match preset {
        FormFactorPreset::PadGrid4x4 => {
            for row in 0..4_u8 {
                for col in 0..4_u8 {
                    let num = row * 4 + col + 1;
                    controls.push(new_control(
                        format!("pad-{num}"),
                        Some(format!("P{num}")),
                        MidiControlKind::Pad,
                        col,
                        row,
                    ));
                }
            }
        }
        FormFactorPreset::FaderBank8 => {
            for col in 0..8_u8 {
                let n = col + 1;
                controls.push(new_control(
                    format!("mute-{n}"),
                    Some(format!("M{n}")),
                    MidiControlKind::Button,
                    col,
                    0,
                ));
                controls.push(new_control(
                    format!("fader-{n}"),
                    Some(format!("F{n}")),
                    MidiControlKind::Fader,
                    col,
                    1,
                ));
            }
        }
        FormFactorPreset::KnobsAndTransport => {
            let transport = [
                ("rewind", "◀◀", 0, 0),
                ("forward", "▶▶", 1, 0),
                ("stop", "■", 0, 1),
                ("play", "▶", 1, 1),
                ("record", "●", 0, 2),
            ];
            for (cid, lbl, col, row) in transport {
                controls.push(new_control(
                    cid.to_owned(),
                    Some(lbl.to_owned()),
                    MidiControlKind::Button,
                    col,
                    row,
                ));
            }
            for i in 0..8_u8 {
                let n = i + 1;
                controls.push(new_control(
                    format!("knob-{n}"),
                    Some(format!("K{n}")),
                    MidiControlKind::Knob,
                    i + 2,
                    0,
                ));
                controls.push(new_control(
                    format!("btn-{n}"),
                    Some(format!("B{n}")),
                    MidiControlKind::Button,
                    i + 2,
                    1,
                ));
            }
        }
        FormFactorPreset::RotaryDeck2x4 => {
            for row in 0..2_u8 {
                for col in 0..4_u8 {
                    let n = row * 4 + col + 1;
                    controls.push(new_control(
                        format!("encoder-{n}"),
                        Some(format!("E{n}")),
                        MidiControlKind::Encoder,
                        col,
                        row,
                    ));
                }
            }
        }
    }
    MidiSurface {
        id,
        name,
        port_match: None,
        device: None,
        shift: None,
        controls,
    }
}

/// Returns a unique slug ID for a new control of `kind` on `surface`.
pub(crate) fn next_control_id(surface: &MidiSurface, kind: MidiControlKind) -> String {
    let prefix = match kind {
        MidiControlKind::Fader => "fader",
        MidiControlKind::Knob => "knob",
        MidiControlKind::Encoder => "encoder",
        MidiControlKind::Button => "button",
        MidiControlKind::Pad => "pad",
    };
    let mut n = 1_u32;
    loop {
        let candidate = format!("{prefix}-{n}");
        if !surface.controls.iter().any(|c| c.id == candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// Returns whether cell `(col, row)` is covered by any control on `surface`, optionally
/// excluding one control ID (e.g. when moving or resizing that control).
pub(crate) fn cell_occupied(
    surface: &MidiSurface,
    col: u8,
    row: u8,
    ignore_id: Option<&str>,
) -> bool {
    surface.controls.iter().any(|c| {
        if ignore_id == Some(c.id.as_str()) {
            return false;
        }
        let col_end = c.col.saturating_add(c.col_span.max(1));
        let row_end = c.row.saturating_add(c.row_span.max(1));
        col >= c.col && col < col_end && row >= c.row && row < row_end
    })
}

/// Returns whether a rectangle `(col, row, col_span, row_span)` fits without overlapping
/// other controls on `surface`.
pub(crate) fn rect_free(
    surface: &MidiSurface,
    col: u8,
    row: u8,
    col_span: u8,
    row_span: u8,
    ignore_id: Option<&str>,
) -> bool {
    let cs = col_span.max(1);
    let rs = row_span.max(1);
    for dc in 0..cs {
        for dr in 0..rs {
            let Some(c) = col.checked_add(dc) else {
                return false;
            };
            let Some(r) = row.checked_add(dr) else {
                return false;
            };
            if c > MAX_EDITOR_COL || r > MAX_EDITOR_ROW {
                return false;
            }
            if cell_occupied(surface, c, r, ignore_id) {
                return false;
            }
        }
    }
    true
}

/// Finds the next open `(col, row)` cell on `surface` for a new 1x1 control.
pub(crate) fn next_free_cell(surface: &MidiSurface) -> Option<(u8, u8)> {
    let cols = surface
        .controls
        .iter()
        .map(|c| c.col.saturating_add(c.col_span.max(1)))
        .max()
        .unwrap_or(1)
        .min(MAX_EDITOR_COL + 1);
    let rows = surface
        .controls
        .iter()
        .map(|c| c.row.saturating_add(c.row_span.max(1)))
        .max()
        .unwrap_or(1)
        .min(MAX_EDITOR_ROW + 1);
    // Prefer an open slot within the current bounding box first.
    for row in 0..rows {
        for col in 0..cols {
            if !cell_occupied(surface, col, row, None) {
                return Some((col, row));
            }
        }
    }
    // Otherwise append a new column to the right, or scan the full editor grid.
    if cols <= MAX_EDITOR_COL && !cell_occupied(surface, cols, 0, None) {
        return Some((cols, 0));
    }
    for row in 0..=MAX_EDITOR_ROW {
        for col in 0..=MAX_EDITOR_COL {
            if !cell_occupied(surface, col, row, None) {
                return Some((col, row));
            }
        }
    }
    None
}

/// Adds a new control of `kind` at `(col, row)` (or the next free cell if omitted/unavailable)
/// and returns `(updated_surface, new_control_id)`, or `None` if the board is full.
pub(crate) fn add_control_at(
    surface: &MidiSurface,
    kind: MidiControlKind,
    target: Option<(u8, u8)>,
) -> Option<(MidiSurface, String)> {
    let (col, row) = target
        .filter(|&(c, r)| rect_free(surface, c, r, 1, 1, None))
        .or_else(|| next_free_cell(surface))?;
    let mut next = surface.clone();
    let id = next_control_id(&next, kind);
    let label = default_short_label(kind, &id);
    next.controls
        .push(new_control(id.clone(), Some(label), kind, col, row));
    Some((next, id))
}

fn default_short_label(kind: MidiControlKind, id: &str) -> String {
    let suffix = id.rsplit('-').next().unwrap_or("1");
    match kind {
        MidiControlKind::Fader => format!("F{suffix}"),
        MidiControlKind::Knob => format!("K{suffix}"),
        MidiControlKind::Encoder => format!("E{suffix}"),
        MidiControlKind::Button => format!("B{suffix}"),
        MidiControlKind::Pad => format!("P{suffix}"),
    }
}

/// Moves `control_id` to `(col, row)` if the target rectangle is free.
pub(crate) fn move_control_to(
    surface: &MidiSurface,
    control_id: &str,
    col: u8,
    row: u8,
) -> Option<MidiSurface> {
    let ctl = surface.control(control_id)?;
    if !rect_free(
        surface,
        col,
        row,
        ctl.col_span,
        ctl.row_span,
        Some(control_id),
    ) {
        return None;
    }
    let mut next = surface.clone();
    if let Some(c) = next.controls.iter_mut().find(|c| c.id == control_id) {
        c.col = col;
        c.row = row;
    }
    Some(next)
}

/// Duplicates `control_id` into the next free cell (clearing its learned matcher) and
/// returns `(updated_surface, new_control_id)`, or `None` if no free space fits its span.
pub(crate) fn duplicate_control(
    surface: &MidiSurface,
    control_id: &str,
) -> Option<(MidiSurface, String)> {
    let src = surface.control(control_id)?.clone();
    let (col, row) = find_free_rect(surface, src.col_span, src.row_span, src.col, src.row)?;
    let mut next = surface.clone();
    let id = next_control_id(&next, src.kind);
    let mut dup = src;
    dup.id.clone_from(&id);
    dup.col = col;
    dup.row = row;
    dup.matcher = None;
    dup.confirmed = false;
    next.controls.push(dup);
    Some((next, id))
}

fn find_free_rect(
    surface: &MidiSurface,
    col_span: u8,
    row_span: u8,
    near_col: u8,
    near_row: u8,
) -> Option<(u8, u8)> {
    // Try right next to the source first.
    let right = near_col.saturating_add(col_span.max(1));
    if rect_free(surface, right, near_row, col_span, row_span, None) {
        return Some((right, near_row));
    }
    let below = near_row.saturating_add(row_span.max(1));
    if rect_free(surface, near_col, below, col_span, row_span, None) {
        return Some((near_col, below));
    }
    for row in 0..=MAX_EDITOR_ROW {
        for col in 0..=MAX_EDITOR_COL {
            if rect_free(surface, col, row, col_span, row_span, None) {
                return Some((col, row));
            }
        }
    }
    None
}

/// Appends a new channel strip column on the right by copying the rightmost single-column
/// strip's control shapes (or adding a knob + button + fader strip if none exists).
pub(crate) fn append_strip(surface: &MidiSurface) -> Option<(MidiSurface, String)> {
    let next_col = surface
        .controls
        .iter()
        .map(|c| c.col.saturating_add(c.col_span.max(1)))
        .max()
        .unwrap_or(0);
    if next_col > MAX_EDITOR_COL {
        return None;
    }
    let mut next = surface.clone();
    let last_single_col = next
        .controls
        .iter()
        .filter(|c| c.col_span <= 1)
        .map(|c| c.col)
        .max();
    let template_col: Vec<(MidiControlKind, u8, u8)> = if let Some(last_col) = last_single_col {
        let mut items: Vec<(MidiControlKind, u8, u8)> = next
            .controls
            .iter()
            .filter(|c| c.col == last_col && c.col_span <= 1)
            .map(|c| (c.kind, c.row, c.row_span.max(1)))
            .collect();
        items.sort_by_key(|&(_, row, _)| row);
        items
    } else {
        vec![
            (MidiControlKind::Knob, 0, 1),
            (MidiControlKind::Button, 1, 1),
            (MidiControlKind::Fader, 2, 1),
        ]
    };
    let mut first_id = None;
    for (kind, row, row_span) in template_col {
        if !rect_free(&next, next_col, row, 1, row_span, None) {
            continue;
        }
        let id = next_control_id(&next, kind);
        let label = default_short_label(kind, &id);
        let mut ctl = new_control(id.clone(), Some(label), kind, next_col, row);
        ctl.row_span = row_span;
        if first_id.is_none() {
            first_id = Some(id);
        }
        next.controls.push(ctl);
    }
    first_id.map(|id| (next, id))
}

/// Removes `control_id` from `surface` and clears `surface.shift` if it pointed to it.
pub(crate) fn delete_control(surface: &MidiSurface, control_id: &str) -> MidiSurface {
    let mut next = surface.clone();
    next.controls.retain(|c| c.id != control_id);
    if next.shift.as_deref() == Some(control_id) {
        next.shift = None;
    }
    next
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_build_valid_non_overlapping_boards() {
        for preset in FormFactorPreset::ALL {
            let s = build_preset_surface(
                "preset".to_owned(),
                preset.default_name().to_owned(),
                preset,
            );
            assert_ne!(s.controls.len(), 0);
            for c in &s.controls {
                assert!(
                    rect_free(&s, c.col, c.row, c.col_span, c.row_span, Some(&c.id)),
                    "overlapping control {} in preset {:?}",
                    c.id,
                    preset
                );
            }
        }
    }

    #[test]
    fn add_move_duplicate_and_delete_controls() {
        let base = build_preset_surface(
            "pads".to_owned(),
            "Pads".to_owned(),
            FormFactorPreset::PadGrid4x4,
        );
        assert_eq!(base.controls.len(), 16);

        let (added, new_id) = add_control_at(&base, MidiControlKind::Fader, Some((4, 0))).unwrap();
        assert_eq!(added.controls.len(), 17);
        assert_eq!(added.control(&new_id).unwrap().col, 4);

        let moved = move_control_to(&added, &new_id, 4, 2).unwrap();
        assert_eq!(moved.control(&new_id).unwrap().row, 2);
        // Moving onto an occupied pad cell fails.
        assert!(move_control_to(&moved, &new_id, 0, 0).is_none());

        let (duped, dup_id) = duplicate_control(&moved, &new_id).unwrap();
        assert_eq!(duped.controls.len(), 18);
        assert_ne!(dup_id, new_id);

        let deleted = delete_control(&duped, &dup_id);
        assert_eq!(deleted.controls.len(), 17);
        assert!(deleted.control(&dup_id).is_none());
    }

    #[test]
    fn append_strip_clones_rightmost_column_shapes() {
        let base = build_preset_surface(
            "faders".to_owned(),
            "Faders".to_owned(),
            FormFactorPreset::FaderBank8,
        );
        let (extended, _first_id) = append_strip(&base).unwrap();
        assert_eq!(extended.controls.len(), base.controls.len() + 2);
        let col8: Vec<MidiControlKind> = extended
            .controls
            .iter()
            .filter(|c| c.col == 8)
            .map(|c| c.kind)
            .collect();
        assert_eq!(col8, vec![MidiControlKind::Button, MidiControlKind::Fader]);
    }

    #[test]
    fn full_board_rejects_overflow_and_append_strip_handles_empty_or_wide_boards() {
        let empty = MidiSurface {
            id: "empty".to_owned(),
            name: "Empty".to_owned(),
            port_match: None,
            device: None,
            shift: None,
            controls: Vec::new(),
        };
        let (stripped, _) = append_strip(&empty).unwrap();
        assert_eq!(stripped.controls.len(), 3);

        // Rightmost control with col_span > 1 falls back to default strip instead of no-op.
        let mut wide = empty.clone();
        let mut crossfader = new_control("xfade".to_owned(), None, MidiControlKind::Fader, 0, 0);
        crossfader.col_span = 3;
        wide.controls.push(crossfader);
        let (wide_ext, _) = append_strip(&wide).unwrap();
        assert_eq!(wide_ext.controls.len(), 4);
        assert!(wide_ext.controls.iter().any(|c| c.col == 3));

        // delete_control clears shift when deleting the shift button.
        let mut with_shift = stripped;
        with_shift.shift = Some("button-1".to_owned());
        let after_del = delete_control(&with_shift, "button-1");
        assert_eq!(after_del.shift, None);

        // Full 24x16 grid refuses add_control_at, duplicate_control, and append_strip.
        let mut full = empty;
        for row in 0..=MAX_EDITOR_ROW {
            for col in 0..=MAX_EDITOR_COL {
                full.controls.push(new_control(
                    format!("b-{col}-{row}"),
                    None,
                    MidiControlKind::Button,
                    col,
                    row,
                ));
            }
        }
        assert_eq!(next_free_cell(&full), None);
        assert!(add_control_at(&full, MidiControlKind::Button, None).is_none());
        assert!(duplicate_control(&full, "b-0-0").is_none());
        assert!(append_strip(&full).is_none());
    }
}
