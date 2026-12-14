//! The pending review (plan 17 §6.3, D171): a pill at the bottom right counting the caller's
//! drafts, and the card it opens to submit them with a verdict and a summary.
//!
//! The summary is kept on this side until Submit, in `sessionStorage` (GitHub's pending
//! review has no route to update its body). A failed submit leaves the card open with the
//! verdict, the summary and every draft as they were.

use circular_client::PullEdit;
use circular_types::review::{ReviewEvent, SubmitReview};
use circular_types::{PullId, Slug};
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, IntoElement, KeyDownEvent, Render, Subscription, Window, div,
    prelude::*, px,
};
use metor_gpui::{
    CONTROL_HEIGHT, DialogButton, Editor, Icon, Inspector, StateTone, TextField, TextFieldHost, Toasts,
    TooltipText, primary_modifier, theme,
};

use metor_gpui::row::PILL_RADIUS;

use crate::app::navigate;
use crate::platform::{self, Store};
use crate::review::{self, thread as rt};
use crate::route::{ChangesAt, PullView};
use crate::views::common::{PROSE, SMALL, TEXT, hold_key, icon_action, release_outside, selector};
use crate::views::menu::{self, Choice, Kind, Pick};
use crate::workspace::WorkspaceState;

/// The verdicts, in the selector's order.
const VERDICTS: [ReviewEvent; 3] = [ReviewEvent::Comment, ReviewEvent::Approve, ReviewEvent::RequestChanges];

/// The pill and the submit card of one pull request's pending review.
pub struct ReviewBar {
    workspace: Entity<WorkspaceState>,
    slug: Slug,
    pull: PullId,
    /// The card is open.
    open: bool,
    verdict: ReviewEvent,
    summary: Editor,
    focus: FocusHandle,
    /// Whether the summary has the caret.
    editing: bool,
    /// Whether the summary has been read from the pending review yet.
    seeded: bool,
    submitting: bool,
    /// Where keys go when the card closes.
    home: FocusHandle,
    menu: Option<Entity<Inspector>>,
    _blur: Option<Subscription>,
}

impl ReviewBar {
    pub fn new(workspace: Entity<WorkspaceState>, slug: Slug, pull: PullId, home: FocusHandle, cx: &mut Context<Self>) -> Self {
        let mut summary = Editor::new("Leave a summary (optional)…", cx).with_scale(PROSE);
        if let Some(kept) = platform::load(Store::Tab, &Self::key_of(&pull)) {
            crate::views::common::fill(&mut summary.field, &kept);
        }
        let seeded = !summary.field.text.is_empty();
        cx.observe(&workspace, |_, _, cx| cx.notify()).detach();
        Self {
            workspace,
            slug,
            pull,
            open: false,
            verdict: ReviewEvent::Comment,
            summary,
            focus: cx.focus_handle(),
            editing: false,
            seeded,
            submitting: false,
            home,
            menu: None,
            _blur: None,
        }
    }

    fn key_of(pull: &PullId) -> String {
        format!("review-summary:{pull}")
    }

    /// Whether the card is open.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Whether the summary has the keys.
    pub fn holds_focus(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    /// Whether the caller is the pull request's author, who can only comment.
    fn own(&self, cx: &App) -> bool {
        let w = self.workspace.read(cx);
        w.replica.pulls.get(&self.pull).is_some_and(|p| p.spec.author.as_ref() == Some(&w.me))
    }

    /// `⇧R`: opens the card, or closes it.
    pub fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open {
            self.close(window, cx);
        } else {
            self.show(window, cx);
        }
    }

