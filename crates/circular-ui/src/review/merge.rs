//! The merge control's pure core (plan 17 §7, D177): what the header's split button says and
//! offers for a pull request's state, and what changed when GitHub says the head moved.
//!
//! The button reads only the head, the caller's permissions and the method last used, so the
//! table in §7.1 is tested here without a window.

use circular_types::pull::{
    MergeMethod, MergeState, Mergeable, PullHead, PullRevision, PullState, RepoPermission, ViewerCan,
};
use circular_types::UserId;
use metor_gpui::StateTone;

/// Something the merge control can do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeAction {
    /// Marks the caller's draft ready for review.
    Ready,
    /// Merges now. The squash and merge-commit methods ask for the commit message first.
    Merge(MergeMethod),
    /// Merges now, past checks and reviews that would block it: an admin's bypass.
    Bypass(MergeMethod),
    /// Makes `method` the one the button offers, without merging.
    Choose(MergeMethod),
    Enqueue { jump: bool },
    Dequeue,
    EnableAuto(MergeMethod),
    /// Enables auto-merge here and on the open layers of the stack below, bottom first.
    EnableAutoStack(MergeMethod),
    DisableAuto,
    /// Opens the pull request on GitHub, to resolve conflicts there.
    OpenGithub,
}

/// One row of the button's menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuItem {
    pub action: MergeAction,
    pub label: String,
    /// Why the row can't be picked, shown beside it; `None` when it can.
    pub disabled: Option<String>,
    /// The method the primary part offers.
    pub checked: bool,
}

impl MenuItem {
    fn new(action: MergeAction, label: impl Into<String>) -> Self {
        Self { action, label: label.into(), disabled: None, checked: false }
    }

    fn disabled(mut self, why: impl Into<String>) -> Self {
        self.disabled = Some(why.into());
        self
    }

    fn checked(mut self, on: bool) -> Self {
        self.checked = on;
        self
    }
}

/// What the header's merge button shows: its primary part, and the menu its chevron opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeControl {
    pub label: String,
    /// What a click on the primary part does; `None` greys it out.
    pub primary: Option<MergeAction>,
    /// Hover text for the primary part: why it is greyed out, or what it does.
    pub tooltip: Option<String>,
    pub tone: Option<StateTone>,
    pub menu: Vec<MenuItem>,
}

/// What [`MergeControl::of`] reads.
pub struct MergeInputs<'a> {
    pub pull: &'a PullHead,
    pub me: &'a UserId,
    /// The caller's permissions, once their viewer is read.
    pub can: Option<ViewerCan>,
    pub permission: Option<RepoPermission>,
    /// The method last used in the pull request's repository (gap-fill 7).
    pub remembered: Option<MergeMethod>,
    /// A merge was sent and GitHub hasn't shown it merged yet.
    pub merging: bool,
}

/// The primary part's label for `method`.
pub fn method_label(method: MergeMethod) -> &'static str {
    match method {
        MergeMethod::Merge => "Merge",
        MergeMethod::Squash => "Squash and merge",
        MergeMethod::Rebase => "Rebase and merge",
    }
}

/// The menu's row for `method`, as GitHub names them.
pub fn method_choice(method: MergeMethod) -> &'static str {
    match method {
        MergeMethod::Merge => "Create a merge commit",
        MergeMethod::Squash => "Squash and merge",
        MergeMethod::Rebase => "Rebase and merge",
    }
}

/// The methods the repository allows; all three until a refetch has read them.
pub fn methods(pull: &PullHead) -> Vec<MergeMethod> {
    if pull.merge_methods.is_empty() {
        vec![MergeMethod::Merge, MergeMethod::Squash, MergeMethod::Rebase]
    } else {
        pull.merge_methods.clone()
    }
}

