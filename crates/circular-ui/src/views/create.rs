//! The create-issue draft (plan 07 §8), in three shapes: the modal, the issue view's sub-issue
//! composer and the board's quick-create card. All three edit in place, as Linear does: a
//! borderless title and description at the size they will show at, then the property chips.

use circular_types::{CreateIssue, IssueId, RepoId, StatusCategory};
use gpui::{
    AnyElement, App, ClickEvent, Context, Div, ElementId, Entity, EntityId, EventEmitter, FocusHandle,
    Focusable, IntoElement, KeyDownEvent, MouseButton, Pixels, Point, Render, Stateful, Window, div, prelude::*, px,
};
use metor_gpui::{
    Avatar, CONTROL_HEIGHT, CONTROL_RADIUS, Editor, Icon, StateTone, TextField, TextFieldHost, Theme, Toasts, TooltipText,
    primary_modifier, theme,
};

use crate::views::common::{HEADING, PROSE, SMALL, TEXT};
use crate::layout::ordered_statuses;
use crate::settings::Settings;
use crate::views::common::{option_color, priority_icon, status_icon};
use crate::views::fields::{self, Field, Values, value_text};
use crate::views::form;
use crate::views::menu::{self, Choice, Kind, Overlay, Pick};
use crate::views::list::issue_path;
use crate::workspace::WorkspaceState;

/// The modal asks its host to close it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Closed;

/// Which text field has the keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Title,
    Body,
}

/// A draft issue, created with ⌘Enter.
pub struct CreateModal {
    workspace: Entity<WorkspaceState>,
    title: TextField,
    /// The description, in the Markdown editor the issue view uses.
    body: Editor,
    part: Part,
    focus: FocusHandle,
    /// The repo, the properties and the parent. `values.repo` is the repo.
    values: Values,
    parent: Option<IssueId>,
    /// Keep the modal open after creating, for another.
    more: bool,
    creating: bool,
    overlay: Option<Overlay>,
    /// Drawn as a card in the page, as Linear's sub-issue composer, rather than a modal.
    inline: bool,
    /// The board's quick-create (plan 08 §9): the title and a row of chips at a fixed height.
    compact: bool,
}

impl EventEmitter<Closed> for CreateModal {}

impl CreateModal {
    /// A draft starting with `values`' properties, such as a group's status, and `parent`.
    pub fn new(
        workspace: Entity<WorkspaceState>,
        mut values: Values,
        parent: Option<IssueId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let w = workspace.read(cx);
        let repos = &w.replica.repos;
        let last = Settings::get(cx).last_repo.clone();
        if values.repo.is_none() {
            values.repo = last
                .filter(|r| repos.contains_key(r))
                .or_else(|| repos.values().find(|r| !r.spec.archived).map(|r| r.id.clone()));
        }
        if values.status.is_none() {
            values.status = ordered_statuses(&w.replica)
                .into_iter()
                .find(|(_, c, _)| *c == StatusCategory::Unstarted)
                .map(|(id, _, _)| id.into());
        }
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self {
            workspace,
            title: TextField::new("Issue title", cx).font_size(px(HEADING)),
            body: Editor::new("Add a description…", cx).with_scale(PROSE),
            part: Part::Title,
            focus,
            values,
            parent,
            more: false,
            creating: false,
            overlay: None,
            inline: false,
            compact: false,
        }
    }

    /// Draws the draft as a card in the page instead of a modal: the issue view's sub-issue
    /// composer.
    pub fn inline(mut self) -> Self {
        self.inline = true;
        self
    }

    /// Draws the draft as the board's quick-create card: the title at body size, then the
    /// repo, priority, assignee and label chips, the rest behind "…". Enter creates and clears
    /// the title for the next, keeping the chips; ⌘Enter creates and closes.
    pub fn compact(mut self, cx: &mut App) -> Self {
        self.inline = true;
        self.compact = true;
        self.more = true;
        self.title = TextField::new("Issue title", cx).font_size(px(TEXT));
        self
    }

    /// The compact card's height, which stays fixed while it is open.
    pub const COMPACT_HEIGHT: f32 = 12.0 * 2.0 + Self::COMPACT_LINE + 8.0 + CONTROL_HEIGHT - 4.0 + 2.0;

