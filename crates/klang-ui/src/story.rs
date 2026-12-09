//! Scripted, deterministic screen recordings of the real UI driven by a mocked controller.
//!
//! A *story* is a timeline of beats: device moves, pointer moves, clicks, and waits. The
//! controller is mocked at the protocol boundary: [`MockControl`] plays the part of
//! `klang-control`, turning simulated hardware messages into the same [`MidiState`] updates
//! (live input, captures, layer changes) and mixer changes the daemon would publish, so the
//! UI's own walk-the-board and touch-to-find logic runs unmodified.
//!
//! Time is virtual (frame `n` is at `n / fps` seconds), so the output does not depend on how
//! fast frames render. Frames are written as raw RGBA for `ffmpeg`:
//!
//! ```text
//! klang-gui --scene midi-onboarding --record /dev/stdout | \
//!   ffmpeg -f rawvideo -pix_fmt rgba -s 2100x1290 -r 30 -i - -pix_fmt yuv420p out.mp4
//! ```

use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufWriter, Write as _};
use std::path::Path;
use std::time::Duration;

use cpui::{Context, Offscreen};
use klang_protocol::{
    Decibels, MidiAction, MidiBinding, MidiButtonMode, MidiCaptureEvent, MidiControl,
    MidiControlAssignment, MidiControlKind, MidiControlRef, MidiDetectedControl, MidiFeedback,
    MidiInputMode, MidiInputSummary, MidiMatcher, MidiSurface, MidiSurfaceTemplate, MidiTakeover,
    MidiTaper, Pan,
};

use crate::headless::{TreeNode, check_surface_dims, dump_tree};
use crate::shell::KlangApp;
use crate::state::{ActiveView, MidiTab, UiCommand, UiState};
use crate::theme::ThemeCatalog;
use crate::{Result, UiError};

/// Built-in stories.
pub const STORIES: &[&str] = &["midi-onboarding"];

/// Options for [`record_story`].
#[derive(Debug, Clone)]
pub struct RecordOptions<'a> {
    /// Story name in [`STORIES`].
    pub story: &'a str,
    /// Theme ID (a built-in or one in `themes`).
    pub theme: &'a str,
    /// Extra user themes to resolve `theme` against.
    pub themes: Option<&'a ThemeCatalog>,
    /// Logical width in points.
    pub width: f32,
    /// Logical height in points.
    pub height: f32,
    /// Pixel density of the output.
    pub scale: f32,
    /// Frames per second of the output.
    pub fps: u32,
    /// Raw RGBA output path (a file, FIFO, or `/dev/stdout`).
    pub out: &'a Path,
}

/// Records a story as raw RGBA frames; returns the frame size in pixels.
///
/// # Errors
/// Returns an error if the story is unknown, rendering fails, or writing fails.
pub fn record_story(opts: &RecordOptions<'_>) -> Result<(u32, u32)> {
    if !STORIES.contains(&opts.story) {
        return Err(UiError::UnknownScene(opts.story.to_owned()));
    }
    check_surface_dims(opts.width, opts.height)?;
    let mut state = onboarding_start();
    if let Some(catalog) = opts.themes {
        state.install_themes(catalog.clone());
    }
    if !state.set_theme(opts.theme) {
        return Err(UiError::UnknownTheme(opts.theme.to_owned()));
    }
    let theme = state.theme.ui;
    let mut director = Director {
        app: KlangApp::new(state),
        mock: MockControl::default(),
        beats: onboarding_script(),
        current: None,
        cursor: Cursor {
            pos: (opts.width * 0.62, opts.height * 0.55),
            ..Cursor::default()
        },
        tree: Vec::new(),
    };

    let mut target = Offscreen::new(opts.width, opts.height, opts.scale)
        .map_err(|err| UiError::Cpui(err.to_string()))?;
    let mut ctx = Context::new(theme);
    // Settle layout before the first recorded frame.
    ctx.frame(&mut target, &mut director.app);
    ctx.frame(&mut target, &mut director.app);
    director.tree = dump_tree(&ctx);

    let mut out = BufWriter::with_capacity(1 << 22, File::create(opts.out)?);
    let fps = opts.fps.max(1);
    let step = 1.0 / f64::from(fps);
    let mut size = (0, 0);
    let mut rgba = Vec::new();
    for frame in 0_u32.. {
        let now = f64::from(frame) * step;
        if !director.advance(now) {
            break;
        }
        director.app.state.anim_time = Some(Duration::from_secs_f64(now));
        ctx.frame(&mut target, &mut director.app);
        director.tree = dump_tree(&ctx);
        let snap = target.snapshot();
        size = (snap.width, snap.height);
        rgba.clear();
        rgba.reserve(snap.pixels.len() * 4);
        for &px in &snap.pixels {
            let [a, r, g, b] = px.to_be_bytes();
            rgba.extend_from_slice(&[r, g, b, a]);
        }
        director
            .cursor
            .paint(&mut rgba, snap.width, snap.height, opts.scale);
        out.write_all(&rgba)?;
    }
    out.flush()?;
    Ok(size)
}

