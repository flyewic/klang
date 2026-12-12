//! Layout choices `klang-gui` remembers between runs: the view, strip density, patchbay port
//! grouping, and where the effects panel sits, under stable IDs for `gui.toml`.

use super::{ActiveView, PortGrouping, StripDensity, UiState};

const VIEWS: [(ActiveView, &str); 5] = [
    (ActiveView::Mixer, "mixer"),
    (ActiveView::Patchbay, "patchbay"),
    (ActiveView::Midi, "midi"),
    (ActiveView::Plugins, "plugins"),
    (ActiveView::Settings, "settings"),
];

const DENSITIES: [(StripDensity, &str); 3] = [
    (StripDensity::Compact, "compact"),
    (StripDensity::Standard, "standard"),
    (StripDensity::Broadcast, "broadcast"),
];

const GROUPINGS: [(PortGrouping, &str); 2] = [
    (PortGrouping::Channels, "channels"),
    (PortGrouping::Bundled, "bundled"),
];

fn id_of<T: PartialEq + Copy>(table: &[(T, &'static str)], value: T) -> &'static str {
    table
        .iter()
        .find(|(v, _)| *v == value)
        .map_or("", |(_, id)| id)
}

fn value_of<T: Copy>(table: &[(T, &'static str)], id: &str) -> Option<T> {
    table.iter().find(|(_, i)| *i == id).map(|(v, _)| *v)
}

/// The layout choices worth keeping across runs, as `gui.toml` IDs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayoutPrefs {
    /// [`ActiveView`] ID.
    pub view: &'static str,
    /// [`StripDensity`] ID.
    pub density: &'static str,
    /// [`PortGrouping`] ID.
    pub port_grouping: &'static str,
    /// Whether the effects panel floats over the patchbay.
    pub fx_floating: bool,
}

impl UiState {
    /// What the layout is now, to save when it changes.
    pub fn layout_prefs(&self) -> LayoutPrefs {
        LayoutPrefs {
            view: id_of(&VIEWS, self.view),
            density: id_of(&DENSITIES, self.density),
            port_grouping: id_of(&GROUPINGS, self.patchbay.grouping),
            fx_floating: self.patchbay.fx_floating,
        }
    }

    /// Restores remembered layout choices. Unknown or missing IDs keep the current value, so a
    /// hand-edited or older `gui.toml` never fails to start.
    pub fn apply_layout_prefs(
        &mut self,
        view: Option<&str>,
        density: Option<&str>,
        port_grouping: Option<&str>,
        fx_floating: Option<bool>,
    ) {
        if let Some(v) = view.and_then(|id| value_of(&VIEWS, id)) {
            self.view = v;
        }
        if let Some(d) = density.and_then(|id| value_of(&DENSITIES, id)) {
            self.density = d;
        }
        if let Some(g) = port_grouping.and_then(|id| value_of(&GROUPINGS, id)) {
            self.patchbay.grouping = g;
        }
        if let Some(floating) = fx_floating {
            self.patchbay.fx_floating = floating;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::PatchbayState;
    use super::*;

    #[test]
    fn every_choice_roundtrips_through_its_id() {
        for (view, _) in VIEWS {
            for (density, _) in DENSITIES {
                for (grouping, _) in GROUPINGS {
                    let from = UiState {
                        view,
                        density,
                        patchbay: PatchbayState {
                            grouping,
                            ..PatchbayState::default()
                        },
                        ..UiState::default()
                    };
                    let saved = from.layout_prefs();

                    let mut to = UiState::default();
                    to.apply_layout_prefs(
                        Some(saved.view),
                        Some(saved.density),
                        Some(saved.port_grouping),
                        Some(saved.fx_floating),
                    );
                    assert_eq!(to.layout_prefs(), saved);
                }
            }
        }
    }

    #[test]
    fn unknown_or_missing_ids_keep_the_defaults() {
        let mut state = UiState::default();
        state.apply_layout_prefs(Some("timeline"), None, Some("Bundled"), None);
        assert_eq!(state.view, ActiveView::Mixer);
        assert_eq!(state.density, StripDensity::Standard);
        assert_eq!(state.patchbay.grouping, PortGrouping::Channels);
    }
}