    /// The compact card's title line: set on the row, so the card's height holds whatever
    /// line height the text field would choose.
    const COMPACT_LINE: f32 = 18.0;

    /// The modal's width, unless the window is narrower.
    const MODAL_WIDTH: f32 = 640.0;
    /// The least height of the modal's description, so there is room to start one.
    const MODAL_BODY: f32 = 96.0;

    fn close_overlay(&mut self, id: EntityId, _window: &mut Window, cx: &mut Context<Self>) {
        if Overlay::is(&self.overlay, id) {
            self.overlay = None;
            cx.notify();
        }
    }

    /// Opens the picker for `field`: at `at` when a click opened it, otherwise centered.
    pub fn open(&mut self, field: Field, at: Option<Point<Pixels>>, window: &mut Window, cx: &mut Context<Self>) {
        let choices = fields::choices(field, &self.workspace.read(cx).replica, std::slice::from_ref(&self.values));
        // The pick runs while the draft is being updated, so it changes the draft directly.
        let apply = |m: &mut Self, patch: circular_types::IssuePatch, cx: &mut Context<Self>| {
            m.values.apply(&patch);
            cx.notify();
        };
        self.overlay = Some(fields::open(field, choices, at, apply, Self::close_overlay, window, cx));
        cx.notify();
    }

    fn open_repos(&mut self, at: Option<Point<Pixels>>, window: &mut Window, cx: &mut Context<Self>) {
        let w = self.workspace.read(cx);
        let mut items: Vec<Choice> = w
            .replica
            .repos
            .values()
            .filter(|r| !r.spec.archived)
            .map(|r| {
                Choice::new(r.id.to_string(), format!("{}/{}", r.spec.owner, r.spec.name))
                    .checked(self.values.repo.as_ref() == Some(&r.id))
            })
            .collect();
        items.sort_by(|a, b| a.label.cmp(&b.label));
        let on_pick = |m: &mut Self, pick: Pick, _: &mut Window, cx: &mut Context<Self>| {
            let Pick::Chose(id) = pick else {
                return;
            };
            let repo = RepoId::from(id.to_string());
            if m.values.repo.as_ref() != Some(&repo) {
                // Labels belong to a repo.
                m.values.labels.clear();
            }
            m.values.repo = Some(repo);
            cx.notify();
        };
        let menu = menu::open(items, menu::Spec { kind: Kind::One, placeholder: "Repository…", at }, on_pick, Self::close_overlay, window, cx);
        self.overlay = Some(Overlay::Menu(menu));
        cx.notify();
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        let title = self.title.text.trim().to_owned();
        let Some(repo) = self.values.repo.clone() else {
            Toasts::push(StateTone::Failure, "Choose a repository first", cx);
            return;
        };
        if title.is_empty() || self.creating {
            return;
        }
        self.creating = true;
        let mut patch = self.values.patch();
        patch.parent = self.parent.clone().map(Some);
        let create = CreateIssue {
            repo: repo.clone(),
            title: title.clone(),
            prose: self.body.field.text.clone(),
            patch,
        };
        Settings::update(cx, |s| s.last_repo = Some(repo));
        let task = self.workspace.update(cx, |w, cx| w.create(create, cx));
        // The draft row shows the issue at once (D103), so the modal doesn't wait: what GitHub
        // says comes as a toast, after the modal may be gone.
        let workspace = self.workspace.clone();
        cx.spawn(async move |_, cx| {
            let result = task.await;
            cx.update(|cx| match result {
                Ok(r) => {
                    let key = issue_path(&workspace.read(cx).replica, &r.issue.id)
                        .map_or_else(|| format!("#{}", r.issue.spec.number), |p| format!("{}#{}", p.repo, p.number));
                    Toasts::push(StateTone::Success, format!("Created {key}"), cx);
                }
                Err(Some(e)) => {
                    Toasts::push(StateTone::Failure, format!("Couldn't create “{title}”: {e}"), cx);
                }
                Err(None) => {}
            });
        })
        .detach();
        self.creating = false;
        if self.more {
            self.title.clear();
            self.body.field.clear();
            self.part = Part::Title;
        } else {
            cx.emit(Closed);
        }
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        crate::views::common::hold_key(event, cx);
        let ks = &event.keystroke;
        match ks.key.as_str() {
            "enter" if self.compact && primary_modifier(&ks.modifiers) => {
                self.more = false;
                self.create(cx);
                self.more = true;
            }
            "enter" if self.compact => self.create(cx),
            "enter" if primary_modifier(&ks.modifiers) => self.create(cx),
            "enter" if self.part == Part::Title => self.part = Part::Body,
            "escape" => cx.emit(Closed),
            // In a list, Tab indents; elsewhere it moves between the title and description.
            "tab" if self.part == Part::Body && self.body.handle_key_down(event, cx) => {}
            "tab" => {
                self.part = match self.part {
                    Part::Title => Part::Body,
                    Part::Body => Part::Title,
                };
            }
            _ => {
                match self.part {
                    Part::Title => self.title.handle_key_down(event, cx),
                    Part::Body => self.body.handle_key_down(event, cx),
                };
            }
        }
        // A draft isn't shared, so its edits aren't needed.
        self.body.field.take_edits();
        cx.notify();
    }