// Mock controller ------------------------------------------------------------------------------

const PORT_ID: &str = "20:0";
const PORT_NAME: &str = "SZ-MINICONTROL MIDI 1";
const SURFACE_ID: &str = "sz-minicontrol";

/// Plays `klang-control`: answers UI commands and turns hardware messages into state updates.
#[derive(Debug, Default)]
struct MockControl {
    capture_seq: u64,
    next_binding: u32,
}

impl MockControl {
    /// Handles the commands the UI queued this frame, as `klang-control` would.
    fn serve(&mut self, state: &mut UiState) {
        for cmd in state.drain_commands() {
            if let UiCommand::AssignMidiControls(assignments) = cmd {
                let mut midi = state.midi.clone();
                for a in assignments {
                    let Some(control) = midi
                        .surfaces
                        .iter()
                        .find(|s| s.id == a.surface_id)
                        .and_then(|s| s.control(&a.control_id))
                        .cloned()
                    else {
                        continue;
                    };
                    midi.bindings.retain(|b| {
                        b.layer != a.layer
                            || b.control.as_ref().is_none_or(|r| {
                                r.surface != a.surface_id || r.control != a.control_id
                            })
                    });
                    let (Some(action), Some(matcher)) = (a.action, control.matcher) else {
                        continue;
                    };
                    self.next_binding += 1;
                    midi.bindings.push(MidiBinding {
                        id: format!("story-{}", self.next_binding),
                        label: None,
                        enabled: true,
                        device: Some(PORT_NAME.to_owned()),
                        matcher,
                        action,
                        control: Some(MidiControlRef {
                            surface: a.surface_id.clone(),
                            control: a.control_id.clone(),
                        }),
                        layer: a.layer,
                        input: control.input,
                    });
                }
                state.apply_midi(midi);
            }
        }
    }

    /// A hardware message from `control_id` with `value`.
    #[expect(
        clippy::unused_self,
        reason = "kept on the mock for symmetry with serve/capture"
    )]
    fn send(&mut self, state: &mut UiState, control_id: &str, value: u8) {
        let Some(control) = surface(state).and_then(|s| s.control(control_id)).cloned() else {
            return;
        };
        let Some(matcher) = control.matcher else {
            return;
        };
        let mut midi = state.midi.clone();
        let capturing = midi.capture.is_some();
        let binding = (!capturing)
            .then(|| {
                midi.bindings.iter().find(|b| {
                    b.layer == midi.layer
                        && b.control
                            .as_ref()
                            .is_some_and(|r| r.surface == SURFACE_ID && r.control == control_id)
                })
            })
            .flatten()
            .cloned();
        midi.last_input = Some(MidiInputSummary {
            port_id: PORT_ID.to_owned(),
            port_name: PORT_NAME.to_owned(),
            matcher,
            value: i16::from(value),
            summary: format!("{} = {value}", matcher.display_label()),
            matched_binding_id: binding.as_ref().map(|b| b.id.clone()),
        });
        let is_shift = surface(state).and_then(|s| s.shift.as_deref()) == Some(control_id);
        if is_shift && !capturing {
            midi.layer = u8::from(value >= 64);
        }
        state.apply_midi(midi);
        if let Some(binding) = binding {
            route(state, &binding.action, value);
        }
    }

    /// The capture window closed on the control being moved: learn it.
    fn finish_capture(&mut self, state: &mut UiState) {
        let mut midi = state.midi.clone();
        let Some(capture) = midi.capture.take() else {
            return;
        };
        let Some(control_id) = capture.control_id else {
            return;
        };
        let Some(surface) = midi
            .surfaces
            .iter_mut()
            .find(|s| s.id == capture.surface_id)
        else {
            return;
        };
        surface.device = Some(PORT_NAME.to_owned());
        let Some(control) = surface.controls.iter_mut().find(|c| c.id == control_id) else {
            return;
        };
        control.confirmed = true;
        let Some(matcher) = control.matcher else {
            return;
        };
        let detected = MidiDetectedControl {
            matcher,
            kind: control.kind,
            input: control.input,
        };
        self.capture_seq += 1;
        midi.last_capture = Some(MidiCaptureEvent {
            seq: self.capture_seq,
            surface_id: capture.surface_id,
            control_id,
            detected,
        });
        state.apply_midi(midi);
    }
}