    pub fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open = true;
        if !self.seeded {
            self.seeded = true;
            let body = self.workspace.read(cx).viewer(&self.pull).and_then(|v| v.pending).map(|p| p.body);
            if let Some(body) = body.filter(|b| !b.is_empty()) {
                crate::views::common::fill(&mut self.summary.field, &body);
            }
        }
        self.edit(window, cx);
    }

    fn edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = true;
        self.focus.focus(window, cx);
        self._blur = Some(cx.on_blur(&self.focus, window, |bar, _, cx| {
            bar.editing = false;
            bar._blur = None;
            cx.notify();
        }));
        cx.notify();
    }

    /// Closes the card, keeping the verdict and the summary.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open = false;
        self.editing = false;
        self._blur = None;
        self.home.focus(window, cx);
        cx.notify();
    }

    /// Submits the review: drafts, summary and verdict in one write. The card closes at once
    /// and comes back as it was if GitHub refuses (plan 17 §8).
    pub fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.submitting {
            return;
        }
        let event = if self.own(cx) { ReviewEvent::Comment } else { self.verdict };
        let body = self.summary.field.text.trim_end().to_owned();
        let drafts = rt::draft_count(self.workspace.read(cx).viewer(&self.pull).as_ref());
        if drafts == 0 && body.trim().is_empty() && event != ReviewEvent::Approve {
            Toasts::push(StateTone::Queued, "Write a summary or a comment to submit a review", cx);
            return;
        }
        self.submitting = true;
        self.close(window, cx);
        let pull = self.pull.clone();
        let edit = PullEdit::Submit(SubmitReview { event, body });
        let task = self.workspace.update(cx, |w, cx| w.pull_write(&pull, edit, cx));
        cx.spawn(async move |bar, cx| {
            let result = task.await;
            let _ = bar.update(cx, |bar, cx| {
                bar.submitting = false;
                match result {
                    Ok(_) => {
                        bar.summary.field.set_text("");
                        bar.verdict = ReviewEvent::Comment;
                        platform::remove(Store::Tab, &Self::key_of(&bar.pull));
                        Toasts::push(StateTone::Success, "Review submitted", cx);
                    }
                    Err(e) => {
                        bar.open = true;
                        if let Some(e) = e {
                            Toasts::push(StateTone::Failure, format!("Couldn't submit the review: {e}"), cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Deletes the pending review and every draft in it, after the menu's confirmation.
    fn discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close(window, cx);
        let pull = self.pull.clone();
        self.workspace.update(cx, |w, cx| w.pull_edit(&pull, PullEdit::Discard, "discard the review", cx));
    }

    fn open_menu(&mut self, at: gpui::Point<gpui::Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let n = rt::draft_count(self.workspace.read(cx).viewer(&self.pull).as_ref());
        let label = match n {
            0 => "Discard the review".to_owned(),
            1 => "Discard the review and its comment".to_owned(),
            n => format!("Discard the review and its {n} comments"),
        };
        let spec = menu::Spec { kind: Kind::One, placeholder: "", at: Some(at) };
        self.menu = Some(menu::open(
            vec![Choice::new("discard", label)],
            spec,
            |bar: &mut Self, pick, window, cx| {
                if matches!(pick, Pick::Chose(id) if id.as_ref() == "discard") {
                    bar.discard(window, cx);
                }
            },
            |bar: &mut Self, id, _, cx| {
                if bar.menu.as_ref().is_some_and(|m| m.entity_id() == id) {
                    bar.menu = None;
                }
                cx.notify();
            },
            window,
            cx,
        ));
        cx.notify();
    }

    /// Goes to a draft in Changes.
    fn jump(&mut self, draft: &rt::DraftLine, window: &mut Window, cx: &mut Context<Self>) {
        let at = ChangesAt { file: Some(draft.path.clone()), line: draft.line, ..Default::default() };
        let route = review::pull_route(&self.slug, &self.workspace.read(cx).replica, &self.pull, PullView::Changes(at));
        self.close(window, cx);
        if let Some(route) = route {
            navigate(route, cx);
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        hold_key(event, cx);
        let ks = &event.keystroke;
        if ks.key == "enter" && primary_modifier(&ks.modifiers) {
            self.submit(window, cx);
            return;
        }
        if ks.key == "escape" {
            self.close(window, cx);
            return;
        }
        if self.summary.handle_key_down(event, cx) {
            platform::save(Store::Tab, &Self::key_of(&self.pull), &self.summary.field.text);
            cx.notify();
        }
    }

    fn render_pill(&self, drafts: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let hover = theme.selection_bg;
        let amber = theme.state_color(StateTone::Queued);
        let shortcut = if metor_gpui::is_mac() { "⇧R" } else { "Shift+R" };
        div()
            .id("review-pill")
            .h(px(CONTROL_HEIGHT - 4.0))
            .px(px(10.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .rounded(px(PILL_RADIUS))
            .border_1()
            .border_color(if drafts > 0 { amber } else { theme.border_primary })
            .bg(theme.bg_elevated)
            .text_size(px(SMALL))
            .text_color(theme.text_primary)
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .tooltip(move |_, cx| TooltipText::build(format!("Submit your review ({shortcut})").into(), cx))
            .on_click(cx.listener(|bar, _, window, cx| bar.toggle(window, cx)))
            .child(Icon::Comment.svg(12.0, if drafts > 0 { amber } else { theme.text_secondary }))
            .child(if self.submitting { "Submitting…".to_owned() } else { rt::pill_label(drafts) })
            .into_any_element()
    }

    fn render_card(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let own = self.own(cx);
        let (drafts, lines) = {
            let w = self.workspace.read(cx);
            let viewer = w.viewer(&self.pull);
            let lines = viewer.as_ref().map(|v| rt::draft_lines(v, &w.replica)).unwrap_or_default();
            (rt::draft_count(viewer.as_ref()), lines)
        };
        let verdicts: &[&str] = if own { &["Comment"] } else { &["Comment", "Approve", "Request changes"] };
        let chosen = VERDICTS.iter().position(|v| *v == self.verdict).filter(|_| !own).unwrap_or(0);
        let verdict = selector("review-verdict", verdicts, Some(chosen), {
            let bar = cx.entity().downgrade();
            move |ix, _, cx| {
                let _ = bar.update(cx, |bar, cx| {
                    bar.verdict = VERDICTS[ix];
                    cx.notify();
                });
            }
        }, cx);
        let summary: AnyElement = if self.editing && self.focus.is_focused(window) {
            self.summary.input_element(&self.focus, cx.entity().downgrade()).into_any_element()
        } else {
            let bar = cx.entity().downgrade();
            self.summary
                .idle_element(move |_, _, window, cx| {
                    let _ = bar.update(cx, |bar, cx| bar.edit(window, cx));
                })
                .into_any_element()
        };
        let mut list = div().flex().flex_col().gap(px(2.0));
        for (ix, d) in lines.into_iter().enumerate() {
            let hover = theme.selection_bg;
            list = list.child(
                div()
                    .id(("review-draft", ix))
                    .px(px(6.0))
                    .py(px(3.0))
                    .flex()
                    .flex_row()
                    .gap(px(8.0))
                    .rounded(px(metor_gpui::CONTROL_RADIUS))
                    .text_size(px(SMALL))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener({
                        let d = d.clone();
                        move |bar, _, window, cx| bar.jump(&d, window, cx)
                    }))
                    .child(div().flex_none().text_color(theme.text_secondary).child(d.place.clone()))
                    .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(theme.text_tertiary).child(d.words.clone())),
            );
        }
        let shortcut = if metor_gpui::is_mac() { "⌘Enter" } else { "Ctrl+Enter" };
        let submit_label = if self.submitting { "Submitting…" } else { "Submit review" };
        release_outside(div(), &self.focus)
            .id("review-card")
            .key_context("ReviewCard")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .w(px(420.0))
            .max_h(px(520.0))
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(12.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(theme.border_primary)
            .bg(theme.bg_elevated)
            .shadow_lg()
            .text_size(px(TEXT))
            .text_color(theme.text_primary)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(div().flex_1().child(verdict))
                    .child(icon_action("review-more", Icon::VerticalChevrons, "More", cx).on_click(cx.listener(|bar, e: &gpui::ClickEvent, window, cx| {
                        bar.open_menu(e.position(), window, cx)
                    })))
                    .child(icon_action("review-close", Icon::Close, "Close (Esc)", cx).on_click(cx.listener(|bar, _, window, cx| bar.close(window, cx)))),
            )
            .when(own, |d| {
                d.child(div().text_size(px(SMALL)).text_color(theme.text_tertiary).child("You can't approve your own pull request."))
            })
            .child(div().id("review-summary").min_h(px(60.0)).cursor_text().child(summary))
            .when(drafts > 0, |d| {
                d.child(div().text_size(px(SMALL)).text_color(theme.text_secondary).child(rt::pill_label(drafts).replace("Review · ", "")))
                    .child(div().id("review-drafts").max_h(px(200.0)).overflow_y_scroll().child(list))
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(div().flex_1().text_size(px(SMALL)).text_color(theme.text_tertiary).child(format!("{shortcut} submits")))
                    .child(DialogButton::new("review-submit", submit_label, Some(StateTone::Success)).on_click(cx.listener(|bar, _, window, cx| bar.submit(window, cx)))),
            )
            .into_any_element()
    }
}

impl TextFieldHost for ReviewBar {
    fn text_field(&mut self) -> Option<&mut TextField> {
        self.editing.then_some(&mut self.summary.field)
    }

    fn text_field_changed(&mut self, cx: &mut Context<Self>) {
        platform::save(Store::Tab, &Self::key_of(&self.pull), &self.summary.field.text);
        cx.notify();
    }
}

impl Render for ReviewBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let drafts = rt::draft_count(self.workspace.read(cx).viewer(&self.pull).as_ref());
        let composing = !self.summary.field.text.trim().is_empty();
        if drafts == 0 && !self.open && !self.submitting && !composing {
            return div().into_any_element();
        }
        let pill = self.render_pill(drafts, cx);
        let card = self.open.then(|| self.render_card(window, cx));
        div()
            .absolute()
            .bottom(px(16.0))
            .right(px(16.0))
            .flex()
            .flex_col()
            .items_end()
            .gap(px(8.0))
            .children(card)
            .child(pill)
            .children(self.menu.clone())
            .into_any_element()
    }
}
