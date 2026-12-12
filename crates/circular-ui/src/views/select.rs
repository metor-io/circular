//! The selection the list and the board share (plan 07 §5.6, plan 08 §10.3): the focused
//! issue, the marked set, and where a Shift range starts.

use std::collections::BTreeSet;

use circular_types::IssueId;

/// Which issues a page has focused and marked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    pub focused: Option<IssueId>,
    pub marked: BTreeSet<IssueId>,
    /// Where a Shift range starts.
    pub anchor: Option<IssueId>,
}

impl Selection {
    /// Focuses `issue`, which also starts the next range there.
    pub fn focus(&mut self, issue: IssueId) {
        self.anchor = Some(issue.clone());
        self.focused = Some(issue);
    }

    /// Marks `issue`, or unmarks it if it was marked.
    pub fn toggle(&mut self, issue: IssueId) {
        if !self.marked.remove(&issue) {
            self.marked.insert(issue.clone());
        }
        self.anchor = Some(issue);
    }

    /// Marks every issue in `items` from the anchor (or the focus) to `issue`, and focuses it.
    /// Without an anchor among `items`, marks only `issue`.
    pub fn range(&mut self, issue: IssueId, items: &[IssueId]) {
        let anchor = self.anchor.clone().or_else(|| self.focused.clone());
        let a = anchor.and_then(|a| items.iter().position(|i| *i == a));
        let b = items.iter().position(|i| *i == issue);
        match (a, b) {
            (Some(a), Some(b)) => self.marked.extend(items[a.min(b)..=a.max(b)].iter().cloned()),
            _ => {
                self.marked.insert(issue.clone());
            }
        }
        self.focused = Some(issue);
    }

    /// Keeps only what `shown` still holds; a focus that went moves to `first`.
    pub fn retain(&mut self, shown: &BTreeSet<IssueId>, first: Option<&IssueId>) {
        if self.focused.as_ref().is_none_or(|f| !shown.contains(f)) {
            self.focused = first.cloned();
        }
        self.marked.retain(|m| shown.contains(m));
    }

    /// What an action applies to: the marked issues, or else the focused one.
    pub fn targets(&self) -> Vec<IssueId> {
        if self.marked.is_empty() {
            self.focused.iter().cloned().collect()
        } else {
            self.marked.iter().cloned().collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(names: &[&str]) -> Vec<IssueId> {
        names.iter().map(|n| IssueId::from((*n).to_owned())).collect()
    }

    #[test]
    fn ranges_and_targets() {
        let items = ids(&["a", "b", "c", "d"]);
        let mut s = Selection::default();
        assert!(s.targets().is_empty());
        s.focus(items[1].clone());
        assert_eq!(s.targets(), ids(&["b"]));
        s.range(items[3].clone(), &items);
        assert_eq!(s.targets(), ids(&["b", "c", "d"]));
        assert_eq!(s.focused, Some(items[3].clone()));
        s.toggle(items[2].clone());
        assert_eq!(s.targets(), ids(&["b", "d"]));
        s.retain(&ids(&["a", "d"]).into_iter().collect(), Some(&items[0]));
        assert_eq!(s.targets(), ids(&["d"]));
        assert_eq!(s.focused, Some(items[3].clone()));
    }
}