fn surface(state: &UiState) -> Option<&MidiSurface> {
    state.midi.surfaces.iter().find(|s| s.id == SURFACE_ID)
}

/// What `klangd` does when a binding fires.
fn route(state: &mut UiState, action: &MidiAction, value: u8) {
    let norm = f32::from(value) / 127.0;
    match action {
        MidiAction::Gain {
            target,
            min_db,
            max_db,
            taper,
            ..
        } => {
            let frac = match taper {
                MidiTaper::AudioDb => 1.0 - (1.0 - norm) * (1.0 - norm),
                MidiTaper::Linear => norm,
            };
            let db = min_db + (max_db - min_db) * frac;
            if let (Some(v), Ok(db)) = (
                state.virtual_nodes.iter_mut().find(|v| v.id == *target),
                Decibels::new(db),
            ) {
                v.gain_db = db;
            }
        }
        MidiAction::Pan { target, .. } => {
            if let (Some(v), Ok(pan)) = (
                state.virtual_nodes.iter_mut().find(|v| v.id == *target),
                Pan::new(norm.mul_add(2.0, -1.0).clamp(-1.0, 1.0)),
            ) {
                v.pan = pan;
            }
        }
        MidiAction::Mute { target, .. } if value >= 64 => {
            if let Some(v) = state.virtual_nodes.iter_mut().find(|v| v.id == *target) {
                v.muted = !v.muted;
            }
        }
        MidiAction::Mute { .. }
        | MidiAction::Solo { .. }
        | MidiAction::Mono { .. }
        | MidiAction::DspBypass { .. }
        | MidiAction::DspParam { .. }
        | MidiAction::LoadProfile { .. }
        | MidiAction::Undo
        | MidiAction::Redo => {}
    }
}

// Pointer --------------------------------------------------------------------------------------

/// A painted mouse pointer (logical coordinates).
#[derive(Debug, Clone, Copy, Default)]
struct Cursor {
    pos: (f32, f32),
    visible: bool,
    pressed: bool,
}

/// Arrow outline in logical points, tip at the origin.
const ARROW: [(f32, f32); 7] = [
    (0.0, 0.0),
    (0.0, 17.0),
    (4.2, 13.2),
    (7.2, 19.6),
    (10.0, 18.4),
    (7.1, 12.2),
    (12.4, 12.2),
];

impl Cursor {
    fn paint(&self, rgba: &mut [u8], width: u32, height: u32, scale: f32) {
        if !self.visible {
            return;
        }
        let (cx, cy) = (self.pos.0 * scale, self.pos.1 * scale);
        if self.pressed {
            fill(rgba, width, height, |x, y| {
                let d = (x - cx).hypot(y - cy);
                (d < 16.0 * scale).then_some(([86, 156, 255], 0.35))
            });
        }
        let pts = ARROW.map(|(x, y)| (cx + x * scale, cy + y * scale));
        let border = 1.4 * scale;
        fill(rgba, width, height, |x, y| {
            if !in_bounds(&pts, x, y, border) {
                return None;
            }
            if inside(&pts, x, y) && edge_distance(&pts, x, y) > border {
                Some(([255, 255, 255], 1.0))
            } else {
                Some(([10, 10, 12], 1.0))
            }
        });
    }
}

