//! The comment composer (plan 17 §6.2): the live Markdown editor, single-user, in a thread
//! card's shape, for a new thread, a reply or an edit of one's own comment.
//!
//! Leaving it keeps what was typed (D170): ⌘Enter, Escape and a click elsewhere all add the
//! comment to the pending review, and "Comment now" (⇧⌘Enter) posts it at once. The host
//! sends what [`ComposerEvent::Leave`] asks and drops the composer. Unsent text is kept in
//! `sessionStorage` until it sends (gap-fill 6).

use gpui::{
    AnyElement, App, Context, EventEmitter, FocusHandle, IntoElement, KeyDownEvent, Render, SharedString,
    Subscription, Window, div, prelude::*, px,
};
use metor_gpui::{CONTROL_HEIGHT, CONTROL_RADIUS, Editor, StateTone, TextField, TextFieldHost, primary_modifier, theme};

use crate::platform::{self, Store};
use crate::review::thread::{self, ComposerFor};
use crate::views::common::{PROSE, SMALL, TEXT, hold_key, release_outside};

/// What a composer asks of its host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComposerEvent {
    /// Leave it and send what was typed: to the review, or at once when `now`.
    Leave { now: bool },
    /// Its height changed, so the row holding it measures again.
    Resized,
}

/// A comment being written.
pub struct Composer {
    pub what: ComposerFor,
    editor: Editor,
    focus: FocusHandle,
    /// Why the last send failed, shown under the text with Retry.
    pub error: Option<String>,
    /// A note over the text, such as why a line comment became a file comment.
    note: Option<SharedString>,
    /// The head's text of the lines commented on, which "Suggest" fences.
    lines: Vec<String>,
    /// Whether "Comment now" is offered.
    now: bool,
    /// Where unsent text is kept.
    key: String,
    /// The text's line count as last drawn, to notice a change of height.
    rows: usize,
    blur: Option<Subscription>,
}

impl EventEmitter<ComposerEvent> for Composer {}

impl Composer {
    /// A composer for `what` holding `text`, or what was kept unsent under `key` when `text`
    /// is empty.
    pub fn new(what: ComposerFor, text: String, key: String, cx: &mut Context<Self>) -> Self {
        let placeholder = match &what {
            ComposerFor::Reply { .. } => "Reply…",
            ComposerFor::Edit { .. } => "",
            ComposerFor::Thread { .. } => "Leave a comment…",
        };
        let mut editor = Editor::new(placeholder, cx).with_scale(PROSE);
        let kept = platform::load(Store::Tab, &key).filter(|_| text.is_empty());
        let text = kept.unwrap_or(text);
        crate::views::common::fill(&mut editor.field, &text);
        let rows = text.lines().count();
        Self { what, editor, focus: cx.focus_handle(), error: None, note: None, lines: Vec::new(), now: false, key, rows, blur: None }
    }

    /// Offers "Comment now".
    pub fn with_now(mut self, now: bool) -> Self {
        self.now = now;
        self
    }

    /// The lines "Suggest" fences.
    pub fn with_lines(mut self, lines: Vec<String>) -> Self {
        self.lines = lines;
        self
    }

    /// A note over the text.
    pub fn with_note(mut self, note: impl Into<SharedString>) -> Self {
        self.note = Some(note.into());
        self
    }

    pub fn text(&self) -> &str {
        &self.editor.field.text
    }

