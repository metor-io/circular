//! The create-issue modal (plan 07 §8).

use circular_types::{CreateIssue, IssueId, RepoId, StatusCategory};
use gpui::{
    AnyElement, App, ClickEvent, Context, ElementId, Entity, EntityId, EventEmitter, FocusHandle,
    Focusable, IntoElement, KeyDownEvent, Pixels, Point, Render, Window, div, prelude::*, px,
};
use metor_gpui::{
    Avatar, CONTROL_HEIGHT, CONTROL_RADIUS, DialogButton, Icon, Modal, StateTone, TextField, TextFieldHost, Toasts, TooltipText,
    primary_modifier, theme,
};

use crate::views::common::{HEADING, SMALL, TEXT};
use crate::layout::ordered_statuses;
use crate::settings::Settings;
use crate::views::common::{option_color, priority_icon, status_icon};
use crate::views::fields::{self, Field, Values, value_text};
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
    body: TextField,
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
            body: TextField::new("Add a description…", cx).multiline(),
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
    pub const COMPACT_HEIGHT: f32 = 12.0 * 2.0 + TEXT * 4.0 / 3.0 + 8.0 + CONTROL_HEIGHT - 4.0 + 2.0;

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
            prose: self.body.text.clone(),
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
            self.body.clear();
            self.part = Part::Title;
        } else {
            cx.emit(Closed);
        }
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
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
            "tab" => {
                self.part = match self.part {
                    Part::Title => Part::Body,
                    Part::Body => Part::Title,
                };
            }
            _ => {
                let field = match self.part {
                    Part::Title => &mut self.title,
                    Part::Body => &mut self.body,
                };
                field.handle_key_down(event, cx);
            }
        }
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

    /// The inline shape, as Linear's sub-issue composer: the status and title, the description,
    /// then a row of property chips with Cancel and Create.
    fn render_inline(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let (repo, status, texts, avatar) = {
            let replica = &self.workspace.read(cx).replica;
            let repo = self.values.repo.as_ref().and_then(|r| replica.repos.get(r)).map(|r| r.spec.name.clone());
            let ws = replica.workspace.as_ref().map(|w| &w.spec);
            let status = self.values.status.as_ref().and_then(|s| ws?.status(s)).map(|s| (s.category, option_color(&s.color)));
            let texts: Vec<(Field, Option<String>)> =
                Field::ALL.into_iter().map(|f| (f, value_text(f, &self.values, replica))).collect();
            let avatar = self.values.assignees.first().and_then(|u| replica.users.get(u)).map(|u| {
                (u.spec.login.clone(), u.spec.avatar_url.clone())
            });
            (repo, status, texts, avatar)
        };
        let chip = |id: ElementId, lead: Option<AnyElement>, text: Option<String>, set: bool| {
            div()
                .id(id)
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
                .hover(|s| s.bg(theme.selection_bg))
                .children(lead)
                .children(text)
        };
        let mut chips: Vec<AnyElement> = Vec::new();
        chips.push(
            chip("composer-repo".into(), Some(Icon::Entity.svg(12.0, theme.text_tertiary).into_any_element()), repo.clone().or(Some("Repository".into())), repo.is_some())
                .on_click(cx.listener(|m, e: &ClickEvent, window, cx| m.open_repos(Some(e.position()), window, cx)))
                .into_any_element(),
        );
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
                chip(("composer-field", ix).into(), Some(lead), Some(text.unwrap_or_else(|| field.label().to_string())), set)
                    .on_click(cx.listener(move |m, e: &ClickEvent, window, cx| m.open(field, Some(e.position()), window, cx)))
                    .into_any_element(),
            );
        }
        if hidden {
            chips.push(
                chip("composer-more".into(), None, Some("…".into()), false)
                    .tooltip(|_, cx| TooltipText::build("More properties".into(), cx))
                    .on_click(cx.listener(|m, e: &ClickEvent, window, cx| m.open_more(Some(e.position()), window, cx)))
                    .into_any_element(),
            );
        }
        let field = |part: Part, this: &Self, cx: &mut Context<Self>| {
            let text = match part {
                Part::Title => &this.title,
                Part::Body => &this.body,
            };
            let el = if this.part == part {
                text.input_element(&this.focus, cx.entity().downgrade()).into_any_element()
            } else {
                text.static_element().into_any_element()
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
        };
        let title = field(Part::Title, self, cx).text_size(px(HEADING)).text_color(theme.text_primary);
        let body = field(Part::Body, self, cx).text_size(px(TEXT)).text_color(theme.text_secondary);
        let status_icon = div()
            .id("composer-status")
            .cursor_pointer()
            .tooltip(|_, cx| TooltipText::build("Status".into(), cx))
            .on_click(cx.listener(|m, e: &ClickEvent, window, cx| m.open(Field::Status, Some(e.position()), window, cx)))
            .child(status_icon(
                status.map(|(c, _)| c),
                status.map_or(theme.text_tertiary, |(_, c)| c),
                16.0,
            ));
        let button = |id: &'static str, label: &'static str, primary: bool| {
            div()
                .id(id)
                .h(px(CONTROL_HEIGHT))
                .px(px(12.0))
                .flex()
                .items_center()
                .rounded(px(CONTROL_RADIUS))
                .text_size(px(TEXT))
                .text_color(theme.text_primary)
                .cursor_pointer()
                .when(primary, |b| b.border_1().border_color(theme.border_primary).bg(theme.bg_secondary))
                .hover(|s| s.bg(theme.selection_bg))
                .child(label)
        };
        if self.compact {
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
                .border_color(theme.control_active)
                .bg(theme.surface_bg())
                .track_focus(&self.focus)
                .on_key_down(cx.listener(Self::on_key))
                // A click elsewhere closes an empty draft; one into its own picker doesn't.
                .on_mouse_down_out(cx.listener(|m, _, _, cx| {
                    if m.overlay.is_none() && m.title.text.trim().is_empty() {
                        cx.emit(Closed);
                    }
                }))
                .child(div().flex().child(title.text_size(px(TEXT))))
                .child(div().flex().flex_row().gap(px(6.0)).overflow_hidden().children(chips));
            let overlay = self.render_overlay(window);
            return div().relative().child(card).children(overlay).into_any_element();
        }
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
            .child(div().flex().flex_row().items_center().gap(px(10.0)).child(status_icon).child(title))
            .child(div().min_h(px(20.0)).flex().child(body))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(div().flex().flex_row().flex_wrap().gap(px(6.0)).flex_1().min_w_0().children(chips))
                    .child(button("composer-cancel", "Cancel", false).on_click(cx.listener(|_, _, _, cx| cx.emit(Closed))))
                    .child(button("composer-create", "Create", true).on_click(cx.listener(|m, _, _, cx| m.create(cx)))),
            );
        // The card's pickers open where they were clicked, which places them in the window.
        let overlay = self.render_overlay(window);
        div().relative().child(card).children(overlay).into_any_element()
    }

    /// The picker open over the draft, if any.
    fn render_overlay(&self, window: &Window) -> Option<AnyElement> {
        self.overlay.as_ref().map(|o| o.render(window))
    }
}