fn in_bounds(pts: &[(f32, f32)], x: f32, y: f32, pad: f32) -> bool {
    let (x0, x1) = pts
        .iter()
        .fold((f32::MAX, f32::MIN), |(a, b), p| (a.min(p.0), b.max(p.0)));
    let (y0, y1) = pts
        .iter()
        .fold((f32::MAX, f32::MIN), |(a, b), p| (a.min(p.1), b.max(p.1)));
    (x0 - pad..=x1 + pad).contains(&x)
        && (y0 - pad..=y1 + pad).contains(&y)
        && (inside(pts, x, y) || edge_distance(pts, x, y) <= pad)
}

/// Even-odd point-in-polygon test.
fn inside(pts: &[(f32, f32)], x: f32, y: f32) -> bool {
    let mut odd = false;
    let mut j = pts.len() - 1;
    for (i, &(xi, yi)) in pts.iter().enumerate() {
        let (xj, yj) = pts.get(j).copied().unwrap_or_default();
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            odd = !odd;
        }
        j = i;
    }
    odd
}

fn edge_distance(pts: &[(f32, f32)], x: f32, y: f32) -> f32 {
    let mut best = f32::MAX;
    for (i, &(ax, ay)) in pts.iter().enumerate() {
        let (bx, by) = pts.get((i + 1) % pts.len()).copied().unwrap_or_default();
        let (dx, dy) = (bx - ax, by - ay);
        let len = dx.mul_add(dx, dy * dy).max(1e-6);
        let t = ((x - ax).mul_add(dx, (y - ay) * dy) / len).clamp(0.0, 1.0);
        best = best.min((x - (t.mul_add(dx, ax))).hypot(y - t.mul_add(dy, ay)));
    }
    best
}

/// Blends `shade(x, y) -> (rgb, alpha)` over the pixels it returns `Some` for.
fn fill(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    shade: impl Fn(f32, f32) -> Option<([u8; 3], f32)>,
) {
    let w = usize::try_from(width).unwrap_or(0);
    for (i, px) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (Ok(x), Ok(y)) = (u16::try_from(i % w.max(1)), u16::try_from(i / w.max(1))) else {
            continue;
        };
        if u32::from(y) >= height {
            break;
        }
        let Some((rgb, alpha)) = shade(f32::from(x) + 0.5, f32::from(y) + 0.5) else {
            continue;
        };
        for (dst, src) in px.iter_mut().zip(rgb) {
            let mixed = f32::from(*dst).mul_add(1.0 - alpha, f32::from(src) * alpha);
            *dst = to_u8(mixed, 255.0);
        }
    }
}

// Timeline -------------------------------------------------------------------------------------