    /// Forgets the kept text, once it has been sent.
    pub fn forget(key: &str) {
        platform::remove(Store::Tab, key);
    }

    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    /// Takes the keys. A click elsewhere leaves it, adding what was typed to the review.
    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        self.blur = Some(cx.on_blur(&self.focus, window, |c, _, cx| {
            c.blur = None;
            cx.emit(ComposerEvent::Leave { now: false });
        }));
        cx.notify();
    }

    /// Inserts a `suggestion` fence of the lines commented on, with the caret inside
    /// (plan 17 §6.2): a suggestion is only text.
    pub fn suggest(&mut self, cx: &mut Context<Self>) {
        let lines: Vec<&str> = self.lines.iter().map(String::as_str).collect();
        let (fence, caret) = thread::suggestion(&lines);
        let field = &mut self.editor.field;
        let at = field.cursor.min(field.mark);
        let end = field.cursor.max(field.mark);
        let lead = if at > 0 && !field.text[..at].ends_with('\n') { "\n" } else { "" };
        field.replace(at..end, &format!("{lead}{fence}"));
        let caret = at + lead.len() + caret;
        field.press(caret, 1, false);
        field.release();
        self.changed(cx);
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        platform::save(Store::Tab, &self.key, &self.editor.field.text);
        let rows = self.editor.field.text.lines().count();
        if rows != self.rows {
            self.rows = rows;
            cx.emit(ComposerEvent::Resized);
        }
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        hold_key(event, cx);
        let ks = &event.keystroke;
        let primary = primary_modifier(&ks.modifiers);
        if ks.key == "enter" && primary {
            self.blur = None;
            cx.emit(ComposerEvent::Leave { now: ks.modifiers.shift && self.now });
            return;
        }
        if ks.key == "escape" {
            self.blur = None;
            cx.emit(ComposerEvent::Leave { now: false });
            return;
        }
        if primary && ks.modifiers.shift && ks.key == "s" && !self.lines.is_empty() {
            self.suggest(cx);
            return;
        }
        if self.editor.handle_key_down(event, cx) {
            self.changed(cx);
        }
    }

    fn button(id: &'static str, label: &'static str, primary: bool, cx: &mut Context<Self>, on: impl Fn(&mut Self, &mut Context<Self>) + 'static) -> AnyElement {
        let theme = theme(cx);
        let hover = theme.selection_bg;
        div()
            .id(id)
            .flex_none()
            .h(px(CONTROL_HEIGHT - 4.0))
            .px(px(8.0))
            .flex()
            .items_center()
            .rounded(px(CONTROL_RADIUS))
            .border_1()
            .border_color(if primary { theme.control_active } else { theme.border_primary })
            .bg(if primary { metor_gpui::Theme::dim(theme.control_active, 0.2) } else { theme.bg_elevated })
            .text_size(px(SMALL))
            .text_color(if primary { theme.text_primary } else { theme.text_secondary })
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            // A press here mustn't leave the composer before the click lands.
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |c, _, _, cx| on(c, cx)))
            .child(label)
            .into_any_element()
    }
}

impl TextFieldHost for Composer {
    fn text_field(&mut self) -> Option<&mut TextField> {
        Some(&mut self.editor.field)
    }

    fn text_field_changed(&mut self, cx: &mut Context<Self>) {
        self.changed(cx);
    }
}

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let focused = self.focus.is_focused(window);
        // A caret only while focused (CLAUDE.md).
        let text: AnyElement = if focused {
            self.editor.input_element(&self.focus, cx.entity().downgrade()).into_any_element()
        } else {
            self.editor.static_element().into_any_element()
        };
        let mac = metor_gpui::is_mac();
        let edit = matches!(self.what, ComposerFor::Edit { .. });
        let hint = match (edit, mac) {
            (true, true) => "⌘Enter saves",
            (true, false) => "Ctrl+Enter saves",
            (false, true) => "⌘Enter adds to your review",
            (false, false) => "Ctrl+Enter adds to your review",
        };
        let mut footer = div().flex().flex_row().items_center().gap(px(6.0)).child(
            div().flex_1().min_w_0().text_size(px(SMALL)).text_color(theme.text_tertiary).child(hint),
        );
        if !self.lines.is_empty() && !edit {
            footer = footer.child(Self::button("suggest", "Suggest", false, cx, |c, cx| c.suggest(cx)));
        }
        if self.now && !edit {
            footer = footer.child(Self::button("comment-now", "Comment now", false, cx, |_, cx| {
                cx.emit(ComposerEvent::Leave { now: true })
            }));
        }
        let label = match (edit, self.error.is_some()) {
            (true, _) => "Save",
            (false, true) => "Retry",
            (false, false) => "Add to review",
        };
        footer = footer.child(Self::button("add-to-review", label, true, cx, |c, cx| {
            c.blur = None;
            cx.emit(ComposerEvent::Leave { now: false })
        }));
        let focus = self.focus.clone();
        release_outside(div(), &self.focus)
            .id("composer")
            .key_context("Composer")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .text_size(px(TEXT))
            .children(self.note.clone().map(|n| div().text_size(px(SMALL)).text_color(theme.text_secondary).child(n)))
            .child(
                div()
                    .id("composer-text")
                    .cursor_text()
                    .min_h(px(20.0))
                    .on_click(cx.listener(move |c, _, window, cx| {
                        if !focus.is_focused(window) {
                            c.focus(window, cx);
                        }
                    }))
                    .child(text),
            )
            .children(self.error.clone().map(|e| {
                div().text_size(px(SMALL)).text_color(theme.state_color(StateTone::Failure)).child(format!("Not sent: {e}"))
            }))
            .child(footer)
    }
}

/// A card's frame, as a thread's: 6px, raised to `bg_primary`, inset in the diff.
pub fn card_frame(cx: &App) -> gpui::Div {
    let theme = theme(cx);
    div()
        .mx(px(8.0))
        .my(px(6.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .p(px(10.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(theme.border_primary)
        .bg(theme.bg_primary)
        .text_size(px(TEXT))
        .text_color(theme.text_primary)
}