    /// Sets the text the title field holds, for tests and the palette.
    pub fn set_title(&mut self, title: &str) {
        self.title.set_text(title);
    }

    pub fn values(&self) -> &Values {
        &self.values
    }

    /// Whether a picker is open over the draft.
    pub fn has_overlay(&self) -> bool {
        self.overlay.is_some()
    }

    /// The properties the inline shape shows as chips whether set or not; the rest show once
    /// set, and wait behind "…" until then.
    const CHIPS: [Field; 3] = [Field::Priority, Field::Assignees, Field::Labels];

    /// The properties behind the inline shape's "…" chip.
    fn more() -> impl Iterator<Item = Field> {
        Field::ALL.into_iter().filter(|f| *f != Field::Status && !Self::CHIPS.contains(f))
    }

    /// Opens the menu of the properties behind the inline shape's "…" chip.
    fn open_more(&mut self, at: Option<Point<Pixels>>, window: &mut Window, cx: &mut Context<Self>) {
        let items = Self::more().enumerate().map(|(ix, f)| Choice::new(ix.to_string(), f.label())).collect();
        let on_pick = move |m: &mut Self, pick: Pick, window: &mut Window, cx: &mut Context<Self>| {
            if let Pick::Chose(id) = pick
                && let Some(field) = id.parse::<usize>().ok().and_then(|ix| Self::more().nth(ix))
            {
                m.open(field, at, window, cx);
            }
        };
        let menu = menu::open(items, menu::Spec { kind: Kind::One, placeholder: "Set a property…", at }, on_pick, Self::close_overlay, window, cx);
        self.overlay = Some(Overlay::Menu(menu));
        cx.notify();
    }

