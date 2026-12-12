//! The create-issue modal (plan 07 §8).

use circular_types::{CreateIssue, IssueId, RepoId, StatusCategory};
use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, IntoElement, KeyDownEvent,
    Render, Window, div, prelude::*, px,
};
use metor_gpui::{
    DialogButton, Modal, Palette, Picker, PickerEvent, PickerItem, StateTone, TextField,
    TextFieldHost, Toasts, primary_modifier, theme,
};

use crate::layout::ordered_statuses;
use crate::settings::Settings;
use crate::views::fields::{Field, FieldOverlay, Values, value_text};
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

enum Overlay {
    Field(FieldOverlay),
    Repo(Entity<Picker>),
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
            title: TextField::new("Issue title", cx),
            body: TextField::new("Add a description…", cx).multiline(),
            part: Part::Title,
            focus,
            values,
            parent,
            more: false,
            creating: false,
            overlay: None,
        }
    }

    fn close_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn open(&mut self, field: Field, window: &mut Window, cx: &mut Context<Self>) {
        let choices = FieldOverlay::choices(field, &self.workspace.read(cx).replica, std::slice::from_ref(&self.values));
        let this = cx.entity().downgrade();
        let apply = move |patch: circular_types::IssuePatch, cx: &mut App| {
            let _ = this.update(cx, |m, cx| {
                m.values.apply(&patch);
                cx.notify();
            });
        };
        let o = FieldOverlay::open(field, choices, apply, Self::close_overlay, window, cx);
        self.overlay = Some(Overlay::Field(o));
        cx.notify();
    }

    fn open_repos(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let w = self.workspace.read(cx);
        let mut items: Vec<PickerItem> = w
            .replica
            .repos
            .values()
            .filter(|r| !r.spec.archived)
            .map(|r| {
                PickerItem::new(r.id.to_string(), format!("{}/{}", r.spec.owner, r.spec.name))
                    .checked(self.values.repo.as_ref() == Some(&r.id))
            })
            .collect();
        items.sort_by(|a, b| a.label.cmp(&b.label));
        let picker = cx.new(|cx| Picker::new("Repository…", items, cx).width(420.0));
        cx.subscribe_in(&picker, window, |m, _, event: &PickerEvent, window, cx| match event {
            PickerEvent::Picked(id) => {
                let repo = RepoId::from(id.to_string());
                if m.values.repo.as_ref() != Some(&repo) {
                    // Labels belong to a repo.
                    m.values.labels.clear();
                }
                m.values.repo = Some(repo);
                m.close_overlay(window, cx);
            }
            PickerEvent::Dismissed => m.close_overlay(window, cx),
            _ => {}
        })
        .detach();
        picker.read(cx).focus_handle(cx).focus(window, cx);
        self.overlay = Some(Overlay::Repo(picker));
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
            title,
            prose: self.body.text.clone(),
            patch,
        };
        Settings::update(cx, |s| s.last_repo = Some(repo));
        let task = self.workspace.update(cx, |w, cx| w.create(create, cx));
        cx.spawn(async move |m, cx| {
            let result = task.await;
            let _ = m.update(cx, |m, cx| {
                m.creating = false;
                match result {
                    Ok(r) => {
                        let key = issue_path(&m.workspace.read(cx).replica, &r.issue.id)
                            .map_or_else(|| format!("#{}", r.issue.spec.number), |p| format!("{}#{}", p.repo, p.number));
                        Toasts::push(StateTone::Success, format!("Created {key}"), cx);
                        if m.more {
                            m.title.clear();
                            m.body.clear();
                            m.part = Part::Title;
                        } else {
                            cx.emit(Closed);
                        }
                    }
                    Err(Some(e)) => {
                        Toasts::push(StateTone::Failure, format!("Couldn't create the issue: {e}"), cx);
                    }
                    Err(None) => cx.emit(Closed),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let ks = &event.keystroke;
        match ks.key.as_str() {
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
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
                .text_size(px(11.0))
                .text_color(if set { theme.text_primary } else { theme.text_tertiary })
                .cursor_pointer()
                .hover(|s| s.bg(theme.selection_bg))
                .child(text)
        };
        let chips = Field::ALL.into_iter().zip(texts).enumerate().map(|(ix, (field, text))| {
            let set = text.is_some();
            chip(("create-field", ix), text.unwrap_or_else(|| field.label().to_string()), set)
                .on_click(cx.listener(move |m, _, window, cx| m.open(field, window, cx)))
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
                    field.element().into_any_element()
                })
        };
        let title = field_box(Part::Title, &self.title, 32.0, self, cx).text_size(px(15.0));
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
                            .on_click(cx.listener(|m, _, window, cx| m.open_repos(window, cx))),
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
                            .text_size(px(11.0))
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
        let overlay = match &self.overlay {
            Some(Overlay::Field(o)) => Some(o.render(cx)),
            Some(Overlay::Repo(p)) => Some(Palette::new(p.clone()).into_any_element()),
            None => None,
        };
        div().absolute().inset_0().child(modal).children(overlay)
    }
}
