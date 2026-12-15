//! The merge button (plan 17 §7, D177): a split button in the pull request's page bar, on
//! Overview and Changes alike, its menu, the commit message page, and "the PR changed while you
//! looked" when GitHub says the head moved.
//!
//! What the button says comes from [`review::merge`](crate::review::merge); this view sends
//! what it asks, shows it at once through the overlay (D103), and keeps what went wrong for
//! the merge card on Overview.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use circular_client::PullEdit;
use circular_types::codes::Code;
use circular_types::pull::{MergeMethod, PullHead, PullRevision};
use circular_types::review::{EnableAutoMerge, Enqueue, MergePull, PullPatch};
use circular_types::{PullId, Slug};
use gpui::{
    App, Context, Entity, IntoElement, Pixels, Point, Render, SharedString, Window, deferred, div,
    prelude::*, px,
};
use metor_gpui::inspector::rows::{CommandRow, HeaderRow, InspectorRow, TextRow};
use metor_gpui::{CONTROL_HEIGHT, DialogButton, Icon, Inspector, SplitButton, StateTone, Toasts, theme};

use crate::app::navigate;
use crate::platform;
use crate::review::merge::{MergeAction, MergeControl, MergeInputs, Moved, method_label};
use crate::review::{self};
use crate::route::{ChangesAt, PullView, Rev};
use crate::settings::Settings;
use crate::views::common::{SMALL, TEXT, icon_action};
use crate::views::menu;
use crate::workspace::WorkspaceState;

/// What went wrong with the last merge, enqueue or auto-merge, until the next one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeIssue {
    /// GitHub has a newer head than the one shown (`pull_head_moved`): what changed, and what
    /// was asked, to send again with the new head.
    Moved { moved: Moved, action: MergeAction, message: Option<(String, String)> },
    /// GitHub refused (`merge_refused`), in its words.
    Refused(String),
}

/// The merge button of one pull request's page.
pub struct MergeBar {
    workspace: Entity<WorkspaceState>,
    slug: Slug,
    pull: PullId,
    menu: Option<Entity<Inspector>>,
    issue: Option<MergeIssue>,
    /// The popup under the button saying the head moved.
    popup: bool,
}

impl MergeBar {
    pub fn new(workspace: Entity<WorkspaceState>, slug: Slug, pull: PullId, cx: &mut Context<Self>) -> Self {
        cx.observe(&workspace, |bar, _, cx| {
            // The new revision may arrive after GitHub's answer; what changed fills in then.
            if let Some(MergeIssue::Moved { moved, .. }) = &bar.issue
                && moved.to.is_none()
            {
                let fresh = bar.moved(&moved.expected, &moved.head, cx);
                if let Some(MergeIssue::Moved { moved, .. }) = &mut bar.issue {
                    *moved = fresh;
                }
            }
            cx.notify();
        })
        .detach();
        cx.observe_global::<Settings>(|_, cx| cx.notify()).detach();
        Self { workspace, slug, pull, menu: None, issue: None, popup: false }
    }

    /// What went wrong with the last merge, for the merge card.
    pub fn issue(&self) -> Option<&MergeIssue> {
        self.issue.as_ref()
    }

    /// The pull request as shown, with writes in flight.
    fn head(&self, cx: &App) -> Option<PullHead> {
        let w = self.workspace.read(cx);
        w.pending.pull(&w.replica, &self.pull).map(|(h, _)| h)
    }

    /// The button's state, or `None` when it is hidden.
    pub fn control(&self, cx: &App) -> Option<MergeControl> {
        let head = self.head(cx)?;
        let w = self.workspace.read(cx);
        let viewer = w.viewer(&self.pull);
        MergeControl::of(&MergeInputs {
            pull: &head,
            me: &w.me,
            can: viewer.as_ref().map(|v| v.can),
            permission: viewer.as_ref().map(|v| v.permission),
            remembered: Settings::get(cx).merge_methods.get(&head.repo).copied(),
            merging: w.pending.merging(&self.pull),
        })
    }

