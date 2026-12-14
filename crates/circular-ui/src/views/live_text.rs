//! Live Markdown edited in place (plan 13, plan 14): an issue's description or a repo file.
//!
//! [`LiveText`] is the part of a view that shows a live document's text, joins it, edits it
//! where it is shown, follows collaborators and saves it. The view hosts it: it owns the
//! focus, decides when editing starts and ends, and implements
//! [`TextFieldHost`](metor_gpui::TextFieldHost) by handing out the editor's field.

use std::cell::Cell;
use std::rc::Rc;

use circular_types::live::{Doc, Session, Target};
use circular_types::Object;
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, KeyDownEvent, MouseDownEvent, SharedString,
    Task, WeakEntity, Window, div, prelude::*, px,
};
use metor_gpui::{
    CONTROL_HEIGHT, Editor, LinkHandler, Misspelling, SpellHandler, StateTone, TextFieldHost,
    Toasts, TooltipText, primary_modifier, theme,
};

use crate::platform;
use crate::settings::Settings;
use crate::views::menu::Choice;
use crate::views::common::{PROSE, SMALL};
use crate::workspace::WorkspaceState;

/// A collaborator as the header shows them: login, avatar, color, and whether they are in the
/// editor.
pub type Participant = (String, String, gpui::Hsla, bool);

/// What a key in the editor asks of the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyOutcome {
    /// The editor used it.
    Handled,
    /// End editing, keeping what was typed: Escape and ⌘Enter.
    Commit,
    /// Not the editor's.
    Ignored,
}

/// A live document's text in a view.
pub struct LiveText {
    workspace: Entity<WorkspaceState>,
    pub target: Target,
    placeholder: &'static str,
    /// The text while nobody edits it: the same layout the editor draws (D123).
    pub reader: Editor,
    /// The editor, while this client edits.
    pub editor: Option<Editor>,
    /// Whether this view holds the live document.
    joined: bool,
    /// The selection last shared with collaborators: focused, tail and caret.
    shared: Option<(bool, usize, usize)>,
    /// Repaints when a collaborator's name flag is due to go, and whether it is still to fire.
    flag_timer: Option<(Task<()>, Rc<Cell<bool>>)>,
    links: Option<LinkHandler>,
    spelling: Option<SpellHandler>,
}

impl LiveText {
    pub fn new(workspace: Entity<WorkspaceState>, target: Target, placeholder: &'static str, cx: &App) -> Self {
        Self {
            workspace,
            target,
            placeholder,
            reader: Editor::new(placeholder, cx).with_scale(PROSE),
            editor: None,
            joined: false,
            shared: None,
            flag_timer: None,
            links: None,
            spelling: None,
        }
    }

    /// Hands right-clicks on misspelled words to `handler`, which opens their menu.
    #[must_use]
    pub fn with_spelling(mut self, handler: SpellHandler) -> Self {
        self.reader.on_misspelling(handler.clone());
        self.spelling = Some(handler);
        self
    }

    /// A misspelling's menu: its suggestions, then adding the word to the dictionary.
    pub fn spelling_choices(misspelling: &Misspelling) -> Vec<Choice> {
        let mut choices: Vec<Choice> = misspelling
            .suggestions
            .iter()
            .enumerate()
            .map(|(ix, s)| Choice::new(format!("fix-{ix}"), s.clone()))
            .collect();
        choices.push(Choice::new("add", format!("Add \u{201c}{}\u{201d} to the dictionary", misspelling.word)));
        choices
    }

    /// Does what the pick `id` in a misspelling's menu says.
    pub fn spelling_pick(&mut self, misspelling: &Misspelling, id: &str, cx: &mut App) {
        if id == "add" {
            let word = misspelling.word.clone();
            Settings::update(cx, |s| {
                s.dictionary.insert(word);
            });
            return;
        }
        let fix = id.strip_prefix("fix-").and_then(|ix| ix.parse::<usize>().ok());
        if let Some(with) = fix.and_then(|ix| misspelling.suggestions.get(ix)) {
            self.replace(misspelling.range.clone(), with, &misspelling.word, cx);
        }
    }

    /// Replaces `range`, which must still read `expect`, as one edit to the draft: what a
    /// task's box and a spelling fix do. Returns whether it did.
    pub fn replace(&mut self, range: std::ops::Range<usize>, with: &str, expect: &str, cx: &mut App) -> bool {
        self.send_edits(cx);
        let text = match &self.editor {
            Some(editor) => editor.field.text.clone(),
            None => self.reader.field.text.clone(),
        };
        if text.get(range.clone()) != Some(expect) || !self.can_type(cx) {
            return false;
        }
        self.join(&text, cx);
        let target = self.target.clone();
        self.workspace.update(cx, |w, cx| {
            w.live_break(&target);
            w.live_edit(&target, &[(range, with)], cx);
            w.live_break(&target);
        });
        self.follow(cx);
        true
    }