/// The method the button offers: the one last used here if the repository still allows it,
/// else squash when allowed, else the first allowed.
pub fn default_method(pull: &PullHead, remembered: Option<MergeMethod>) -> MergeMethod {
    let allowed = methods(pull);
    remembered
        .filter(|m| allowed.contains(m))
        .or_else(|| allowed.contains(&MergeMethod::Squash).then_some(MergeMethod::Squash))
        .unwrap_or(allowed[0])
}

/// "1st", "2nd", "3rd", "4th".
fn ordinal(n: u32) -> String {
    let suffix = match (n % 10, n % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{n}{suffix}")
}

/// What blocks merging, in the merge card's words, for the greyed-out button's hover text.
fn blocker(pull: &PullHead) -> String {
    if pull.checks.is_some_and(|c| c.required_failing > 0 || c.failing > 0) {
        return "Checks are failing".to_owned();
    }
    match (pull.review_decision, pull.merge_state) {
        (Some(circular_types::pull::ReviewDecision::ChangesRequested), _) => "Changes were requested".to_owned(),
        (Some(circular_types::pull::ReviewDecision::ReviewRequired), _) => "A review is required".to_owned(),
        (_, Some(MergeState::Behind)) => format!("Behind {}: update the branch on GitHub", pull.base.name),
        _ => "GitHub's rules for the branch block merging".to_owned(),
    }
}

impl MergeControl {
    /// The control for the pull request `i` describes (plan 17 §7.1's table). `None` hides it:
    /// a merged or closed pull request has nothing to merge.
    pub fn of(i: &MergeInputs) -> Option<Self> {
        let pull = i.pull;
        if pull.state != PullState::Open {
            return None;
        }
        let method = default_method(pull, i.remembered);
        let can = i.can.unwrap_or(ViewerCan { update: true, merge_as_admin: false, enable_auto_merge: true, apply_suggestions: true });
        let control = |label: &str, primary: Option<MergeAction>, tooltip: Option<String>, menu: Vec<MenuItem>| Self {
            label: label.to_owned(),
            primary,
            tooltip,
            tone: primary.filter(|a| matches!(a, MergeAction::Merge(_) | MergeAction::Enqueue { .. })).map(|_| StateTone::Success),
            menu,
        };
        if i.merging {
            return Some(control("Merging…", None, Some("Waiting for GitHub to merge it".to_owned()), Vec::new()));
        }
        if pull.draft {
            return Some(match pull.author.as_ref() == Some(i.me) {
                true => Self { tone: Some(StateTone::Success), ..control("Ready for review", Some(MergeAction::Ready), None, Vec::new()) },
                false => control("Draft", None, Some("A draft can't be merged until its author marks it ready".to_owned()), Vec::new()),
            });
        }
        if i.permission.is_some_and(|p| p < RepoPermission::Write) {
            return Some(control(method_label(method), None, Some("You can't merge in this repository".to_owned()), Vec::new()));
        }
        if let Some(q) = &pull.queue {
            let label = match q.position {
                0 => "Queued".to_owned(),
                n => match q.eta_secs {
                    Some(s) => format!("Queued {} · ETA {}m", ordinal(n), s.div_ceil(60)),
                    None => format!("Queued {}", ordinal(n)),
                },
            };
            return Some(control(&label, None, Some("In the merge queue".to_owned()), vec![MenuItem::new(MergeAction::Dequeue, "Remove from queue")]));
        }
        if let Some(a) = &pull.auto_merge {
            let how = match a.method {
                MergeMethod::Merge => "merge",
                MergeMethod::Squash => "squash",
                MergeMethod::Rebase => "rebase",
            };
            let menu = vec![MenuItem::new(MergeAction::DisableAuto, "Disable auto-merge")];
            return Some(control(&format!("Auto-merge: {how}"), None, Some("Merges once its requirements are met".to_owned()), menu));
        }
        if pull.mergeable == Mergeable::Conflicting || pull.merge_state == Some(MergeState::Dirty) {
            let menu = vec![MenuItem::new(MergeAction::OpenGithub, "Open on GitHub to resolve")];
            return Some(Self { tone: Some(StateTone::Failure), ..control("Has conflicts", None, Some(format!("Conflicts with {}", pull.base.name)), menu) });
        }
        // Above the bottom of a stack, auto-merge can take the layers below too (§7.1).
        let stacked = pull.stack.as_ref().is_some_and(|s| s.position > 1) && can.enable_auto_merge;
        let auto = |menu: &mut Vec<MenuItem>, m: MergeMethod| {
            let item = MenuItem::new(MergeAction::EnableAuto(m), "Enable auto-merge");
            menu.push(if can.enable_auto_merge { item } else { item.disabled("Auto-merge isn't allowed here") });
            if stacked {
                menu.push(MenuItem::new(MergeAction::EnableAutoStack(m), "Enable auto-merge, with the stack below"));
            }
        };
        if pull.queue_required {
            let mut menu = Vec::new();
            if can.merge_as_admin {
                menu.push(MenuItem::new(MergeAction::Enqueue { jump: true }, "Jump the queue"));
            }
            auto(&mut menu, method);
            return Some(control("Add to merge queue", Some(MergeAction::Enqueue { jump: false }), None, menu));
        }
        let choices = |disabled: Option<&str>| -> Vec<MenuItem> {
            methods(pull)
                .into_iter()
                .map(|m| {
                    let item = MenuItem::new(MergeAction::Choose(m), method_choice(m)).checked(m == method);
                    match disabled {
                        Some(why) => item.disabled(why),
                        None => item,
                    }
                })
                .collect()
        };
        let bypass = |menu: &mut Vec<MenuItem>| {
            if can.merge_as_admin {
                menu.push(MenuItem::new(MergeAction::Bypass(method), "Merge without waiting for requirements"));
            }
        };
        let ready = matches!(pull.merge_state, Some(MergeState::Clean | MergeState::HasHooks | MergeState::Unstable) | None | Some(MergeState::Unknown));
        if ready {
            // GitHub refuses auto-merge on a pull request it could merge now.
            return Some(control(method_label(method), Some(MergeAction::Merge(method)), None, choices(None)));
        }
        if pull.checks.is_some_and(|c| c.pending > 0 && c.failing == 0 && c.required_failing == 0) {
            let mut menu = choices(Some("Waiting for checks"));
            if stacked {
                menu.push(MenuItem::new(MergeAction::EnableAutoStack(method), "Enable auto-merge, with the stack below"));
            }
            bypass(&mut menu);
            return Some(Self {
                tone: Some(StateTone::Active),
                ..control("Enable auto-merge", Some(MergeAction::EnableAuto(method)), Some(format!("{} once the checks pass", method_label(method))), menu)
            });
        }
        let mut menu = Vec::new();
        auto(&mut menu, method);
        bypass(&mut menu);
        Some(control(method_label(method), None, Some(blocker(pull)), menu))
    }
}

/// What a push GitHub reported while the user looked changed (plan 17 §7.3): the revisions
/// before and after, when the replica holds them, and the files whose blobs differ.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Moved {
    /// The head the user looked at, and the one GitHub has.
    pub expected: String,
    pub head: String,
    /// The revisions' ordinals, once the new one is recorded.
    pub from: Option<u32>,
    pub to: Option<u32>,
    /// Paths the new revision changed against the old.
    pub files: Vec<String>,
}