/// Where the pointer goes: an accessibility node.
#[derive(Debug, Clone)]
enum Target {
    /// First node whose label starts with this text.
    Label(&'static str),
    /// First node whose label is exactly this text.
    Exact(&'static str),
}

type Action = Box<dyn FnOnce(&mut UiState, &mut MockControl)>;

enum Beat {
    /// Do nothing for this long (seconds).
    Wait(f64),
    /// Instant change.
    Act(Action),
    /// Sweep a hardware control between two values.
    Turn {
        control: String,
        from: u8,
        to: u8,
        secs: f64,
    },
    /// Glide the pointer to a target.
    Point { target: Target, secs: f64 },
    /// Press/release the pointer.
    Press(bool),
    /// Hide or show the pointer.
    Pointer(bool),
    /// Move whatever control is pulsing, the way a person following the walk would.
    WalkStep,
}

struct Director {
    app: KlangApp,
    mock: MockControl,
    beats: VecDeque<Beat>,
    current: Option<Running>,
    cursor: Cursor,
    tree: Vec<TreeNode>,
}

struct Running {
    beat: Beat,
    start: f64,
    from: (f32, f32),
    to: (f32, f32),
    last_value: Option<u8>,
}

impl Director {
    /// Advances the timeline to `t`; returns `false` when the story is over.
    fn advance(&mut self, t: f64) -> bool {
        loop {
            self.mock.serve(&mut self.app.state);
            if let Some(run) = &mut self.current {
                let done = step(
                    run,
                    t,
                    &mut self.app.state,
                    &mut self.mock,
                    &mut self.cursor,
                );
                if !done {
                    return true;
                }
                let start = run.start + duration(&run.beat);
                self.current = None;
                self.begin(start.min(t));
                continue;
            }
            let Some(next) = self.beats.front() else {
                return false;
            };
            // Instant beats run back to back.
            if duration(next) <= 0.0 && !matches!(next, Beat::WalkStep) {
                let Some(beat) = self.beats.pop_front() else {
                    return false;
                };
                match beat {
                    Beat::Act(f) => f(&mut self.app.state, &mut self.mock),
                    Beat::Press(down) => self.cursor.pressed = down,
                    Beat::Pointer(on) => self.cursor.visible = on,
                    Beat::Wait(_) | Beat::Turn { .. } | Beat::Point { .. } | Beat::WalkStep => {}
                }
                continue;
            }
            self.begin(t);
        }
    }

    fn begin(&mut self, start: f64) {
        let Some(beat) = self.beats.pop_front() else {
            return;
        };
        if matches!(beat, Beat::WalkStep) {
            for b in walk_beats(&self.app.state).into_iter().rev() {
                self.beats.push_front(b);
            }
            return;
        }
        if duration(&beat) <= 0.0 {
            self.beats.push_front(beat);
            return;
        }
        let to = match &beat {
            Beat::Point { target, .. } => locate(&self.tree, target).unwrap_or(self.cursor.pos),
            Beat::Wait(_)
            | Beat::Act(_)
            | Beat::Turn { .. }
            | Beat::Press(_)
            | Beat::Pointer(_)
            | Beat::WalkStep => self.cursor.pos,
        };
        self.current = Some(Running {
            beat,
            start,
            from: self.cursor.pos,
            to,
            last_value: None,
        });
    }
}

/// The accent of channel `id` as 8-bit RGB.
fn duration(beat: &Beat) -> f64 {
    match beat {
        Beat::Wait(s) | Beat::Turn { secs: s, .. } | Beat::Point { secs: s, .. } => *s,
        Beat::Act(_) | Beat::Press(_) | Beat::Pointer(_) | Beat::WalkStep => 0.0,
    }
}

/// Runs one frame of a timed beat; returns whether it finished.
fn step(
    run: &mut Running,
    t: f64,
    state: &mut UiState,
    mock: &mut MockControl,
    cursor: &mut Cursor,
) -> bool {
    let secs = duration(&run.beat);
    let p = ((t - run.start) / secs).clamp(0.0, 1.0);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::as_conversions,
        reason = "progress is in 0..=1"
    )]
    let pf = p as f32;
    let eased = ease(pf);
    match &run.beat {
        Beat::Turn {
            control, from, to, ..
        } => {
            let v = f32::from(*from) + (f32::from(*to) - f32::from(*from)) * eased;
            let v = to_u8(v, 127.0);
            if run.last_value != Some(v) {
                run.last_value = Some(v);
                mock.send(state, control, v);
            }
        }
        Beat::Point { .. } => {
            cursor.pos = (
                (run.to.0 - run.from.0).mul_add(eased, run.from.0),
                (run.to.1 - run.from.1).mul_add(eased, run.from.1),
            );
        }
        Beat::Wait(_) | Beat::Act(_) | Beat::Press(_) | Beat::Pointer(_) | Beat::WalkStep => {}
    }
    p >= 1.0
}

/// Rounds `v` into `0..=max` as a byte.
fn to_u8(v: f32, max: f32) -> u8 {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::as_conversions,
        reason = "clamped to 0..=255 first"
    )]
    let b = v.round().clamp(0.0, max.min(255.0)) as u8;
    b
}

fn ease(p: f32) -> f32 {
    let p = p.clamp(0.0, 1.0);
    p * p * (3.0 - 2.0 * p)
}