    /// Lets `handler` claim clicked links before they open as URLs.
    #[must_use]
    pub fn with_links(mut self, handler: LinkHandler) -> Self {
        self.reader.on_link(handler.clone());
        self.links = Some(handler);
        self
    }

    /// Whether this view holds the live document.
    pub fn joined(&self) -> bool {
        self.joined
    }

    /// The live draft's text, once joined.
    pub fn text(&self, cx: &App) -> Option<String> {
        self.workspace.read(cx).live_doc(&self.target).map(|d| d.text().to_owned())
    }

    /// The document's `doc` object, if it has one.
    pub fn doc<'a>(&self, cx: &'a App) -> Option<&'a Object<Doc>> {
        self.workspace.read(cx).doc_of(&self.target)
    }

    fn session<'a>(&self, cx: &'a App) -> Option<&'a Session> {
        self.doc(cx)?.spec.session.as_ref()
    }

    /// Joins once the document has a session or this browser kept unsent text for it, so a
    /// draft shows instead of GitHub's `shown` text.
    pub fn join_if_live(&mut self, shown: Option<&str>, cx: &mut App) {
        if self.joined {
            return;
        }
        let w = self.workspace.read(cx);
        let live = self.session(cx).is_some() || w.has_offline_draft(&self.target);
        if let (true, Some(shown)) = (live, shown) {
            self.join(shown, cx);
        }
    }

    /// Joins the live document, starting from `text`, if this view hasn't.
    pub fn join(&mut self, text: &str, cx: &mut App) {
        if self.joined {
            return;
        }
        self.joined = true;
        let target = self.target.clone();
        self.workspace.update(cx, |w, _| w.join_doc(&target, text));
    }

    /// Lets go of the live document, as the view goes.
    pub fn leave(&mut self, cx: &mut App) {
        if !self.joined {
            return;
        }
        self.joined = false;
        let target = self.target.clone();
        self.workspace.update(cx, |w, _| w.leave_doc(&target));
    }

    /// Whether this client may type: the server says so on its participant once joined
    /// (D131). Before that it may, and the server ignores a reader's edits.
    pub fn can_type(&self, cx: &App) -> bool {
        let w = self.workspace.read(cx);
        let Some(replica) = w.live_doc(&self.target).and_then(|d| d.replica()) else {
            return true;
        };
        self.session(cx)
            .and_then(|s| s.participants.iter().find(|p| p.replica == replica))
            .is_none_or(|p| p.writer)
    }

    /// Opens the editor over `text` with the caret at `at`, or the end, joining first.
    /// Returns false, after saying why, when this client can't type here.
    pub fn start(&mut self, text: &str, at: Option<usize>, refused: &'static str, cx: &mut App) -> bool {
        if !self.can_type(cx) {
            Toasts::push(StateTone::Failure, refused, cx);
            return false;
        }
        self.join(text, cx);
        let mut editor = Editor::new(self.placeholder, cx).with_scale(PROSE);
        if let Some(links) = &self.links {
            editor.on_link(links.clone());
        }
        if let Some(spelling) = &self.spelling {
            editor.on_misspelling(spelling.clone());
        }
        editor.field.set_text(text);
        let at = at.unwrap_or(text.len()).min(text.len());
        editor.field.press(at, 1, false);
        editor.field.release();
        self.editor = Some(editor);
        true
    }

    /// Closes the editor, sending what was typed first. Leaving never saves to GitHub.
    pub fn stop(&mut self, cx: &mut App) {
        self.send_edits(cx);
        self.editor = None;
    }

    /// Sends what was typed into the editor to the draft.
    pub fn send_edits(&mut self, cx: &mut App) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        let edits = editor.field.take_edits();
        if edits.is_empty() {
            return;
        }
        let edits: Vec<(std::ops::Range<usize>, &str)> = edits.iter().map(|e| (e.range.clone(), e.text.as_str())).collect();
        let target = self.target.clone();
        self.workspace.update(cx, |w, cx| w.live_edit(&target, &edits, cx));
    }

    /// Brings the open editor up to the draft: others' edits, undo and the merge of a new
    /// session. The caret moves with the text around it. Returns whether it changed.
    pub fn follow(&mut self, cx: &App) -> bool {
        let Some(editor) = &mut self.editor else {
            return false;
        };
        let Some(text) = self.workspace.read(cx).live_doc(&self.target).map(|d| d.text().to_owned()) else {
            return false;
        };
        if editor.field.text == text {
            return false;
        }
        let edits: Vec<metor_gpui::Edit> = circular_types::text::Change::between(&editor.field.text, &text)
            .into_iter()
            .map(|c| metor_gpui::Edit { range: c.range, text: c.text })
            .collect();
        editor.field.apply(&edits);
        true
    }

    /// Saves the draft to GitHub: what ⌘S and the pill do.
    pub fn save(&mut self, cx: &mut App) {
        self.send_edits(cx);
        let target = self.target.clone();
        self.workspace.update(cx, |w, cx| w.save_doc(&target, cx));
    }

    /// A press on the idle text: a task's box toggles, as an edit to the draft. Returns the
    /// offset to start editing at otherwise.
    pub fn press(&mut self, offset: usize, click_count: usize, cx: &mut App) -> Option<usize> {
        let task = self.reader.highlight().task_at(offset).filter(|_| click_count == 1).cloned();
        let Some(task) = task else {
            return Some(offset);
        };
        let (range, with) = task.toggle();
        let expect = self.reader.field.text[range.clone()].to_owned();
        self.replace(range, with, &expect, cx);
        None
    }

    /// Handles a key in the editor.
    pub fn on_key(&mut self, event: &KeyDownEvent, cx: &mut App) -> KeyOutcome {
        let Some(editor) = &mut self.editor else {
            return KeyOutcome::Ignored;
        };
        let ks = &event.keystroke;
        let primary = primary_modifier(&ks.modifiers);
        match ks.key.as_str() {
            "s" if primary => {
                self.save(cx);
                return KeyOutcome::Handled;
            }
            "enter" if primary => return KeyOutcome::Commit,
            "escape" => return KeyOutcome::Commit,
            "z" if primary => {
                self.send_edits(cx);
                let (target, redo) = (self.target.clone(), ks.modifiers.shift);
                self.workspace.update(cx, |w, cx| w.live_undo(&target, redo, cx));
                self.follow(cx);
                return KeyOutcome::Handled;
            }
            _ => {}
        }
        let before = editor.field.cursor;
        if !editor.handle_key_down(event, cx) {
            return KeyOutcome::Ignored;
        }
        // Moving the caret elsewhere ends the undo step.
        let moved = editor.field.take_edits();
        let jumped = moved.is_empty() && editor.field.cursor != before;
        let edits: Vec<(std::ops::Range<usize>, &str)> = moved.iter().map(|e| (e.range.clone(), e.text.as_str())).collect();
        let target = self.target.clone();
        self.workspace.update(cx, |w, cx| {
            if jumped {
                w.live_break(&target);
            }
            if !edits.is_empty() {
                w.live_edit(&target, &edits, cx);
            }
        });
        KeyOutcome::Handled
    }

    /// Collaborators in the document, one per person.
    pub fn participants(&self, cx: &App) -> Vec<Participant> {
        let w = self.workspace.read(cx);
        let theme = theme(cx);
        let Some(session) = self.session(cx) else {
            return Vec::new();
        };
        let doc = w.live_doc(&self.target);
        let mut out: Vec<Participant> = Vec::new();
        for p in &session.participants {
            let Some(user) = w.replica.users.get(&p.user) else { continue };
            let mine = doc.and_then(|d| d.replica()) == Some(p.replica);
            let editing = match mine {
                true => self.editor.is_some(),
                false => doc.is_some_and(|d| d.presence.get(&p.replica).is_some_and(|pr| pr.focused)),
            };
            match out.iter_mut().find(|(login, ..)| *login == user.spec.login) {
                Some(entry) => entry.3 |= editing,
                None => out.push((
                    user.spec.login.clone(),
                    user.spec.avatar_url.clone(),
                    theme.line_colors[p.color as usize % theme.line_colors.len()],
                    editing,
                )),
            }
        }
        out
    }

    /// Collaborators' selections, for the editor to draw. A name shows for three seconds after
    /// its owner types.
    fn remotes(&self, cx: &App) -> Vec<metor_gpui::Remote> {
        let w = self.workspace.read(cx);
        let theme = theme(cx);
        let Some(doc) = w.live_doc(&self.target) else {
            return Vec::new();
        };
        let participants = self.session(cx).map(|s| s.participants.clone()).unwrap_or_default();
        let now = platform::now();
        doc.remote()
            .into_iter()
            .filter(|(replica, ..)| Some(*replica) != doc.replica())
            .map(|(replica, range, caret)| {
                let p = participants.iter().find(|p| p.replica == replica);
                let color = theme.line_colors[p.map_or(0, |p| p.color as usize) % theme.line_colors.len()];
                let name = p
                    .and_then(|p| w.replica.users.get(&p.user))
                    .map_or_else(|| "someone".to_owned(), |u| u.spec.login.clone());
                let flag = w.typed_at(&self.target, replica).is_some_and(|t| now - t < chrono::Duration::seconds(3));
                metor_gpui::Remote { range, caret, color, name: name.into(), flag }
            })
            .collect()
    }

    /// Readies a frame: the idle text follows `shown`, collaborators' selections follow the
    /// text, this client's selection is shared, and a name flag schedules its own repaint.
    pub fn prepare<V: 'static>(&mut self, shown: Option<&str>, cx: &mut Context<V>) {
        if let Some(p) = shown
            && self.reader.field.text != p
        {
            self.reader.field.set_text(p);
        }
        let remote = self.remotes(cx);
        let flagged = remote.iter().any(|r| r.flag);
        self.reader.remote = remote.clone();
        if let Some(e) = &mut self.editor {
            e.remote = remote;
        }
        self.share_presence(cx);
        let waiting = self.flag_timer.as_ref().is_some_and(|(_, w)| w.get());
        if flagged && !waiting {
            let pending = Rc::new(Cell::new(true));
            let fired = pending.clone();
            let task = cx.spawn(async move |view, cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(3100)).await;
                fired.set(false);
                let _ = view.update(cx, |_, cx| cx.notify());
            });
            self.flag_timer = Some((task, pending));
        }
    }

    /// Shares this client's selection when it changed, or that it left the editor.
    fn share_presence(&mut self, cx: &mut App) {
        if !self.workspace.read(cx).live_doc(&self.target).is_some_and(|d| d.joined()) {
            return;
        }
        let now = match &self.editor {
            Some(e) => (true, e.field.mark, e.field.cursor),
            None => (false, 0, 0),
        };
        if self.shared == Some(now) || (self.shared.is_none() && !now.0) {
            return;
        }
        self.shared = Some(now);
        let target = self.target.clone();
        self.workspace.update(cx, |w, _| w.live_presence(&target, now.0, now.1, now.2));
    }

    /// The text: the editor while editing, else the idle layout, whose presses go to
    /// `on_press` with the offset under the pointer.
    pub fn element<V: TextFieldHost>(
        &self,
        focus: &FocusHandle,
        view: WeakEntity<V>,
        on_press: impl Fn(usize, &MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        match &self.editor {
            Some(editor) => editor.input_element(focus, view).into_any_element(),
            None => self.reader.idle_element(on_press).into_any_element(),
        }
    }

    /// The draft's pill in the view's bottom-right corner (plan 13 §8): "Unsaved changes
    /// (⌘S)" while the draft is ahead of GitHub, a save in flight, or why the last one
    /// failed. A click runs `on_save`, as ⌘S does.
    pub fn draft_pill(&self, on_save: impl Fn(&mut App) + 'static, cx: &App) -> Option<AnyElement> {
        let theme = theme(cx);
        let w = self.workspace.read(cx);
        let session = self.session(cx)?;
        let key = if metor_gpui::is_mac() { "⌘S" } else { "Ctrl+S" };
        let (text, color, save) = if let Some(saving) = &session.saving {
            let by = w.replica.users.get(&saving.by).map_or("someone".to_owned(), |u| u.spec.login.clone());
            (format!("Saving as {by}…"), theme.text_tertiary, false)
        } else if let Some(error) = &session.error {
            (format!("{} ({key} to retry)", error.message), theme.state_color(StateTone::Failure), true)
        } else if session.dirty_since.is_some() {
            (format!("Unsaved changes ({key})"), theme.text_secondary, true)
        } else {
            return None;
        };
        let names: Vec<String> = session
            .contributors
            .iter()
            .map(|u| w.replica.users.get(u).map_or("someone".to_owned(), |u| u.spec.login.clone()))
            .collect();
        let tip = match names.as_slice() {
            [] => None,
            [one] => Some(format!("Edits by {one}, not on GitHub yet")),
            [rest @ .., last] => Some(format!("Edits by {} and {last}, not on GitHub yet", rest.join(", "))),
        };
        let hover = theme.selection_bg;
        Some(
            div()
                .id("draft-pill")
                .absolute()
                .bottom(px(16.0))
                .right(px(16.0))
                .h(px(CONTROL_HEIGHT - 4.0))
                .px(px(8.0))
                .flex()
                .items_center()
                .rounded(px(metor_gpui::row::PILL_RADIUS))
                .border_1()
                .border_color(theme.border_primary)
                .bg(theme.bg_elevated)
                .text_size(px(SMALL))
                .text_color(color)
                .child(text)
                .when_some(tip, |pill, tip| {
                    let tip = SharedString::from(tip);
                    pill.tooltip(move |_, cx| TooltipText::build(tip.clone(), cx))
                })
                .when(save, |pill| {
                    pill.cursor_pointer().hover(move |s| s.bg(hover)).on_click(move |_, _, cx| on_save(cx))
                })
                .into_any_element(),
        )
    }
}
