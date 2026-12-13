//! Patchbay node groups and folded effect chains: what gets drawn as one card, under names that
//! survive restarts.

use std::collections::HashMap;

use klang_protocol::NodeId;

use super::{NodeGroup, UiState};

impl UiState {
    /// Key a group stores for node `id`, stable across restarts unlike the ID: `virtual:<id>`
    /// for a klang strip, otherwise the PipeWire `node.name`.
    pub fn node_key(&self, id: NodeId) -> Option<String> {
        if let Some(v) = self.virtual_nodes.iter().find(|v| v.node_id == Some(id)) {
            return Some(format!("virtual:{}", v.id));
        }
        self.nodes
            .iter()
            .find(|n| n.id == id)
            .map(|n| n.name.clone())
    }

    /// Group index of each present node that belongs to a group.
    pub fn grouped_nodes(&self) -> HashMap<NodeId, usize> {
        if self.patchbay.groups.is_empty() {
            return HashMap::new();
        }
        let ids = self
            .virtual_nodes
            .iter()
            .filter_map(|v| v.node_id)
            .chain(self.nodes.iter().map(|n| n.id));
        let mut out = HashMap::new();
        for id in ids {
            let Some(key) = self.node_key(id) else {
                continue;
            };
            if let Some(gi) = self
                .patchbay
                .groups
                .iter()
                .position(|g| g.members.contains(&key))
            {
                out.entry(id).or_insert(gi);
            }
        }
        out
    }

    /// Adds `id` to the patchbay selection, or takes it out if it is there.
    pub fn toggle_node_selected(&mut self, id: NodeId) {
        let sel = &mut self.patchbay.selection;
        if let Some(i) = sel.iter().position(|&s| s == id) {
            sel.remove(i);
        } else {
            sel.push(id);
        }
    }

    /// Whether the selection holds enough nodes to group.
    pub fn can_group_selection(&self) -> bool {
        self.patchbay.selection.len() >= 2 && self.selection_names().len() >= 2
    }

    fn selection_names(&self) -> Vec<String> {
        let grouped = self.grouped_nodes();
        self.patchbay
            .selection
            .iter()
            .filter(|id| !grouped.contains_key(id))
            .filter_map(|&id| self.node_key(id))
            .collect()
    }

    /// Groups the selected nodes that are not in a group yet, and clears the selection.
    /// Returns the new group's index, or `None` when fewer than two nodes were picked.
    pub fn group_selection(&mut self) -> Option<usize> {
        let members = self.selection_names();
        self.patchbay.selection.clear();
        if members.len() < 2 {
            return None;
        }
        let n = self.patchbay.groups.len() + 1;
        // At most `groups.len()` names are taken, so one of the next that many + 1 is free.
        let name = (n..=n + self.patchbay.groups.len())
            .map(|i| format!("Group {i}"))
            .find(|name| self.patchbay.groups.iter().all(|g| g.name != *name))
            .unwrap_or_else(|| format!("Group {n}"));
        self.patchbay.groups.push(NodeGroup::new(name, members));
        Some(self.patchbay.groups.len() - 1)
    }

    /// Dissolves group `index`, putting its members back on the graph.
    pub fn ungroup(&mut self, index: usize) {
        if index < self.patchbay.groups.len() {
            self.patchbay.groups.remove(index);
        }
    }

    /// Folds `target`'s effect chain into one card on the patchbay, or unfolds it.
    pub fn toggle_chain_folded(&mut self, target: &str) {
        let folded = &mut self.patchbay.folded_chains;
        if !folded.remove(target) {
            folded.insert(target.to_owned());
        }
    }

    /// Group names and members, in the order `gui.toml` keeps them.
    pub fn group_prefs(&self) -> Vec<(String, Vec<String>)> {
        self.patchbay
            .groups
            .iter()
            .map(|g| (g.name.clone(), g.members.clone()))
            .collect()
    }

    /// Restores groups saved in `gui.toml`, skipping ones with fewer than two members.
    pub fn apply_group_prefs(&mut self, groups: Vec<(String, Vec<String>)>) {
        self.patchbay.groups = groups
            .into_iter()
            .filter(|(_, members)| members.len() >= 2)
            .map(|(name, members)| NodeGroup::new(name, members))
            .collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grouping_needs_two_ungrouped_nodes_and_ungrouping_restores_them() {
        let mut state = UiState::demo_console();
        let ids: Vec<NodeId> = state.nodes.iter().take(3).map(|n| n.id).collect();
        let [a, b, c] = ids[..] else {
            panic!("demo has fewer than three nodes");
        };

        state.toggle_node_selected(a);
        assert!(!state.can_group_selection());
        assert_eq!(state.group_selection(), None);
        assert_eq!(state.patchbay.selection, []);

        state.toggle_node_selected(a);
        state.toggle_node_selected(b);
        state.toggle_node_selected(b);
        state.toggle_node_selected(b);
        assert_eq!(state.group_selection(), Some(0));
        let grouped = state.grouped_nodes();
        assert_eq!(grouped.get(&a), Some(&0));
        assert_eq!(grouped.get(&b), Some(&0));
        assert_eq!(grouped.get(&c), None);

        // A node already in a group does not count toward a new one.
        state.toggle_node_selected(a);
        state.toggle_node_selected(c);
        assert!(!state.can_group_selection());

        let saved = state.group_prefs();
        state.ungroup(0);
        assert_eq!(state.grouped_nodes().len(), 0);
        state.apply_group_prefs(saved);
        assert_eq!(state.patchbay.groups[0].name, "Group 1");
        assert_eq!(state.grouped_nodes().len(), 2);
    }
}
