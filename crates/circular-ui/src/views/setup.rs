//! Setting up a workspace (`/setup`, plan 07 §9.3), for server admins: find a Project,
//! review what Circular will use, then name and create the workspace.

use circular_types::api::{CreateWorkspace, FieldRole, FindProject, ProjectCandidate};
use circular_types::{EstimateScale, FieldId, OptionId, Slug, StatusCategory, StatusOption};
use gpui::{
    Context, IntoElement, KeyDownEvent, Render, SharedString, Window, div, prelude::*, px,
};
use metor_gpui::{StateTone, TextField, TextFieldHost, Toasts, theme};

use crate::views::common::TEXT;
use crate::app::{navigate, refresh_me};
use crate::route::Route;
use crate::session::Session;
use crate::views::form::{Form, button, card, choice, heading, note, row};

const OWNER: usize = 0;
const NUMBER: usize = 1;
const NAME: usize = 2;
const SLUG: usize = 3;

const CATEGORIES: [(StatusCategory, &str); 5] = [
    (StatusCategory::Backlog, "Backlog"),
    (StatusCategory::Unstarted, "Unstarted"),
    (StatusCategory::Started, "Started"),
    (StatusCategory::Done, "Done"),
    (StatusCategory::Canceled, "Canceled"),
];

/// The setup page.
pub struct SetupPage {
    form: Form,
    candidate: Option<ProjectCandidate>,
    /// The Project looked up, as the create request names it.
    project: Option<FindProject>,
    statuses: Vec<StatusOption>,
    default_done: Option<OptionId>,
    busy: bool,
    error: Option<String>,
}