fn locate(tree: &[TreeNode], target: &Target) -> Option<(f32, f32)> {
    let node = tree.iter().find(|n| {
        n.bounds.is_some()
            && n.label.as_deref().is_some_and(|l| match target {
                Target::Label(prefix) => l.starts_with(prefix),
                Target::Exact(text) => l == *text,
            })
    })?;
    let [x0, y0, x1, y1] = node.bounds?;
    #[expect(
        clippy::cast_possible_truncation,
        clippy::as_conversions,
        reason = "screen coordinates"
    )]
    Some((f64::midpoint(x0, x1) as f32, f64::midpoint(y0, y1) as f32))
}

/// Beats for "move whatever is pulsing", by control kind, ending with the capture.
fn walk_beats(state: &UiState) -> Vec<Beat> {
    let Some(control) = state
        .midi
        .capture
        .as_ref()
        .and_then(|c| c.control_id.clone())
        .and_then(|id| surface(state).and_then(|s| s.control(&id)).cloned())
    else {
        return Vec::new();
    };
    let id = control.id.clone();
    let mut beats = match control.kind {
        MidiControlKind::Fader => vec![turn(&id, 30, 96, 0.45)],
        MidiControlKind::Knob | MidiControlKind::Encoder => vec![turn(&id, 64, 92, 0.35)],
        MidiControlKind::Button | MidiControlKind::Pad => {
            vec![turn(&id, 127, 127, 0.12), turn(&id, 0, 0, 0.08)]
        }
    };
    beats.push(Beat::Wait(0.1));
    beats.push(Beat::Act(Box::new(|s, m| m.finish_capture(s))));
    beats.push(Beat::Wait(0.18));
    beats
}

fn turn(control: &str, from: u8, to: u8, secs: f64) -> Beat {
    Beat::Turn {
        control: control.to_owned(),
        from,
        to,
        secs,
    }
}

fn act(f: impl FnOnce(&mut UiState, &mut MockControl) + 'static) -> Beat {
    Beat::Act(Box::new(f))
}

fn click() -> [Beat; 3] {
    [Beat::Press(true), Beat::Wait(0.14), Beat::Press(false)]
}

// The onboarding story ---------------------------------------------------------------------------

/// Exact SubZero MiniControl physical layout: left deck (buttons CC 67 & 64, knob CC 10,
/// horizontal A/B crossfader, bottom buttons 1 & 2), 9 strips (knob/fader/button), and bottom
/// transport row (Loop, Rewind, Forward, Stop, Play, Record).
#[expect(
    clippy::too_many_lines,
    reason = "full 39-control SubZero MiniControl template"
)]
fn template_surface() -> MidiSurface {
    let cc = |controller| {
        Some(MidiMatcher::Cc {
            channel: 0,
            controller,
        })
    };
    let ctl = |id: String, kind, col, row, matcher| MidiControl {
        id,
        label: None,
        kind,
        col,
        row,
        row_span: 1,
        col_span: 1,
        matcher,
        confirmed: false,
        input: MidiInputMode::Absolute,
        feedback: None,
    };
    let mut left_btn_1 = ctl(
        "left-btn-1".to_owned(),
        MidiControlKind::Button,
        0,
        0,
        cc(67),
    );
    left_btn_1.label = Some("L1".to_owned());
    left_btn_1.feedback = Some(MidiFeedback::default());
    let mut master_knob = ctl(
        "master-knob".to_owned(),
        MidiControlKind::Knob,
        1,
        0,
        cc(10),
    );
    master_knob.label = Some("Master".to_owned());
    let mut left_btn_2 = ctl(
        "left-btn-2".to_owned(),
        MidiControlKind::Button,
        2,
        0,
        cc(64),
    );
    left_btn_2.label = Some("L2".to_owned());
    left_btn_2.feedback = Some(MidiFeedback::default());
    let mut crossfader = ctl(
        "crossfader".to_owned(),
        MidiControlKind::Fader,
        0,
        1,
        cc(12),
    );
    crossfader.col_span = 3;
    crossfader.label = Some("A / B".to_owned());
    let mut bank_btn_1 = ctl(
        "bank-btn-1".to_owned(),
        MidiControlKind::Button,
        1,
        3,
        cc(1),
    );
    bank_btn_1.label = Some("1".to_owned());
    let mut bank_btn_2 = ctl(
        "bank-btn-2".to_owned(),
        MidiControlKind::Button,
        2,
        3,
        cc(2),
    );
    bank_btn_2.label = Some("2".to_owned());

    let mut controls = vec![
        left_btn_1,
        master_knob,
        left_btn_2,
        crossfader,
        bank_btn_1,
        bank_btn_2,
    ];
    for i in 0..9_u8 {
        let (n, col) = (i + 1, i + 3);
        controls.push(ctl(
            format!("knob-{n}"),
            MidiControlKind::Knob,
            col,
            0,
            cc(14 + i),
        ));
        controls.push(ctl(
            format!("fader-{n}"),
            MidiControlKind::Fader,
            col,
            1,
            cc(3 + i),
        ));
        let mut button = ctl(
            format!("button-{n}"),
            MidiControlKind::Button,
            col,
            2,
            cc(23 + i),
        );
        button.feedback = Some(MidiFeedback::default());
        controls.push(button);
    }
    let transport = [
        ("loop", "⟳", 6_u8, 3_u8, 49_u8),
        ("rewind", "◀◀", 7, 3, 47),
        ("forward", "▶▶", 8, 3, 48),
        ("stop", "■", 9, 3, 46),
        ("play", "▶", 10, 3, 45),
        ("record", "●", 11, 3, 44),
    ];
    for (id, label, col, row, num) in transport {
        let mut c = ctl(id.to_owned(), MidiControlKind::Button, col, row, cc(num));
        c.label = Some(label.to_owned());
        c.feedback = Some(MidiFeedback::default());
        controls.push(c);
    }
    MidiSurface {
        id: SURFACE_ID.to_owned(),
        name: "SubZero MiniControl".to_owned(),
        port_match: Some("SZ-MINICONTROL*".to_owned()),
        device: None,
        shift: None,
        controls,
    }
}