    /// `⇧M` or the chevron: the menu, at `at` or centered.
    pub fn open_menu(&mut self, at: Option<Point<Pixels>>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(control) = self.control(cx) else {
            return;
        };
        let this = cx.entity().downgrade();
        let mut rows: Vec<Box<dyn InspectorRow>> = vec![Box::new(HeaderRow::new(control.label.clone()))];
        if let Some(primary) = control.primary {
            rows.push(Box::new(command(&this, &control.label, primary)));
        }
        for item in control.menu {
            let row: Box<dyn InspectorRow> = match item.disabled {
                Some(why) => Box::new(TextRow::readonly(item.label.into(), why.into())),
                None => Box::new(command(&this, &item.label, item.action).with_check(item.checked)),
            };
            rows.push(row);
        }
        self.menu = Some(menu::open_rows(rows, at, Self::menu_closed, window, cx));
        cx.notify();
    }

    fn menu_closed(this: &mut Self, id: gpui::EntityId, _: &mut Window, cx: &mut Context<Self>) {
        if this.menu.as_ref().is_some_and(|m| m.entity_id() == id) {
            this.menu = None;
        }
        cx.notify();
    }

    /// Does `action`. Squash and merge-commit merges ask for the commit message first (§7.1).
    pub fn act(&mut self, action: MergeAction, window: &mut Window, cx: &mut Context<Self>) {
        let Some(head) = self.head(cx) else {
            return;
        };
        match action {
            MergeAction::Choose(m) => {
                let repo = head.repo.clone();
                Settings::update(cx, |s| {
                    s.merge_methods.insert(repo, m);
                });
            }
            MergeAction::OpenGithub => {
                if let Some(p) = review::pull_path(&self.workspace.read(cx).replica, &self.pull) {
                    platform::open_tab(&format!("{}/{}/{}/pull/{}", crate::session::Session::github_url(cx), p.owner, p.repo, p.number));
                }
            }
            MergeAction::Merge(m) | MergeAction::Bypass(m) if m != MergeMethod::Rebase => self.open_message(action, &head, window, cx),
            _ => self.send(action, head.head.oid.clone(), None, cx),
        }
    }

    /// The commit message page: GitHub's default headline, an optional body, and Confirm.
    fn open_message(&mut self, action: MergeAction, head: &PullHead, window: &mut Window, cx: &mut Context<Self>) {
        let (MergeAction::Merge(method) | MergeAction::Bypass(method)) = action else {
            return;
        };
        let headline = match method {
            MergeMethod::Squash => format!("{} (#{})", head.title, head.number),
            _ => {
                let owner = head.head.owner.clone().unwrap_or_default();
                let from = if owner.is_empty() { head.head.name.clone() } else { format!("{owner}/{}", head.head.name) };
                format!("Merge pull request #{} from {from}", head.number)
            }
        };
        let message = Rc::new(RefCell::new((headline.clone(), String::new())));
        let (m1, m2, m3) = (message.clone(), message.clone(), message);
        let this = cx.entity().downgrade();
        let expected = head.head.oid.clone();
        let confirm = format!("Confirm {}", method_label(method).to_lowercase());
        #[expect(clippy::arc_with_non_send_sync, reason = "inspector rows take an Arc, on gpui's one thread")]
        let rows: Vec<Box<dyn InspectorRow>> = vec![
            Box::new(HeaderRow::new("Commit message")),
            Box::new(TextRow::new("Headline".into(), headline.into(), Arc::new(move |text, _, _| m1.borrow_mut().0 = text))),
            Box::new(TextRow::new("Body".into(), SharedString::default(), Arc::new(move |text, _, _| m2.borrow_mut().1 = text))),
            Box::new(CommandRow::new(
                confirm,
                Arc::new(move |window: &mut Window, cx: &mut App| {
                    let (this, expected, m3) = (this.clone(), expected.clone(), m3.clone());
                    window.defer(cx, move |_, cx| {
                        let message = m3.borrow().clone();
                        let _ = this.update(cx, |bar, cx| bar.send(action, expected, Some(message), cx));
                    });
                }),
            )),
        ];
        self.menu = Some(menu::open_rows(rows, None, Self::menu_closed, window, cx));
        cx.notify();
    }

