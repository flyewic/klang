//! Reusable floating tool pane state and rendering wrapper over `cpui::FloatingPanel`.
//!
//! Any view in `klang-ui` (Mixer, Patchbay, MIDI, Plugins, Settings) can host a draggable,
//! resizable floating pane by storing a [`FloatingPane<T>`] in `UiState` and rendering it with
//! [`floating_pane`] (or [`floating_fill_pane`] for a body that fills the pane):
//!
//! ```ignore
//! if let Some(target) = state.my_pane.target.clone() {
//!     let geom = state.my_pane.snapshot();
//!     let outcome = floating_pane(ui, "my_tool", "My Tool", geom, |ui| {
//!         // `state` can be read freely here without borrow conflicts.
//!     });
//!     state.my_pane.apply(outcome);
//! }
//! ```

use std::hash::Hash;

use cpui::Ui;

/// Copyable geometry snapshot passed into [`floating_pane`] so the pane body can borrow
/// `UiState` without conflicting with the pane's stored position/size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaneGeometry {
    /// Top-left corner in logical pixels.
    pub at: (f32, f32),
    /// Current width and height in logical pixels.
    pub size: (f32, f32),
    /// Minimum width and height in logical pixels.
    pub min_size: (f32, f32),
}

/// Updated geometry and close flag returned by [`floating_pane`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaneOutcome {
    /// Updated position and size after user drags or resizes.
    pub geom: PaneGeometry,
    /// `true` when the user clicked the title-bar close button.
    pub closed: bool,
}

/// Persistent open/closed state, target payload, and geometry for a Klang floating tool pane.
///
/// Use `FloatingPane<()>` for singleton tool panes (e.g. a floating meter bridge) or
/// `FloatingPane<Id>` for panes scoped to a channel, node, or plugin.
#[derive(Debug, Clone, PartialEq)]
pub struct FloatingPane<T = ()> {
    /// Active target while open (`None` when closed).
    pub target: Option<T>,
    /// Top-left corner in logical pixels.
    pub at: (f32, f32),
    /// Current width and height in logical pixels.
    pub size: (f32, f32),
    /// Minimum width and height in logical pixels.
    pub min_size: (f32, f32),
}

impl<T> FloatingPane<T> {
    /// Creates a closed floating pane with default position, size, and minimum size.
    pub const fn new(at: (f32, f32), size: (f32, f32), min_size: (f32, f32)) -> Self {
        Self {
            target: None,
            at,
            size,
            min_size,
        }
    }

    /// Returns `true` when the pane is currently open.
    pub const fn is_open(&self) -> bool {
        self.target.is_some()
    }

    /// Returns the active target if the pane is open.
    pub const fn target(&self) -> Option<&T> {
        self.target.as_ref()
    }

    /// Opens the pane on `target` (or switches it to `target` if already open).
    pub fn open(&mut self, target: T) {
        self.target = Some(target);
    }

    /// Closes the pane while remembering its last position and size.
    pub fn close(&mut self) {
        self.target = None;
    }

    /// Copies the pane's current geometry for [`floating_pane`].
    pub const fn snapshot(&self) -> PaneGeometry {
        PaneGeometry {
            at: self.at,
            size: self.size,
            min_size: self.min_size,
        }
    }

    /// Writes back drags/resizes from [`floating_pane`] and closes the pane if requested.
    pub fn apply(&mut self, outcome: PaneOutcome) {
        self.at = outcome.geom.at;
        self.size = outcome.geom.size;
        if outcome.closed {
            self.close();
        }
    }
}

impl<T: PartialEq> FloatingPane<T> {
    /// Returns `true` when the pane is open and targeting `target`.
    pub fn is_open_on(&self, target: &T) -> bool {
        self.target.as_ref() == Some(target)
    }

    /// Closes the pane if already open on `target`; otherwise opens it on `target`.
    ///
    /// Returns `true` if the pane is open after the toggle.
    pub fn toggle(&mut self, target: T) -> bool {
        if self.target.as_ref() == Some(&target) {
            self.target = None;
            false
        } else {
            self.target = Some(target);
            true
        }
    }
}

/// Renders a standard Klang floating tool pane (`cpui::FloatingPanel`) with consistent
/// chrome, resizable edges, padding, and close handling.
///
/// `id` keys the panel's drag/resize/scroll/focus state so multiple conditional floating panes
/// in the same view never collide.
pub(crate) fn floating_pane(
    root_ui: &mut Ui<'_>,
    id: impl Hash,
    title: &str,
    geom: PaneGeometry,
    body: impl FnOnce(&mut Ui<'_>),
) -> PaneOutcome {
    render_pane(root_ui, id, title, geom, PaneBody::Flow, body)
}

/// Like [`floating_pane`], but the body fills the pane instead of sizing to its content, for
/// canvases and editors that lay out to the space they get (a node graph, an EQ curve).
pub(crate) fn floating_fill_pane(
    root_ui: &mut Ui<'_>,
    id: impl Hash,
    title: &str,
    geom: PaneGeometry,
    body: impl FnOnce(&mut Ui<'_>),
) -> PaneOutcome {
    render_pane(root_ui, id, title, geom, PaneBody::Fill, body)
}

/// How a pane's body is sized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PaneBody {
    /// As tall as its content; the pane scrolls past what does not fit.
    Flow,
    /// Exactly the pane's size.
    Fill,
}

fn render_pane(
    root_ui: &mut Ui<'_>,
    id: impl Hash,
    title: &str,
    mut geom: PaneGeometry,
    sizing: PaneBody,
    body: impl FnOnce(&mut Ui<'_>),
) -> PaneOutcome {
    geom.size.0 = geom.size.0.max(geom.min_size.0);
    geom.size.1 = geom.size.1.max(geom.min_size.1);

    let mut closed = false;
    root_ui.key(id, |keyed_ui| {
        let panel = keyed_ui
            .floating_panel(&mut geom.at)
            .title(title)
            .closable()
            .resizable(&mut geom.size)
            .min_size(geom.min_size.0, geom.min_size.1);

        let ((), resp) = panel.children_with_response(|panel_ui| {
            let column = panel_ui.column().w_fill().gap(10).p(2);
            match sizing {
                PaneBody::Flow => column.children(body),
                PaneBody::Fill => column.h_fill().children(body),
            }
        });
        closed = resp.closed();
    });

    PaneOutcome { geom, closed }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floating_pane_toggle_open_close_and_apply_preserve_geometry() {
        let mut pane = FloatingPane::<String>::new((120.0, 80.0), (340.0, 420.0), (280.0, 260.0));
        assert!(!pane.is_open());
        assert!(pane.toggle("comms".to_owned()));
        assert!(pane.is_open_on(&"comms".to_owned()));

        let mut geom = pane.snapshot();
        geom.at = (260.0, 140.0);
        geom.size = (400.0, 500.0);
        pane.apply(PaneOutcome {
            geom,
            closed: false,
        });
        assert_eq!(pane.at, (260.0, 140.0));
        assert_eq!(pane.size, (400.0, 500.0));
        assert!(pane.is_open());

        pane.apply(PaneOutcome { geom, closed: true });
        assert!(!pane.is_open());
        // Position and size survive close so reopening restores where the user left it.
        assert_eq!(pane.at, (260.0, 140.0));
        assert_eq!(pane.size, (400.0, 500.0));

        assert!(pane.toggle("music".to_owned()));
        assert!(!pane.toggle("music".to_owned()));
        assert!(!pane.is_open());
    }
}