impl Moved {
    /// What changed between the revisions at `expected` and `head` among `revisions`.
    pub fn new(expected: &str, head: &str, revisions: &[&PullRevision]) -> Self {
        let at = |oid: &str| revisions.iter().find(|r| r.head == oid).copied();
        let (old, new) = (at(expected), at(head));
        let mut files = Vec::new();
        if let (Some(old), Some(new)) = (old, new) {
            let blob = |r: &PullRevision, path: &str| r.files.iter().find(|f| f.path == path).map(|f| f.head_blob.clone());
            let mut paths: Vec<&str> = old.files.iter().chain(&new.files).map(|f| f.path.as_str()).collect();
            paths.sort_unstable();
            paths.dedup();
            // A file a revision doesn't list is as the merge base has it; one listed by both
            // with the same blob didn't change.
            files = paths.into_iter().filter(|p| blob(old, p) != blob(new, p)).map(str::to_owned).collect();
        }
        Self { expected: expected.to_owned(), head: head.to_owned(), from: old.map(|r| r.ordinal), to: new.map(|r| r.ordinal), files }
    }

    /// "v6 was pushed while you looked", or the commit when the revision isn't recorded yet.
    pub fn headline(&self) -> String {
        match self.to {
            Some(n) => format!("v{n} was pushed while you looked"),
            None => format!("{} was pushed while you looked", super::changes::short(&self.head)),
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::DateTime;
    use circular_types::pull::{AutoMerge, CheckSummary, QueueEntry, QueueState, RevisionFile, RevisionKind};
    use circular_types::live::CheckState;
    use circular_types::PullId;

    use super::*;

    fn me() -> UserId {
        UserId::from("me".to_owned())
    }

    fn head() -> PullHead {
        let mut p: PullHead = serde_json::from_value(serde_json::json!({
            "repo": "R_1", "number": 7, "title": "T", "state": "open", "draft": false,
            "author": "other", "assignees": [], "labels": [],
            "base": {"name": "main", "oid": "b"}, "head": {"name": "f", "oid": "h"},
            "revisions": 1, "changed_files": 1, "additions": 1, "deletions": 0,
            "mergeable": "mergeable", "requests": [], "latest_reviews": [],
            "threads": {"total": 0, "unresolved": 0}, "closes": [], "comment_count": 0,
            "github_created_at": "2026-01-01T00:00:00Z", "github_updated_at": "2026-01-01T00:00:00Z"
        }))
        .expect("a pull head");
        p.merge_state = Some(MergeState::Clean);
        p
    }

    fn control(pull: &PullHead, can: Option<ViewerCan>, remembered: Option<MergeMethod>) -> Option<MergeControl> {
        MergeControl::of(&MergeInputs { pull, me: &me(), can, permission: None, remembered, merging: false })
    }

    fn admin() -> ViewerCan {
        ViewerCan { update: true, merge_as_admin: true, enable_auto_merge: true, apply_suggestions: true }
    }

    #[test]
    fn a_clean_pull_request_merges_with_the_remembered_method() {
        let mut p = head();
        let c = control(&p, None, None).unwrap();
        assert_eq!(c.label, "Squash and merge");
        assert_eq!(c.primary, Some(MergeAction::Merge(MergeMethod::Squash)));
        let labels: Vec<&str> = c.menu.iter().map(|m| m.label.as_str()).collect();
        assert_eq!(labels, ["Create a merge commit", "Squash and merge", "Rebase and merge"]);
        assert!(c.menu[1].checked);
        // The method last used here comes first, if the repository still allows it.
        assert_eq!(control(&p, None, Some(MergeMethod::Rebase)).unwrap().label, "Rebase and merge");
        p.merge_methods = vec![MergeMethod::Merge];
        let c = control(&p, None, Some(MergeMethod::Rebase)).unwrap();
        assert_eq!(c.primary, Some(MergeAction::Merge(MergeMethod::Merge)));
        assert_eq!(c.menu.len(), 1);
    }

    #[test]
    fn blocked_pull_requests_say_why_and_offer_auto_merge() {
        let mut p = head();
        p.merge_state = Some(MergeState::Blocked);
        p.checks = Some(CheckSummary { state: CheckState::Pending, total: 3, failing: 0, pending: 2, required_failing: 0 });
        let c = control(&p, Some(admin()), None).unwrap();
        assert_eq!(c.label, "Enable auto-merge");
        assert_eq!(c.primary, Some(MergeAction::EnableAuto(MergeMethod::Squash)));
        assert!(c.menu.iter().filter(|m| matches!(m.action, MergeAction::Choose(_))).all(|m| m.disabled.is_some()));
        assert_eq!(c.menu.last().unwrap().action, MergeAction::Bypass(MergeMethod::Squash));
        // Failing checks grey the button out, with the reason; no bypass without admin.
        p.checks = Some(CheckSummary { state: CheckState::Failing, total: 3, failing: 1, pending: 0, required_failing: 1 });
        let c = control(&p, None, None).unwrap();
        assert_eq!(c.primary, None);
        assert_eq!(c.tooltip.as_deref(), Some("Checks are failing"));
        assert_eq!(c.menu.iter().map(|m| m.action).collect::<Vec<_>>(), [MergeAction::EnableAuto(MergeMethod::Squash)]);
        p.mergeable = Mergeable::Conflicting;
        let c = control(&p, None, None).unwrap();
        assert_eq!(c.label, "Has conflicts");
        assert_eq!(c.menu[0].action, MergeAction::OpenGithub);
    }

    #[test]
    fn queues_auto_merge_drafts_and_merging() {
        let mut p = head();
        p.queue_required = true;
        let c = control(&p, Some(admin()), None).unwrap();
        assert_eq!(c.primary, Some(MergeAction::Enqueue { jump: false }));
        assert_eq!(c.menu[0].action, MergeAction::Enqueue { jump: true });
        p.queue = Some(QueueEntry { position: 2, state: QueueState::Queued, enqueued_at: DateTime::UNIX_EPOCH, eta_secs: Some(840) });
        let c = control(&p, None, None).unwrap();
        assert_eq!(c.label, "Queued 2nd · ETA 14m");
        assert_eq!(c.menu[0].action, MergeAction::Dequeue);
        p.queue = None;
        p.auto_merge = Some(AutoMerge { method: MergeMethod::Squash, enabled_by: None, enabled_at: None });
        assert_eq!(control(&p, None, None).unwrap().label, "Auto-merge: squash");
        p.auto_merge = None;
        p.draft = true;
        assert_eq!(control(&p, None, None).unwrap().primary, None);
        p.author = Some(me());
        assert_eq!(control(&p, None, None).unwrap().primary, Some(MergeAction::Ready));
        p.draft = false;
        let merging = MergeControl::of(&MergeInputs { pull: &p, me: &me(), can: None, permission: None, remembered: None, merging: true });
        assert_eq!(merging.unwrap().label, "Merging…");
        p.state = PullState::Merged;
        assert_eq!(control(&p, None, None), None);
    }

    #[test]
    fn a_moved_head_lists_what_changed() {
        let file = |path: &str, blob: &str| RevisionFile {
            path: path.into(),
            previous_path: None,
            status: circular_types::diff::FileStatus::Modified,
            base_blob: Some("base".into()),
            head_blob: Some(blob.into()),
            additions: 1,
            deletions: 1,
            size: 1,
            binary: false,
            generated: false,
            hunks: None,
        };
        let rev = |ordinal: u32, head: &str, files: Vec<RevisionFile>| PullRevision {
            pull: PullId::from("p".to_owned()),
            ordinal,
            head: head.into(),
            base_tip: "b".into(),
            merge_base: "m".into(),
            kind: RevisionKind::Push,
            pushed_by: None,
            observed_at: DateTime::UNIX_EPOCH,
            files,
            truncated: false,
        };
        let v5 = rev(5, "aaa", vec![file("a.rs", "1"), file("b.rs", "2")]);
        let v6 = rev(6, "bbb", vec![file("a.rs", "1"), file("b.rs", "3"), file("c.rs", "4")]);
        let moved = Moved::new("aaa", "bbb", &[&v5, &v6]);
        assert_eq!((moved.from, moved.to), (Some(5), Some(6)));
        assert_eq!(moved.files, ["b.rs", "c.rs"]);
        assert_eq!(moved.headline(), "v6 was pushed while you looked");
        let unknown = Moved::new("aaa", "cccdddeee", &[&v5]);
        assert_eq!(unknown.to, None);
        assert!(unknown.files.is_empty());
    }
}