    /// Sends `action` against `expected`, the head the user looked at. It shows at once; a
    /// moved head or GitHub's refusal is kept for the card and the popup.
    fn send(&mut self, action: MergeAction, expected: String, message: Option<(String, String)>, cx: &mut Context<Self>) {
        let Some(head) = self.head(cx) else {
            return;
        };
        let (headline, body) = match &message {
            Some((h, b)) => (Some(h.trim().to_owned()).filter(|h| !h.is_empty()), Some(b.trim().to_owned()).filter(|b| !b.is_empty())),
            None => (None, None),
        };
        let auto = |method, include_stack| EnableAutoMerge { method, include_stack, expected_head: Some(expected.clone()) };
        let (edit, what) = match action {
            MergeAction::Ready => (PullEdit::Patch(PullPatch { draft: Some(false), ..Default::default() }), "mark it ready for review"),
            MergeAction::Merge(method) | MergeAction::Bypass(method) => {
                let repo = head.repo.clone();
                Settings::update(cx, |s| {
                    s.merge_methods.insert(repo, method);
                });
                (PullEdit::Merge(MergePull { method, expected_head: expected.clone(), headline, body }), "merge it")
            }
            MergeAction::Enqueue { jump } => (PullEdit::Enqueue(Enqueue { expected_head: expected.clone(), jump }), "add it to the merge queue"),
            MergeAction::Dequeue => (PullEdit::Dequeue, "remove it from the merge queue"),
            MergeAction::EnableAuto(m) => (PullEdit::EnableAutoMerge(auto(m, false)), "enable auto-merge"),
            MergeAction::EnableAutoStack(m) => (PullEdit::EnableAutoMerge(auto(m, true)), "enable auto-merge"),
            MergeAction::DisableAuto => (PullEdit::DisableAutoMerge, "disable auto-merge"),
            MergeAction::Choose(_) | MergeAction::OpenGithub => return,
        };
        self.issue = None;
        self.popup = false;
        let pull = self.pull.clone();
        let task = self.workspace.update(cx, |w, cx| w.pull_write(&pull, edit, cx));
        cx.spawn(async move |bar, cx| {
            let result = task.await;
            let _ = bar.update(cx, |bar, cx| {
                let Err(Some(e)) = result else {
                    if matches!(action, MergeAction::Merge(_) | MergeAction::Bypass(_)) {
                        Toasts::push(StateTone::Success, "Merging…", cx);
                    }
                    return;
                };
                let details = match &e {
                    circular_client::Error::Api { error, .. } => error.details.clone(),
                    _ => serde_json::Value::Null,
                };
                if e.is(Code::PullHeadMoved) {
                    let head = details.get("head").and_then(|h| h.as_str()).unwrap_or_default().to_owned();
                    let moved = bar.moved(&expected, &head, cx);
                    Toasts::push(StateTone::Queued, moved.headline(), cx);
                    bar.issue = Some(MergeIssue::Moved { moved, action, message });
                    bar.popup = true;
                } else if e.is(Code::MergeRefused) {
                    let why = details.get("message").and_then(|m| m.as_str()).map_or_else(|| e.to_string(), str::to_owned);
                    Toasts::push(StateTone::Failure, format!("GitHub refused: {why}"), cx);
                    bar.issue = Some(MergeIssue::Refused(why));
                } else {
                    Toasts::push(StateTone::Failure, format!("Couldn't {what}: {e}"), cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// What changed between the head the user looked at and GitHub's.
    fn moved(&self, expected: &str, head: &str, cx: &App) -> Moved {
        let w = self.workspace.read(cx);
        let revs: Vec<&PullRevision> = w.replica.revisions.values().filter(|r| r.spec.pull == self.pull).map(|r| &r.spec).collect();
        Moved::new(expected, head, &revs)
    }

    /// Sends `action` against the head shown, with `message` for a merge commit or squash:
    /// what the commit page's Confirm does.
    pub fn confirm(&mut self, action: MergeAction, message: Option<(String, String)>, cx: &mut Context<Self>) {
        if let Some(head) = self.head(cx) {
            self.send(action, head.head.oid, message, cx);
        }
    }

    /// "Merge v6 anyway": sends what was asked again, against the new head.
    pub fn retry(&mut self, cx: &mut Context<Self>) {
        let Some(MergeIssue::Moved { moved, action, message }) = self.issue.clone() else {
            return;
        };
        self.send(action, moved.head, message, cx);
    }

    /// "Review v5 → v6": Changes with that range.
    pub fn review_changes(&mut self, cx: &mut Context<Self>) {
        let Some(MergeIssue::Moved { moved, .. }) = &self.issue else {
            return;
        };
        let at = ChangesAt { from: moved.from.map(Rev::V), to: moved.to.map(Rev::V), ..Default::default() };
        self.popup = false;
        if let Some(route) = review::pull_route(&self.slug, &self.workspace.read(cx).replica, &self.pull, PullView::Changes(at)) {
            navigate(route, cx);
        }
        cx.notify();
    }

    /// Forgets what went wrong.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.issue = None;
        self.popup = false;
        cx.notify();
    }

    /// The moved head's words and actions: the files it changed, "Review vA → vB" and
    /// "Merge vB anyway". Shared by the popup and Overview's merge card.
    pub fn moved_body(moved: &Moved, bar: &Entity<Self>, cx: &App) -> gpui::Div {
        let theme = theme(cx);
        let files = match moved.files.len() {
            0 => String::new(),
            n if n <= 4 => moved.files.join(", "),
            n => format!("{} and {} more", moved.files[..3].join(", "), n - 3),
        };
        let review = match (moved.from, moved.to) {
            (Some(a), Some(b)) => format!("Review v{a} → v{b}"),
            _ => "Review the changes".to_owned(),
        };
        let anyway = moved.to.map_or_else(|| "Merge anyway".to_owned(), |b| format!("Merge v{b} anyway"));
        let (b1, b2) = (bar.downgrade(), bar.downgrade());
        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .text_size(px(TEXT))
            .when(!files.is_empty(), |d| d.child(div().text_size(px(SMALL)).text_color(theme.text_secondary).child(format!("Changed: {files}"))))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(6.0))
                    .child(DialogButton::new("merge-review-moved", review, None).on_click(move |_, _, cx| {
                        let _ = b1.update(cx, |b, cx| b.review_changes(cx));
                    }))
                    .child(DialogButton::new("merge-anyway", anyway, None).on_click(move |_, _, cx| {
                        let _ = b2.update(cx, |b, cx| b.retry(cx));
                    })),
            )
    }
}

/// A menu row that runs `action` on the bar once the menu has closed.
fn command(this: &gpui::WeakEntity<MergeBar>, label: &str, action: MergeAction) -> CommandRow {
    let this = this.clone();
    CommandRow::new(
        label.to_owned(),
        Arc::new(move |window: &mut Window, cx: &mut App| {
            let this = this.clone();
            window.defer(cx, move |window, cx| {
                let _ = this.update(cx, |bar, cx| bar.act(action, window, cx));
            });
        }),
    )
}

impl Render for MergeBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(control) = self.control(cx) else {
            return div().into_any_element();
        };
        let theme = theme(cx);
        let primary = control.primary;
        let mut button = SplitButton::new("merge", control.label.clone())
            .icon(Icon::Merge)
            .disabled(primary.is_none())
            .on_click(cx.listener(move |bar, _, window, cx| {
                if let Some(a) = primary {
                    bar.act(a, window, cx);
                }
            }))
            .on_menu({
                let bar = cx.entity().downgrade();
                move |at, window, cx| {
                    let _ = bar.update(cx, |bar, cx| bar.open_menu(Some(at), window, cx));
                }
            });
        if let Some(tone) = control.tone {
            button = button.tone(tone);
        }
        if let Some(tip) = control.tooltip {
            button = button.tooltip(tip);
        }
        let popup = match (&self.issue, self.popup) {
            (Some(MergeIssue::Moved { moved, .. }), true) => {
                let body = Self::moved_body(moved, &cx.entity(), cx);
                let card = div()
                    .w(px(360.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .p(px(12.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(theme.border_primary)
                    .bg(theme.bg_elevated)
                    .shadow_md()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(metor_gpui::state_badge(StateTone::Queued, 14.0, &theme))
                            .child(div().flex_1().text_size(px(TEXT)).text_color(theme.text_primary).child(moved.headline()))
                            .child(icon_action("merge-popup-close", Icon::Close, "Dismiss", cx).on_click(cx.listener(|bar, _, _, cx| {
                                bar.popup = false;
                                cx.notify();
                            }))),
                    )
                    .child(body);
                Some(deferred(div().absolute().top(px(CONTROL_HEIGHT + 6.0)).right(px(0.0)).child(card)).with_priority(1))
            }
            _ => None,
        };
        div()
            .relative()
            .flex_none()
            .h(px(CONTROL_HEIGHT))
            .child(button)
            .children(popup)
            .children(self.menu.clone())
            .into_any_element()
    }
}