    /// A property chip: a rounded rectangle at metor's chip height, `lead` then `text`, the
    /// text dimmed while the property is unset.
    fn chip(id: impl Into<ElementId>, lead: Option<AnyElement>, text: String, set: bool, theme: &Theme) -> Stateful<Div> {
        let hover = theme.selection_bg;
        div()
            .id(id)
            .flex_none()
            .h(px(CONTROL_HEIGHT - 4.0))
            .px(px(8.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .rounded(px(CONTROL_RADIUS))
            .border_1()
            .border_color(theme.border_primary)
            .bg(theme.bg_secondary)
            .text_size(px(TEXT))
            .text_color(if set { theme.text_primary } else { theme.text_secondary })
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .children(lead)
            .child(text)
    }

    /// A chip that shows only its icon and names itself in a tooltip, for the compact card,
    /// which is a column wide: too narrow for the chips' text. A set value's chip has a
    /// brighter outline.
    fn icon_chip(id: impl Into<ElementId>, lead: AnyElement, tip: String, set: bool, theme: &Theme) -> Stateful<Div> {
        let hover = theme.selection_bg;
        let tip = gpui::SharedString::from(tip);
        div()
            .id(id)
            .flex_none()
            .size(px(CONTROL_HEIGHT - 4.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(CONTROL_RADIUS))
            .border_1()
            .border_color(if set { theme.text_tertiary } else { theme.border_primary })
            .bg(theme.bg_secondary)
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .tooltip(move |_, cx| TooltipText::build(tip.clone(), cx))
            .child(lead)
    }

    /// A button in the draft's last row: Create is filled in the active tone, matching form and
    /// dialog buttons; Cancel is bare.
    fn button(id: &'static str, label: &'static str, primary: bool, theme: &Theme) -> Stateful<Div> {
        let hover = theme.selection_bg;
        let active = theme.state_color(StateTone::Active);
        div()
            .id(id)
            .flex_none()
            .h(px(CONTROL_HEIGHT - 4.0))
            .px(px(10.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .rounded(px(CONTROL_RADIUS))
            .text_size(px(TEXT))
            .text_color(theme.text_primary)
            .cursor_pointer()
            .when(primary, |b| b.border_1().border_color(active).bg(Theme::dim(active, 0.25)))
            .hover(move |s| s.bg(hover))
            .child(label)
    }

    /// The repo's chip, which picks the repo. `full` names its owner too.
    fn repo_chip(&self, full: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let repo = {
            let replica = &self.workspace.read(cx).replica;
            self.values.repo.as_ref().and_then(|r| replica.repos.get(r)).map(|r| {
                if full { format!("{}/{}", r.spec.owner, r.spec.name) } else { r.spec.name.clone() }
            })
        };
        let set = repo.is_some();
        let lead = Icon::Entity.svg(12.0, theme.text_tertiary).into_any_element();
        let chip = if self.compact {
            let tip = repo.map_or_else(|| "Repository".to_string(), |r| format!("Repository: {r}"));
            Self::icon_chip("composer-repo", lead, tip, set, &theme)
        } else {
            Self::chip("composer-repo", Some(lead), repo.unwrap_or_else(|| "Repository".into()), set, &theme)
        };
        chip.on_click(cx.listener(|m, e: &ClickEvent, window, cx| m.open_repos(Some(e.position()), window, cx)))
            .into_any_element()
    }

    /// The property chips: priority, assignees and labels always, the rest once set, and "…"
    /// for those still unset. The status has its own icon beside the title.
    fn chips(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = theme(cx);
        let (texts, avatar) = {
            let replica = &self.workspace.read(cx).replica;
            let texts: Vec<(Field, Option<String>)> =
                Field::ALL.into_iter().map(|f| (f, value_text(f, &self.values, replica))).collect();
            let avatar = self.values.assignees.first().and_then(|u| replica.users.get(u)).map(|u| {
                (u.spec.login.clone(), u.spec.avatar_url.clone())
            });
            (texts, avatar)
        };
        let mut chips: Vec<AnyElement> = Vec::new();
        let mut hidden = false;
        for (ix, (field, text)) in texts.into_iter().enumerate() {
            if field == Field::Status {
                continue;
            }
            let set = text.is_some();
            if !Self::CHIPS.contains(&field) && !set {
                hidden = true;
                continue;
            }
            let lead = match field {
                Field::Priority => priority_icon(self.values.priority, &theme).into_any_element(),
                Field::Assignees => match &avatar {
                    Some((login, url)) => Avatar::new(login.clone()).url(url.clone()).size(16.0).into_any_element(),
                    None => Icon::Entity.svg(12.0, theme.text_tertiary).into_any_element(),
                },
                Field::Labels => Icon::Label.svg(12.0, theme.text_tertiary).into_any_element(),
                Field::Estimate => Icon::Gauge.svg(12.0, theme.text_tertiary).into_any_element(),
                Field::Cycle => Icon::Loop.svg(12.0, theme.text_tertiary).into_any_element(),
                Field::Start => Icon::JumpToStart.svg(12.0, theme.text_tertiary).into_any_element(),
                Field::Status | Field::Target => Icon::JumpToEnd.svg(12.0, theme.text_tertiary).into_any_element(),
            };
            chips.push(
                if self.compact {
                    let tip = text.map_or_else(|| field.label().to_string(), |t| format!("{}: {t}", field.label()));
                    Self::icon_chip(("composer-field", ix), lead, tip, set, &theme)
                } else {
                    Self::chip(("composer-field", ix), Some(lead), text.unwrap_or_else(|| field.label().to_string()), set, &theme)
                }
                .on_click(cx.listener(move |m, e: &ClickEvent, window, cx| m.open(field, Some(e.position()), window, cx)))
                    .into_any_element(),
            );
        }
        if hidden {
            chips.push(
                Self::chip("composer-more", None, "…".into(), false, &theme)
                    .tooltip(|_, cx| TooltipText::build("More properties".into(), cx))
                    .on_click(cx.listener(|m, e: &ClickEvent, window, cx| m.open_more(Some(e.position()), window, cx)))
                    .into_any_element(),
            );
        }
        chips
    }

    /// The title or the description, edited in place: borderless, at the size it will show
    /// at, with a caret only while it has the keys.
    fn text(&self, part: Part, cx: &mut Context<Self>) -> Stateful<Div> {
        let active = self.part == part;
        let host = cx.entity().downgrade();
        let el = match (part, active) {
            (Part::Title, true) => self.title.input_element(&self.focus, host).into_any_element(),
            (Part::Title, false) => self.title.static_element().into_any_element(),
            (Part::Body, true) => self.body.input_element(&self.focus, host).into_any_element(),
            (Part::Body, false) => self.body.static_element().into_any_element(),
        };
        div()
            .id(match part {
                Part::Title => "composer-title",
                Part::Body => "composer-body",
            })
            .flex_1()
            .min_w_0()
            .cursor_text()
            .on_click(cx.listener(move |m, _, window, cx| {
                m.part = part;
                m.focus.focus(window, cx);
                cx.notify();
            }))
            .child(el)
    }

    /// The status icon beside the title, which picks the status.
    fn status(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = theme(cx);
        let status = {
            let replica = &self.workspace.read(cx).replica;
            let ws = replica.workspace.as_ref().map(|w| &w.spec);
            self.values.status.as_ref().and_then(|s| ws?.status(s)).map(|s| (s.category, option_color(&s.color)))
        };
        div()
            .id("composer-status")
            .flex_none()
            .cursor_pointer()
            .tooltip(|_, cx| TooltipText::build("Status".into(), cx))
            .on_click(cx.listener(|m, e: &ClickEvent, window, cx| m.open(Field::Status, Some(e.position()), window, cx)))
            .child(status_icon(status.map(|(c, _)| c), status.map_or(theme.text_tertiary, |(_, c)| c), 16.0))
    }

    /// The board's quick-create card: the title at body size over a row of chips, at a fixed
    /// height.
    fn render_compact(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let mut chips = vec![self.repo_chip(false, cx)];
        chips.extend(self.chips(cx));
        let title = self.text(Part::Title, cx).text_size(px(TEXT)).text_color(theme.text_primary);
        let card = div()
            .id("composer")
            .w_full()
            .h(px(Self::COMPACT_HEIGHT))
            .p(px(12.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(theme.focus_ring())
            .bg(theme.surface_bg())
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            // A click elsewhere closes an empty draft; one into its own picker doesn't.
            .on_mouse_down_out(cx.listener(|m, _, _, cx| {
                if m.overlay.is_none() && m.title.text.trim().is_empty() {
                    cx.emit(Closed);
                }
            }))
            .child(div().flex().h(px(Self::COMPACT_LINE)).line_height(px(Self::COMPACT_LINE)).overflow_hidden().child(title))
            .child(div().flex().flex_row().flex_none().gap(px(6.0)).overflow_hidden().children(chips));
        let overlay = self.render_overlay(window, cx);
        div().relative().child(card).children(overlay).into_any_element()
    }

    /// The inline shape, as Linear's sub-issue composer: the status and title, the description,
    /// then a row of property chips with Cancel and Create.
    fn render_inline(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let mut chips = vec![self.repo_chip(false, cx)];
        chips.extend(self.chips(cx));
        let title = self.text(Part::Title, cx).text_size(px(HEADING)).text_color(theme.text_primary);
        let body = self.text(Part::Body, cx).text_size(px(TEXT)).text_color(theme.text_secondary);
        let status = self.status(cx);
        let card = div()
            .id("composer")
            .w_full()
            .mt(px(4.0))
            .p(px(12.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(theme.border_primary)
            .bg(theme.surface_bg())
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .child(div().flex().flex_row().items_center().gap(px(10.0)).child(status).child(title))
            .child(div().min_h(px(20.0)).flex().child(body))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(div().flex().flex_row().flex_wrap().gap(px(6.0)).flex_1().min_w_0().children(chips))
                    .child(Self::button("composer-cancel", "Cancel", false, &theme).on_click(cx.listener(|_, _, _, cx| cx.emit(Closed))))
                    .child(Self::button("composer-create", "Create", true, &theme).on_click(cx.listener(|m, _, _, cx| m.create(cx)))),
            );
        // The card's pickers open where they were clicked, which places them in the window.
        let overlay = self.render_overlay(window, cx);
        div().relative().child(card).children(overlay).into_any_element()
    }

    /// The modal: the sub-issue composer's card, wider, centered over a scrim. The repo and
    /// "New issue" head it, and Create more, Cancel and Create sit in a footer of their own.
    fn render_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let repo = self.repo_chip(true, cx);
        let chips = self.chips(cx);
        let title = self.text(Part::Title, cx).text_size(px(HEADING)).text_color(theme.text_primary);
        let body = self.text(Part::Body, cx).text_size(px(TEXT)).text_color(theme.text_secondary);
        let status = self.status(cx);
        let weak = cx.entity().downgrade();
        let more = form::choice("create-more", &["Create more"], self.more.then_some(0), true, cx, move |_, _, cx| {
            let _ = weak.update(cx, |m, cx| {
                m.more = !m.more;
                cx.notify();
            });
        });
        let shortcut = if metor_gpui::is_mac() { "⌘↵" } else { "Ctrl+↵" };
        let create = Self::button("create-submit", if self.creating { "Creating…" } else { "Create issue" }, true, &theme)
            .child(div().text_size(px(SMALL)).text_color(theme.text_tertiary).child(shortcut))
            .on_click(cx.listener(|m, _, _, cx| m.create(cx)));
        let card = div()
            .id("create-modal")
            .w(px(Self::MODAL_WIDTH))
            .max_w_full()
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(theme.border_primary)
            .bg(theme.surface_bg())
            .shadow_lg()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            // Presses inside stay inside, so the scrim doesn't close the draft.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(px(TEXT))
                    .text_color(theme.text_tertiary)
                    .child(repo)
                    .child("›")
                    .child(div().text_color(theme.text_secondary).child("New issue")),
            )
            .child(div().mt(px(4.0)).flex().flex_row().items_center().gap(px(10.0)).child(status).child(title))
            .child(div().min_h(px(Self::MODAL_BODY)).flex().child(body))
            .child(div().flex().flex_row().flex_wrap().gap(px(6.0)).children(chips))
            .child(
                div()
                    .mt(px(4.0))
                    .pt(px(12.0))
                    .border_t_1()
                    .border_color(theme.border_primary)
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(more)
                    .child(div().flex_1())
                    .child(Self::button("create-cancel", "Cancel", false, &theme).on_click(cx.listener(|_, _, _, cx| cx.emit(Closed))))
                    .child(create),
            );
        let scrim = div()
            .id("create-scrim")
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .p(px(24.0))
            .bg(theme.scrim())
            // A press on the scrim closes the draft, unless it is closing one of its pickers.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|m, _, _, cx| {
                    if m.overlay.is_none() {
                        cx.emit(Closed);
                    }
                }),
            )
            .child(card);
        let overlay = self.render_overlay(window, cx);
        div().absolute().inset_0().child(scrim).children(overlay).into_any_element()
    }

    /// The picker open over the draft, if any.
    fn render_overlay(&self, window: &Window, cx: &App) -> Option<AnyElement> {
        self.overlay.as_ref().map(|o| o.render(window, cx))
    }
}

impl TextFieldHost for CreateModal {
    fn text_field(&mut self) -> Option<&mut TextField> {
        Some(match self.part {
            Part::Title => &mut self.title,
            Part::Body => &mut self.body.field,
        })
    }

    fn text_field_changed(&mut self, cx: &mut Context<Self>) {
        self.body.field.take_edits();
        cx.notify();
    }
}

impl Focusable for CreateModal {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for CreateModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.compact {
            self.render_compact(window, cx)
        } else if self.inline {
            self.render_inline(window, cx)
        } else {
            self.render_modal(window, cx)
        }
    }
}