impl TextFieldHost for CreateModal {
    fn text_field(&mut self) -> Option<&mut TextField> {
        Some(match self.part {
            Part::Title => &mut self.title,
            Part::Body => &mut self.body,
        })
    }

    fn text_field_changed(&mut self, cx: &mut Context<Self>) {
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
        if self.inline {
            return self.render_inline(window, cx);
        }
        let theme = theme(cx);
        let (repo, texts) = {
            let replica = &self.workspace.read(cx).replica;
            let repo = self
                .values
                .repo
                .as_ref()
                .and_then(|r| replica.repos.get(r))
                .map_or("Choose a repository".to_string(), |r| format!("{}/{}", r.spec.owner, r.spec.name));
            let texts: Vec<Option<String>> = Field::ALL
                .iter()
                .map(|f| value_text(*f, &self.values, replica))
                .collect();
            (repo, texts)
        };
        let chip = |id: (&'static str, usize), text: String, set: bool| {
            div()
                .id(id)
                .h(px(24.0))
                .px(px(8.0))
                .flex()
                .items_center()
                .rounded(px(4.0))
                .border_1()
                .border_color(theme.border_primary)
                .text_size(px(SMALL))
                .text_color(if set { theme.text_primary } else { theme.text_tertiary })
                .cursor_pointer()
                .hover(|s| s.bg(theme.selection_bg))
                .child(text)
        };
        let chips = Field::ALL.into_iter().zip(texts).enumerate().map(|(ix, (field, text))| {
            let set = text.is_some();
            chip(("create-field", ix), text.unwrap_or_else(|| field.label().to_string()), set)
                .on_click(cx.listener(move |m, e: &ClickEvent, window, cx| m.open(field, Some(e.position()), window, cx)))
        })
        .collect::<Vec<_>>();
        let field_box = |part: Part, field: &TextField, min_h: f32, this: &Self, cx: &mut Context<Self>| {
            let active = this.part == part;
            div()
                .id(match part {
                    Part::Title => "create-title",
                    Part::Body => "create-body",
                })
                .min_h(px(min_h))
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(if active { theme.control_active } else { theme.border_primary })
                .bg(theme.bg_secondary)
                .on_click(cx.listener(move |m, _, window, cx| {
                    m.part = part;
                    m.focus.focus(window, cx);
                    cx.notify();
                }))
                .child(if active {
                    field.input_element(&this.focus, cx.entity().downgrade()).into_any_element()
                } else {
                    field.static_element().into_any_element()
                })
        };
        let title = field_box(Part::Title, &self.title, 32.0, self, cx).text_size(px(HEADING));
        let body = field_box(Part::Body, &self.body, 120.0, self, cx);
        let more = self.more;
        let modal = Modal::new("New issue")
            .child(
                div()
                    .id("create-modal")
                    .w(px(620.0))
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .track_focus(&self.focus)
                    .on_key_down(cx.listener(Self::on_key))
                    .child(
                        chip(("create-repo", 0), repo, true)
                            .on_click(cx.listener(|m, e: &ClickEvent, window, cx| m.open_repos(Some(e.position()), window, cx))),
                    )
                    .child(title)
                    .child(body)
                    .child(div().flex().flex_row().flex_wrap().gap(px(6.0)).children(chips))
                    .child(
                        div()
                            .id("create-more")
                            .flex()
                            .flex_row()
                            .gap(px(6.0))
                            .items_center()
                            .text_size(px(SMALL))
                            .cursor_pointer()
                            .on_click(cx.listener(|m, _, _, cx| {
                                m.more = !m.more;
                                cx.notify();
                            }))
                            .child(if more { "☑" } else { "☐" })
                            .child("Create more"),
                    ),
            )
            .action(DialogButton::new("create-cancel", "Cancel", None).on_click(cx.listener(|_, _, _, cx| cx.emit(Closed))))
            .action(
                DialogButton::new(
                    "create-submit",
                    if self.creating { "Creating…" } else { "Create issue ⌘↵" },
                    Some(StateTone::Active),
                )
                .on_click(cx.listener(|m, _, _, cx| m.create(cx))),
            )
            .on_dismiss(cx.listener(|_, _, _, cx| cx.emit(Closed)));
        let overlay = self.render_overlay(window);
        div().absolute().inset_0().child(modal).children(overlay).into_any_element()
    }
}