impl SetupPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            form: Form::new(&["organization", "Project number", "Workspace name", "url-name (optional)"], cx),
            candidate: None,
            project: None,
            statuses: Vec::new(),
            default_done: None,
            busy: false,
            error: None,
        }
    }

    fn find(&mut self, cx: &mut Context<Self>) {
        let owner = self.form.text(OWNER).trim().to_owned();
        let Ok(number) = self.form.text(NUMBER).trim().trim_start_matches('#').parse::<u64>() else {
            self.error = Some("The Project number is the number in its URL, such as 3 in /orgs/acme/projects/3.".into());
            cx.notify();
            return;
        };
        let Some(client) = Session::get(cx).client().cloned() else {
            return;
        };
        let find = FindProject { owner, number };
        self.busy = true;
        self.error = None;
        cx.spawn(async move |page, cx| {
            let result = client.find_project(&find).await;
            if let Err(e) = &result
                && cx.update(|cx| Session::expire(e, cx))
            {
                return;
            }
            let _ = page.update(cx, |page, cx| {
                page.busy = false;
                match result {
                    Ok(c) => {
                        page.form.set(NAME, &c.project.title);
                        page.statuses.clone_from(&c.statuses);
                        page.default_done.clone_from(&c.default_done);
                        page.candidate = Some(c);
                        page.project = Some(find);
                    }
                    Err(e) => page.error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        let (Some(candidate), Some(project)) = (&self.candidate, &self.project) else {
            return;
        };
        let slug_text = self.form.text(SLUG).trim().to_owned();
        let slug = if slug_text.is_empty() {
            None
        } else {
            match slug_text.parse::<Slug>() {
                Ok(s) => Some(s),
                Err(e) => {
                    self.error = Some(e.to_string());
                    cx.notify();
                    return;
                }
            }
        };
        let create = CreateWorkspace {
            name: self.form.text(NAME).trim().to_owned(),
            slug,
            project: project.clone(),
            mapping: candidate.mapping.clone(),
            statuses: self.statuses.clone(),
            default_done: self.default_done.clone(),
            estimate_scale: EstimateScale::default(),
            auto_add_repos: Vec::new(),
            create_fields: candidate.missing.clone(),
        };
        let Some(client) = Session::get(cx).client().cloned() else {
            return;
        };
        self.busy = true;
        self.error = None;
        cx.spawn(async move |page, cx| {
            let result = client.create_workspace(&create).await;
            if let Err(e) = &result
                && cx.update(|cx| Session::expire(e, cx))
            {
                return;
            }
            let _ = page.update(cx, |page, cx| {
                page.busy = false;
                match result {
                    Ok(ws) => {
                        Toasts::push(StateTone::Success, format!("Created {}. Syncing its issues…", ws.spec.name), cx);
                        refresh_me(cx);
                        navigate(Route::issues(ws.spec.slug), cx);
                    }
                    Err(e) => page.error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        crate::views::common::hold_key(event, cx);
        if event.keystroke.key == "enter" {
            if self.candidate.is_none() {
                self.find(cx);
            }
            return;
        }
        if self.form.key(event, cx) {
            cx.notify();
        }
    }

    fn input(&self, ix: usize, window: &Window, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        self.form
            .input(ix, true, window, cx, move |page: &mut Self, window, cx| page.form.activate(ix, window, cx))
    }

    /// The candidate's mapping, role by role, with the field each role uses.
    fn review(&self, c: &ProjectCandidate, cx: &mut Context<Self>) -> gpui::Div {
        let theme = theme(cx);
        let field_name = |id: Option<&FieldId>| {
            id.and_then(|id| c.fields.iter().find(|f| &f.id == id)).map(|f| f.name.clone())
        };
        let m = &c.mapping;
        let roles = [
            (FieldRole::Status, "Status", field_name(m.status.as_ref())),
            (FieldRole::Priority, "Priority", field_name(m.priority.as_ref().map(|p| &p.field))),
            (FieldRole::Estimate, "Estimate", field_name(m.estimate.as_ref())),
            (FieldRole::Start, "Start date", field_name(m.start.as_ref())),
            (FieldRole::Target, "Target date", field_name(m.target.as_ref())),
            (FieldRole::Cycle, "Cycle", field_name(m.cycle.as_ref())),
        ];
        let rows = roles
            .into_iter()
            .map(|(role, label, field)| {
                let text = match field {
                    Some(f) => format!("uses “{f}”"),
                    None if c.missing.contains(&role) => "a new field will be created".into(),
                    None => "not used".into(),
                };
                row(label, div().text_color(theme.text_primary).child(text), cx)
            })
            .collect::<Vec<_>>();
        let labels: Vec<&str> = CATEGORIES.iter().map(|(_, l)| *l).collect();
        let statuses = self
            .statuses
            .iter()
            .enumerate()
            .map(|(n, s)| {
                let chosen = CATEGORIES.iter().position(|(c, _)| *c == s.category);
                let this = cx.entity().downgrade();
                let category = choice("setup-category", &labels, chosen, true, cx, move |ix, _, cx| {
                    let _ = this.update(cx, |page, cx| {
                        page.statuses[n].category = CATEGORIES[ix].0;
                        cx.notify();
                    });
                });
                let done = s.category == StatusCategory::Done;
                let is_default = self.default_done.as_ref() == Some(&s.id);
                let id = s.id.clone();
                let this = cx.entity().downgrade();
                let default = choice("setup-default", &["Closed issues go here"], is_default.then_some(0), done, cx, move |_, _, cx| {
                    let id = id.clone();
                    let _ = this.update(cx, |page, cx| {
                        page.default_done = Some(id);
                        cx.notify();
                    });
                });
                row(s.name.clone(), div().flex().flex_row().gap(px(12.0)).child(category).when(done, |r| r.child(default)), cx)
            })
            .collect::<Vec<_>>();
        card(cx)
            .child(heading(format!("2. Review {} (#{})", c.project.title, c.project.number), cx))
            .children(rows)
            .child(heading("Status categories", cx))
            .child(note("Each Status option's category decides the views. Closing an issue on GitHub moves it to the default done status (D7).", cx))
            .children(statuses)
    }
}

impl TextFieldHost for SetupPage {
    fn text_field(&mut self) -> Option<&mut TextField> {
        Some(self.form.active_field())
    }

    fn text_field_changed(&mut self, cx: &mut Context<Self>) {
        cx.notify();
    }
}

impl Render for SetupPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let admin = Session::get(cx).me.as_ref().is_some_and(|m| m.server_admin);
        let page = div()
            .id("setup")
            .size_full()
            .overflow_y_scroll()
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(16.0))
            .text_size(px(TEXT));
        if !admin {
            return page.child(note("Only server admins can set up workspaces.", cx));
        }
        let owner = self.input(OWNER, window, cx);
        let number = self.input(NUMBER, window, cx);
        let review = self.candidate.clone().map(|c| self.review(&c, cx));
        let name = self.input(NAME, window, cx);
        let slug = self.input(SLUG, window, cx);
        let found = self.candidate.is_some();
        page.track_focus(&self.form.focus)
            .on_key_down(cx.listener(Self::on_key))
            .child(
                card(cx)
                    .child(heading("1. Find the Project", cx))
                    .child(note("An organization's GitHub Project (v2), with the Circular GitHub App installed on the organization.", cx))
                    .child(row("Organization", owner, cx))
                    .child(row("Project number", number, cx))
                    .child(
                        div().flex().pt(px(4.0)).child(
                            button("find", if found { "Look up again" } else { "Look up" }, !found, !self.busy, cx)
                                .on_click(cx.listener(|page, _, _, cx| page.find(cx))),
                        ),
                    )
                    .when_some(self.error.clone(), |col, e| {
                        col.child(
                            div()
                                .text_color(theme.state_color(StateTone::Failure))
                                .child(SharedString::from(e)),
                        )
                    }),
            )
            .children(review)
            .when(found, |col| {
                col.child(
                    card(cx)
                        .child(heading("3. Name it", cx))
                        .child(row("Name", name, cx))
                        .child(row("URL name", slug, cx))
                        .child(note("Left empty, the URL name comes from the name.", cx))
                        .child(
                            div().flex().pt(px(4.0)).child(
                                button("create-workspace", "Create the workspace", true, !self.busy, cx)
                                    .on_click(cx.listener(|page, _, _, cx| page.create(cx))),
                            ),
                        ),
                )
            })
    }
}

impl SetupPage {
    /// Fills the lookup fields, for tests.
    pub fn set_project(&mut self, owner: &str, number: u64) {
        self.form.set(OWNER, owner);
        self.form.set(NUMBER, &number.to_string());
    }

    /// Looks up the Project the fields name, as the button does.
    pub fn look_up(&mut self, cx: &mut Context<Self>) {
        self.find(cx);
    }

    /// Creates the workspace, as the button does.
    pub fn submit(&mut self, cx: &mut Context<Self>) {
        self.create(cx);
    }

    pub fn candidate(&self) -> Option<&ProjectCandidate> {
        self.candidate.as_ref()
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
}
