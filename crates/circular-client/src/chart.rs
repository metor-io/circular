//! [`ChartEdit`]: a change to a chart kept as an operation, so it can be replayed on a newer
//! chart when the server refuses a stale one (D119).

use circular_types::{Chart, IssueId};

/// One edit to a chart's name or rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChartEdit {
    /// A new name.
    Rename(String),
    /// Puts `issues`, in their order, right after `after`'s row, or first for `None`. Rows
    /// already on the chart move; the others join it. An `after` that isn't on the chart, or
    /// is among `issues`, places them last.
    Place {
        issues: Vec<IssueId>,
        after: Option<IssueId>,
    },
    /// Adds the issues not on the chart yet, at the end, in their order.
    Append(Vec<IssueId>),
    /// Takes the issues off the chart.
    Remove(Vec<IssueId>),
}

impl ChartEdit {
    /// Applies the edit to `chart`.
    pub fn apply(&self, chart: &mut Chart) {
        match self {
            Self::Rename(name) => chart.name.clone_from(name),
            Self::Place { issues, after } => {
                chart.rows.retain(|r| !issues.contains(r));
                let at = match after {
                    None => 0,
                    Some(a) => chart
                        .rows
                        .iter()
                        .position(|r| r == a)
                        .map_or(chart.rows.len(), |i| i + 1),
                };
                let mut seen = Vec::with_capacity(issues.len());
                for i in issues {
                    if !seen.contains(i) {
                        seen.push(i.clone());
                    }
                }
                chart.rows.splice(at..at, seen);
            }
            Self::Append(issues) => {
                for i in issues {
                    if !chart.rows.contains(i) {
                        chart.rows.push(i.clone());
                    }
                }
            }
            Self::Remove(issues) => chart.rows.retain(|r| !issues.contains(r)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use circular_types::WorkspaceId;

    fn chart(rows: &[&str]) -> Chart {
        Chart {
            workspace: WorkspaceId::parse("ws_01JF8ZQK3V7W9X2Y4Z6A8B0C1D").unwrap(),
            name: "Plan".into(),
            rows: rows.iter().map(|r| IssueId::from((*r).to_owned())).collect(),
        }
    }

    fn ids(rows: &[&str]) -> Vec<IssueId> {
        rows.iter().map(|r| IssueId::from((*r).to_owned())).collect()
    }

    #[test]
    fn edits_apply() {
        let mut c = chart(&["a", "b", "c", "d"]);
        ChartEdit::Place {
            issues: ids(&["d", "e"]),
            after: Some(IssueId::from("a".to_owned())),
        }
        .apply(&mut c);
        assert_eq!(c.rows, ids(&["a", "d", "e", "b", "c"]));
        ChartEdit::Place {
            issues: ids(&["c"]),
            after: None,
        }
        .apply(&mut c);
        assert_eq!(c.rows, ids(&["c", "a", "d", "e", "b"]));
        ChartEdit::Place {
            issues: ids(&["a"]),
            after: Some(IssueId::from("gone".to_owned())),
        }
        .apply(&mut c);
        assert_eq!(c.rows, ids(&["c", "d", "e", "b", "a"]));
        ChartEdit::Append(ids(&["b", "f"])).apply(&mut c);
        ChartEdit::Remove(ids(&["c", "e"])).apply(&mut c);
        assert_eq!(c.rows, ids(&["d", "b", "a", "f"]));
        ChartEdit::Rename("Next".into()).apply(&mut c);
        assert_eq!(c.name, "Next");
    }
}