fn onboarding_start() -> UiState {
    let mut s = UiState::demo_console();
    s.view = ActiveView::Midi;
    s.midi_ui.tab = MidiTab::Surface;
    s.midi_ui.surface = None;
    s.midi_ui.control = None;
    s.midi.surfaces.clear();
    s.midi.bindings.retain(|b| b.control.is_none());
    s.midi.last_input = None;
    s.midi.surface_templates = vec![MidiSurfaceTemplate {
        id: SURFACE_ID.to_owned(),
        name: "SubZero MiniControl".to_owned(),
        description: "Transport + 9 strips: knob, fader, button".to_owned(),
        surface: template_surface(),
    }];
    for v in &mut s.virtual_nodes {
        v.muted = false;
    }
    s
}

#[expect(clippy::too_many_lines, reason = "one linear human-paced walkthrough")]
fn onboarding_script() -> VecDeque<Beat> {
    let mut b: Vec<Beat> = vec![
        // 1. Setup view: pause calmly so the viewer sees the detected hardware template.
        Beat::Wait(1.2),
        Beat::Pointer(true),
        Beat::Point {
            target: Target::Label("Use the SubZero"),
            secs: 0.9,
        },
        Beat::Wait(0.25),
    ];
    b.extend(click());
    // Pick SubZero MiniControl and show the centered board cleanly before walking.
    b.push(act(|s, _| {
        let surface = template_surface();
        s.push_command(UiCommand::SaveMidiSurface(surface));
        s.midi_ui.surface = Some(SURFACE_ID.to_owned());
        s.midi_ui.control = None;
        s.midi_ui.creating = false;
        s.midi_ui.walking = false;
    }));
    b.push(Beat::Wait(1.2));

    // 2. Click "Walk the board" and teach Strip 1 (Knob 1, Fader 1, Button 1) at a human pace.
    b.push(Beat::Point {
        target: Target::Exact("Walk the board"),
        secs: 0.85,
    });
    b.push(Beat::Wait(0.2));
    b.extend(click());
    b.push(act(|s, _| {
        s.midi_ui.walking = true;
        s.push_command(UiCommand::StartMidiCapture {
            surface_id: SURFACE_ID.to_owned(),
            control_id: Some("knob-1".to_owned()),
        });
    }));
    b.push(Beat::Wait(0.3));
    b.push(Beat::Pointer(false));
    b.push(Beat::Wait(0.9));

    // Learn Knob 1, Fader 1, Button 1 with natural pauses between movements.
    for _ in 0..3 {
        b.push(Beat::WalkStep);
        b.push(Beat::Wait(0.55));
    }

    // Stop walking and let the board sit centered cleanly with no drawer open.
    b.push(Beat::Pointer(true));
    b.push(Beat::Point {
        target: Target::Exact("Stop"),
        secs: 0.75,
    });
    b.push(Beat::Wait(0.2));
    b.extend(click());
    b.push(act(|s, _| {
        s.push_command(UiCommand::CancelMidiCapture);
        s.midi_ui.walking = false;
        s.midi_ui.control = None;
        s.toast = None;
    }));
    b.push(Beat::Wait(0.9));

    // 3. Click Fader 1 -> inspector drawer shoots out from the right -> assign Gain -> Desktop.
    b.push(Beat::Point {
        target: Target::Label("Fader 1"),
        secs: 0.8,
    });
    b.push(Beat::Wait(0.18));
    b.extend(click());
    b.push(act(|s, _| {
        s.midi_ui.control = Some("fader-1".to_owned());
    }));
    b.push(Beat::Wait(0.75));

    // Move into the inspector drawer to pick Gain -> Desktop.
    b.push(Beat::Point {
        target: Target::Exact("Nothing"),
        secs: 0.7,
    });
    b.push(Beat::Wait(0.22));
    b.extend(click());
    b.push(act(|s, _| {
        s.push_command(UiCommand::AssignMidiControls(vec![MidiControlAssignment {
            surface_id: SURFACE_ID.to_owned(),
            control_id: "fader-1".to_owned(),
            layer: 0,
            action: Some(MidiAction::Gain {
                target: "desktop".to_owned(),
                min_db: -60.0,
                max_db: 6.0,
                taper: MidiTaper::default(),
                takeover: MidiTakeover::default(),
            }),
        }]));
    }));
    b.push(Beat::Wait(0.6));
    b.push(Beat::Pointer(false));
    b.push(Beat::Wait(0.4));

    // Move physical Fader 1 smoothly to see the live fader cap and meter track it.
    b.push(turn("fader-1", 68, 114, 1.1));
    b.push(Beat::Wait(0.35));
    b.push(turn("fader-1", 114, 86, 0.85));
    b.push(Beat::Wait(0.8));

    // 4. Click Button 1 (below Fader 1) -> assign Mute -> Mic -> test on hardware.
    b.push(Beat::Pointer(true));
    b.push(Beat::Point {
        target: Target::Label("Button 1"),
        secs: 0.75,
    });
    b.push(Beat::Wait(0.18));
    b.extend(click());
    b.push(act(|s, _| {
        s.midi_ui.control = Some("button-1".to_owned());
    }));
    b.push(Beat::Wait(0.65));
    b.push(Beat::Point {
        target: Target::Exact("Nothing"),
        secs: 0.65,
    });
    b.push(Beat::Wait(0.2));
    b.extend(click());
    b.push(act(|s, _| {
        s.push_command(UiCommand::AssignMidiControls(vec![MidiControlAssignment {
            surface_id: SURFACE_ID.to_owned(),
            control_id: "button-1".to_owned(),
            layer: 0,
            action: Some(MidiAction::Mute {
                target: "mic".to_owned(),
                mode: MidiButtonMode::Toggle,
            }),
        }]));
    }));
    b.push(Beat::Wait(0.55));
    b.push(Beat::Pointer(false));
    b.push(Beat::Wait(0.4));

    // Press physical Button 1 to mute Mic, pause so the lit button reads clearly, then unmute.
    b.push(turn("button-1", 127, 127, 0.14));
    b.push(turn("button-1", 0, 0, 0.1));
    b.push(Beat::Wait(1.2));
    b.push(turn("button-1", 127, 127, 0.14));
    b.push(turn("button-1", 0, 0, 0.1));
    b.push(Beat::Wait(0.8));

    // 5. Close the inspector drawer -> board re-centers cleanly.
    b.push(act(|s, _| {
        s.midi_ui.control = None;
    }));
    b.push(Beat::Wait(1.6));
    b.into()
}
