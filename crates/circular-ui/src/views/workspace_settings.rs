//! Workspace settings (`/{slug}/settings`, plan 07 §9.2). Members see them read-only.

use std::collections::BTreeSet;

use circular_types::api::{FieldRole, Invite, ProjectField, SetTeams, UpdateWorkspace};
use circular_types::write::{CreateFields, Workflow};
use circular_types::{
    EstimateScale, MemberSources, OptionId, Priority, PriorityField, RepoId, Role, Slug, StatusCategory,
    StatusOption, UserId, Workspace,
};
use gpui::{
    App, Context, Entity, IntoElement, KeyDownEvent, Render, SharedString, Task, Window, div,
    prelude::*, px,
};
use metor_gpui::{StateTone, TextField, TextFieldHost, Toasts, theme};

use crate::views::common::TEXT;
use crate::app::{History, navigate_with, refresh_me};
use crate::route::{Route, SettingsTab};
use crate::session::Session;
use crate::views::form::{Form, button, card, choice, heading, note, row};
use crate::workspace::WorkspaceState;

const NAME: usize = 0;
const SLUG: usize = 1;
const MEMBERS_TEAM: usize = 2;
const ADMINS_TEAM: usize = 3;
const INVITE: usize = 4;
const CLOSED_DAYS: usize = 5;
const AI_REVIEWERS: usize = 6;

const SCALES: [(EstimateScale, &str); 4] = [
    (EstimateScale::Exponential, "Exponential"),
    (EstimateScale::Fibonacci, "Fibonacci"),
    (EstimateScale::Linear, "Linear"),
    (EstimateScale::TShirt, "T-shirt"),
];

const CATEGORIES: [(StatusCategory, &str); 5] = [
    (StatusCategory::Backlog, "Backlog"),
    (StatusCategory::Unstarted, "Unstarted"),
    (StatusCategory::Started, "Started"),
    (StatusCategory::Done, "Done"),
    (StatusCategory::Canceled, "Canceled"),
];

/// The edits not yet saved, filled from the workspace when it loads.
struct Draft {
    estimate_scale: EstimateScale,
    auto_add: BTreeSet<RepoId>,
    statuses: Vec<StatusOption>,
    default_done: Option<OptionId>,
    /// Documents (plan 14): whether they're on, and which repos hold them. Folders are pinned
    /// from the Docs section.
    docs: circular_types::DocsConfig,
    /// Pull-request review (plan 16 §2.5): whether it is on and which repos it covers. The
    /// closed days and AI reviewers are read from their fields on save.
    reviews: circular_types::pull::ReviewConfig,
}

impl Draft {
    fn of(w: &Workspace) -> Self {
        Self {
            estimate_scale: w.estimate_scale,
            auto_add: w.auto_add_repos.iter().cloned().collect(),
            statuses: w.statuses.clone(),
            default_done: w.default_done.clone(),
            docs: w.docs.clone().unwrap_or_default(),
            reviews: w.reviews.clone().unwrap_or_default(),
        }
    }
}

/// The AI reviewer logins typed into their field: split on commas and spaces, without `@` or
/// GitHub's `[bot]` suffix, each once.
fn ai_logins(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for login in text.split([',', ' ', '\n']).map(|l| l.trim().trim_start_matches('@')) {
        let login = login.strip_suffix("[bot]").unwrap_or(login);
        if !login.is_empty() && !out.iter().any(|l| l.eq_ignore_ascii_case(login)) {
            out.push(login.to_owned());
        }
    }
    out
}

/// The workspace settings page.
pub struct WorkspaceSettingsPage {
    workspace: Entity<WorkspaceState>,
    slug: Slug,
    tab: SettingsTab,
    form: Form,
    draft: Option<Draft>,
    invite_role: Role,
    workflows: Option<Result<Vec<Workflow>, String>>,
    /// The Project's fields, read live on the Fields tab, for the priority levels.
    project_fields: Option<Result<Vec<ProjectField>, String>>,
    /// Which Priority option is which level, being edited. Filled from the mapping, or from
    /// the option names when the mapping has none.
    levels: Option<std::collections::BTreeMap<Priority, OptionId>>,
    busy: bool,
    error: Option<String>,
    _load: Option<Task<()>>,
}

impl WorkspaceSettingsPage {
    pub fn new(workspace: Entity<WorkspaceState>, slug: Slug, tab: SettingsTab, cx: &mut Context<Self>) -> Self {
        let form = Form::new(
            &["Workspace name", "url-name", "members team slug", "admins team slug", "GitHub login", "days", "coderabbitai, my-review-bot"],
            cx,
        );
        cx.observe(&workspace, |page, _, cx| {
            page.fill(cx);
            cx.notify();
        })
        .detach();
        let mut page = Self {
            workspace,
            slug,
            tab,
            form,
            draft: None,
            invite_role: Role::Member,
            workflows: None,
            project_fields: None,
            levels: None,
            busy: false,
            error: None,
            _load: None,
        };
        page.fill(cx);
        page.set_tab(tab, cx);
        page
    }

    pub fn slug(&self) -> &Slug {
        &self.slug
    }

    /// Renames the workspace, as typing a name and pressing Save does.
    pub fn rename(&mut self, name: &str, cx: &mut Context<Self>) {
        self.form.set(NAME, name);
        self.save_general(cx);
    }

    /// The last request's failure, shown on the page.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Follows the route to another tab.
    pub fn set_tab(&mut self, tab: SettingsTab, cx: &mut Context<Self>) {
        self.tab = tab;
        self.error = None;
        if tab == SettingsTab::Fields && self.workflows.is_none() {
            let (client, ws) = {
                let w = self.workspace.read(cx);
                (w.client.clone(), w.id.clone())
            };
            self._load = Some(cx.spawn(async move |page, cx| {
                let result = client.workflows(&ws).await;
                let fields = client.project_fields(&ws).await;
                let _ = page.update(cx, |page, cx| {
                    page.workflows = Some(result.map_err(|e| e.to_string()));
                    page.project_fields = Some(fields.map_err(|e| e.to_string()));
                    page.fill_levels(cx);
                    cx.notify();
                });
            }));
        }
        cx.notify();
    }

    /// Fills the form and the draft from the workspace, once it has loaded.
    fn fill(&mut self, cx: &mut Context<Self>) {
        if self.draft.is_some() {
            return;
        }
        let Some(w) = self.workspace.read(cx).replica.workspace.clone() else {
            return;
        };
        self.form.set(NAME, &w.spec.name);
        self.form.set(SLUG, w.spec.slug.as_ref());
        let team = |t: &Option<circular_types::TeamRef>| t.as_ref().map(|t| t.slug.clone()).unwrap_or_default();
        self.form.set(MEMBERS_TEAM, &team(&w.spec.access.members_team));
        self.form.set(ADMINS_TEAM, &team(&w.spec.access.admins_team));
        let reviews = w.spec.reviews.clone().unwrap_or_default();
        self.form.set(CLOSED_DAYS, &reviews.closed_days.to_string());
        self.form.set(AI_REVIEWERS, &reviews.ai_reviewers.join(", "));
        self.draft = Some(Draft::of(&w.spec));
    }

    fn is_admin(&self, cx: &App) -> bool {
        let session = Session::get(cx);
        let Some(me) = &session.me else {
            return false;
        };
        let id = &self.workspace.read(cx).id;
        me.server_admin || me.workspaces.iter().any(|w| &w.id == id && w.role == Role::Admin)
    }

    /// Runs a request, showing its failure on the page and a toast on success.
    fn request<T: 'static>(
        &mut self,
        done: &'static str,
        cx: &mut Context<Self>,
        run: impl AsyncFnOnce(circular_client::Client, circular_types::WorkspaceId) -> Result<T, circular_client::Error> + 'static,
        then: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        let (client, ws) = {
            let w = self.workspace.read(cx);
            (w.client.clone(), w.id.clone())
        };
        cx.spawn(async move |page, cx| {
            let result = run(client, ws).await;
            if let Err(e) = &result
                && cx.update(|cx| Session::expire(e, cx))
            {
                return;
            }
            let _ = page.update(cx, |page, cx| {
                page.busy = false;
                match result {
                    Ok(v) => {
                        Toasts::push(StateTone::Success, done, cx);
                        then(page, v, cx);
                    }
                    Err(e) => page.error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn save_general(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = &self.draft else {
            return;
        };
        let Some(current) = self.workspace.read(cx).replica.workspace.clone() else {
            return;
        };
        let name = self.form.text(NAME).trim().to_owned();
        let slug_text = self.form.text(SLUG).trim().to_owned();
        let slug = if slug_text == current.spec.slug.as_ref() {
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
        let mut reviews = draft.reviews.clone();
        match self.form.text(CLOSED_DAYS).trim().parse::<u32>() {
            Ok(days) => reviews.closed_days = days,
            Err(_) => {
                self.error = Some("closed pull requests stay for a whole number of days".to_owned());
                cx.notify();
                return;
            }
        }
        reviews.ai_reviewers = ai_logins(self.form.text(AI_REVIEWERS));
        let update = UpdateWorkspace {
            name: (name != current.spec.name && !name.is_empty()).then_some(name),
            slug: slug.clone(),
            estimate_scale: Some(draft.estimate_scale),
            auto_add_repos: Some(draft.auto_add.iter().cloned().collect()),
            docs: (current.spec.docs.clone().unwrap_or_default() != draft.docs).then(|| draft.docs.clone()),
            reviews: (current.spec.reviews.clone().unwrap_or_default() != reviews).then_some(reviews),
            ..Default::default()
        };
        self.request(
            "Saved",
            cx,
            async move |client, ws| client.update_workspace(&ws, &update).await,
            move |page, _, cx| {
                // The name and slug live in `/me` too, and a new slug changes every URL.
                refresh_me(cx);
                if let Some(slug) = slug {
                    page.slug = slug.clone();
                    navigate_with(
                        Route::WorkspaceSettings {
                            ws: slug,
                            tab: SettingsTab::General,
                        },
                        History::Replace,
                        cx,
                    );
                }
            },
        );
    }

    fn save_statuses(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = &self.draft else {
            return;
        };
        let update = UpdateWorkspace {
            statuses: Some(draft.statuses.clone()),
            default_done: Some(draft.default_done.clone()),
            ..Default::default()
        };
        self.request(
            "Saved the statuses",
            cx,
            async move |client, ws| client.update_workspace(&ws, &update).await,
            |_, _, _| {},
        );
    }

    fn save_teams(&mut self, cx: &mut Context<Self>) {
        let team = |s: &str| {
            let s = s.trim();
            (!s.is_empty()).then(|| s.to_owned())
        };
        let teams = SetTeams {
            members_team: team(self.form.text(MEMBERS_TEAM)),
            admins_team: team(self.form.text(ADMINS_TEAM)),
        };
        self.request(
            "Saved the teams",
            cx,
            async move |client, ws| client.set_teams(&ws, &teams).await,
            |_, _, _| {},
        );
    }

    fn invite(&mut self, cx: &mut Context<Self>) {
        let login = self.form.text(INVITE).trim().trim_start_matches('@').to_owned();
        if login.is_empty() {
            return;
        }
        let invite = Invite {
            login,
            role: self.invite_role,
        };
        self.request(
            "Invited",
            cx,
            async move |client, ws| client.invite(&ws, &invite).await,
            |page, _, _| page.form.set(INVITE, ""),
        );
    }

    fn uninvite(&mut self, user: UserId, cx: &mut Context<Self>) {
        self.request(
            "Removed the invite",
            cx,
            async move |client, ws| client.uninvite(&ws, &user).await,
            |_, _, _| {},
        );
    }

    /// The mapped Priority field as the Project has it, with its options' names.
    fn priority_field(&self, cx: &App) -> Option<ProjectField> {
        let mapped = self.workspace.read(cx).replica.workspace.as_ref()?.spec.mapping.priority.clone()?;
        let Some(Ok(fields)) = &self.project_fields else {
            return None;
        };
        fields.iter().find(|f| f.id == mapped.field).cloned()
    }

    /// Starts the level editor from the mapping, or, when it maps no option, from what the
    /// option names suggest.
    fn fill_levels(&mut self, cx: &mut Context<Self>) {
        let Some(field) = self.priority_field(cx) else {
            return;
        };
        let mapped = self
            .workspace
            .read(cx)
            .replica
            .workspace
            .as_ref()
            .and_then(|w| w.spec.mapping.priority.as_ref())
            .map(|p| p.options.clone())
            .unwrap_or_default();
        self.levels = Some(if mapped.is_empty() {
            PriorityField::detect(field.options.iter().map(|o| (&o.id, o.name.as_str())))
        } else {
            mapped
        });
    }

    fn save_levels(&mut self, cx: &mut Context<Self>) {
        let (Some(levels), Some(w)) = (self.levels.clone(), self.workspace.read(cx).replica.workspace.clone()) else {
            return;
        };
        let mut mapping = w.spec.mapping.clone();
        let Some(priority) = &mut mapping.priority else {
            return;
        };
        priority.options = levels;
        let update = UpdateWorkspace { mapping: Some(mapping), ..Default::default() };
        self.request(
            "Saved the priority levels",
            cx,
            async move |client, ws| client.update_workspace(&ws, &update).await,
            |_, _, _| {},
        );
    }

    /// Which Priority option is which level: one row per level, choosing among the options.
    fn levels(&self, admin: bool, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let field = self.priority_field(cx)?;
        let levels = self.levels.as_ref()?;
        let names: Vec<String> =
            std::iter::once("None".to_string()).chain(field.options.iter().map(|o| o.name.clone())).collect();
        let labels: Vec<&str> = names.iter().map(String::as_str).collect();
        let rows = Priority::ALL.map(|level| {
            let chosen = levels.get(&level).and_then(|o| field.options.iter().position(|f| &f.id == o)).map_or(0, |i| i + 1);
            let this = cx.entity().downgrade();
            let options: Vec<OptionId> = field.options.iter().map(|o| o.id.clone()).collect();
            let pick = choice("priority-level", &labels, Some(chosen), admin, cx, move |ix, _, cx| {
                let option = ix.checked_sub(1).and_then(|i| options.get(i)).cloned();
                let _ = this.update(cx, |page, cx| {
                    if let Some(levels) = &mut page.levels {
                        // An option is one level: choosing it here takes it from another.
                        if let Some(o) = &option {
                            levels.retain(|_, v| v != o);
                        }
                        match option {
                            Some(o) => levels.insert(level, o),
                            None => levels.remove(&level),
                        };
                    }
                    cx.notify();
                });
            });
            row(format!("{level:?}"), pick, cx).into_any_element()
        });
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(heading("Priority levels", cx))
                .child(note("Which of the Project's Priority options is each of Circular's levels (D36).", cx))
                .children(rows)
                .when(admin, |col| {
                    col.child(
                        div().mt(px(8.0)).child(
                            button("save-levels", "Save", true, !self.busy, cx)
                                .on_click(cx.listener(|page, _, _, cx| page.save_levels(cx))),
                        ),
                    )
                }),
        )
    }

    fn create_fields(&mut self, roles: Vec<FieldRole>, cx: &mut Context<Self>) {
        let create = CreateFields { roles };
        self.request(
            "Creating the fields on GitHub…",
            cx,
            async move |client, ws| client.create_fields(&ws, &create).await,
            |_, _, _| {},
        );
    }

    fn on_key(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        crate::views::common::hold_key(event, cx);
        if event.keystroke.key == "escape" {
            return;
        }
        if self.form.key(event, cx) {
            cx.notify();
        }
    }

    fn input(&self, ix: usize, editable: bool, window: &Window, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        self.form
            .input(ix, editable, window, cx, move |page: &mut Self, window, cx| page.form.activate(ix, window, cx))
    }

    fn general(&self, admin: bool, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let Some(draft) = &self.draft else {
            return div();
        };
        let replica = &self.workspace.read(cx).replica;
        let mut repos: Vec<(RepoId, String)> = replica
            .repos
            .values()
            .filter(|r| !r.spec.archived)
            .map(|r| (r.id.clone(), format!("{}/{}", r.spec.owner, r.spec.name)))
            .collect();
        repos.sort_by(|a, b| a.1.cmp(&b.1));
        let doc_repos = repos.clone();
        let review_repos = repos.clone();
        let chosen = SCALES.iter().position(|(s, _)| *s == draft.estimate_scale);
        let labels: Vec<&str> = SCALES.iter().map(|(_, l)| *l).collect();
        let this = cx.entity().downgrade();
        let scale = choice("scale", &labels, chosen, admin, cx, move |ix, _, cx| {
            let _ = this.update(cx, |page, cx| {
                if let Some(d) = &mut page.draft {
                    d.estimate_scale = SCALES[ix].0;
                }
                cx.notify();
            });
        });
        let auto_add = repos.into_iter().map(|(id, name)| {
            let on = draft.auto_add.contains(&id);
            let this = cx.entity().downgrade();
            choice("auto-add", &[&name], on.then_some(0), admin, cx, move |_, _, cx| {
                let id = id.clone();
                let _ = this.update(cx, |page, cx| {
                    if let Some(d) = &mut page.draft
                        && !d.auto_add.remove(&id)
                    {
                        d.auto_add.insert(id);
                    }
                    cx.notify();
                });
            })
            .into_any_element()
        })
        .collect::<Vec<_>>();
        let this = cx.entity().downgrade();
        let docs_on = choice("docs-on", &["Off", "On"], Some(usize::from(draft.docs.enabled)), admin, cx, move |ix, _, cx| {
            let _ = this.update(cx, |page, cx| {
                if let Some(d) = &mut page.draft {
                    d.docs.enabled = ix == 1;
                }
                cx.notify();
            });
        });
        let docs_repos = draft.docs.enabled.then(|| {
            doc_repos.into_iter().map(|(id, name)| {
                let on = draft.docs.repos.contains_key(&id);
                let this = cx.entity().downgrade();
                choice("docs-repo", &[&name], on.then_some(0), admin, cx, move |_, _, cx| {
                    let id = id.clone();
                    let _ = this.update(cx, |page, cx| {
                        if let Some(d) = &mut page.draft
                            && d.docs.repos.remove(&id).is_none()
                        {
                            d.docs.repos.insert(id, Vec::new());
                        }
                        cx.notify();
                    });
                })
                .into_any_element()
            })
            .collect::<Vec<_>>()
        });
        let this = cx.entity().downgrade();
        let reviews_on = choice("reviews-on", &["Off", "On"], Some(usize::from(draft.reviews.enabled)), admin, cx, move |ix, _, cx| {
            let _ = this.update(cx, |page, cx| {
                if let Some(d) = &mut page.draft {
                    d.reviews.enabled = ix == 1;
                }
                cx.notify();
            });
        });
        let review_repos = draft.reviews.enabled.then(|| {
            review_repos
                .into_iter()
                .map(|(id, name)| {
                    let on = draft.reviews.repos.contains(&id);
                    let this = cx.entity().downgrade();
                    choice("review-repo", &[&name], on.then_some(0), admin, cx, move |_, _, cx| {
                        let id = id.clone();
                        let _ = this.update(cx, |page, cx| {
                            if let Some(d) = &mut page.draft {
                                match d.reviews.repos.iter().position(|r| *r == id) {
                                    Some(at) => {
                                        d.reviews.repos.remove(at);
                                    }
                                    None => d.reviews.repos.push(id),
                                }
                            }
                            cx.notify();
                        });
                    })
                    .into_any_element()
                })
                .collect::<Vec<_>>()
        });
        let reviews_shown = draft.reviews.enabled;
        let (closed, ai) = (self.input(CLOSED_DAYS, admin, window, cx), self.input(AI_REVIEWERS, admin, window, cx));
        let (name, slug) = (self.input(NAME, admin, window, cx), self.input(SLUG, admin, window, cx));
        div()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .child(
                card(cx)
                    .child(heading("Workspace", cx))
                    .child(row("Name", name, cx))
                    .child(row("URL name", slug, cx))
                    .child(note("Changing the URL name keeps the old one working as a redirect.", cx))
                    .child(row("Estimate scale", scale, cx)),
            )
            .child(
                card(cx)
                    .child(heading("Auto-add repositories", cx))
                    .child(note("New issues in these repositories are added to the Project automatically.", cx))
                    .child(div().flex().flex_row().flex_wrap().gap(px(6.0)).children(auto_add)),
            )
            .child(
                card(cx)
                    .child(heading("Documents", cx))
                    .child(note("Markdown files in these repositories open as documents. Saving commits to a draft pull request; merging stays on GitHub.", cx))
                    .child(row("Documents", docs_on, cx))
                    .when_some(docs_repos, |col, repos| {
                        col.child(note("Pin folders from Docs, with a folder's menu. Turning documents on pins each repository's docs folder.", cx))
                            .child(div().flex().flex_row().flex_wrap().gap(px(6.0)).children(repos))
                    }),
            )
            .child(
                card(cx)
                    .child(heading("Pull-request review", cx))
                    .child(note("Pull requests in these repositories sync into the Pull requests view, as do those that close the workspace's issues.", cx))
                    .child(row("Review", reviews_on, cx))
                    .when_some(review_repos, |col, repos| col.child(div().flex().flex_row().flex_wrap().gap(px(6.0)).children(repos)))
                    .when(reviews_shown, |col| {
                        col.child(row("Closed for", div().flex().flex_row().items_center().gap(px(8.0)).child(closed).child("days"), cx))
                            .child(note("Closed and merged pull requests stay this long after they end.", cx))
                            .child(row("AI reviewers", ai, cx))
                            .child(note("Logins whose reviews fold like AI reviewers', beside the known ones (Copilot, CodeRabbit, Gemini and others).", cx))
                    }),
            )
            .when(admin, |col| {
                col.child(
                    div().flex().child(
                        button("save-general", "Save", true, !self.busy, cx)
                            .on_click(cx.listener(|page, _, _, cx| page.save_general(cx))),
                    ),
                )
            })
    }

    fn members(&self, admin: bool, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let theme = theme(cx);
        let replica = &self.workspace.read(cx).replica;
        let mut members: Vec<(UserId, String, Role, MemberSources)> = replica
            .members
            .values()
            .map(|m| {
                let login = replica.users.get(&m.spec.user).map_or("?".into(), |u| u.spec.login.clone());
                (m.spec.user.clone(), login, m.spec.role, m.spec.sources)
            })
            .collect();
        members.sort_by_key(|m| m.1.to_lowercase());
        let rows = members.into_iter().enumerate().map(|(n, (user, login, role, sources))| {
            let mut from = Vec::new();
            if sources.admins_team {
                from.push("admins team");
            }
            if sources.members_team {
                from.push("members team");
            }
            if sources.invited.is_some() {
                from.push("invited");
            }
            let role = match role {
                Role::Admin => "Admin",
                Role::Member => "Member",
            };
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(12.0))
                .min_h(px(28.0))
                .child(div().w(px(180.0)).text_color(theme.text_primary).child(login))
                .child(div().w(px(80.0)).child(role))
                .child(div().w(px(220.0)).text_color(theme.text_tertiary).child(from.join(", ")))
                .when(admin && sources.invited.is_some(), |r| {
                    r.child(
                        button(("uninvite", n), "Remove invite", false, !self.busy, cx)
                            .on_click(cx.listener(move |page, _, _, cx| page.uninvite(user.clone(), cx))),
                    )
                })
        });
        let rows = rows.collect::<Vec<_>>();
        let members_team = self.input(MEMBERS_TEAM, admin, window, cx);
        let admins_team = self.input(ADMINS_TEAM, admin, window, cx);
        let login = self.input(INVITE, admin, window, cx);
        let roles = choice(
            "invite-role",
            &["Member", "Admin"],
            Some(usize::from(self.invite_role == Role::Admin)),
            admin,
            cx,
            {
                let this = cx.entity().downgrade();
                move |ix, _, cx| {
                    let _ = this.update(cx, |page, cx| {
                        page.invite_role = if ix == 1 { Role::Admin } else { Role::Member };
                        cx.notify();
                    });
                }
            },
        );
        div()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .child(note(
                "Members see every issue in the Project, issues in private repositories included (D29).",
                cx,
            ))
            .child(
                card(cx)
                    .child(heading("Teams", cx))
                    .child(row("Members team", members_team, cx))
                    .child(row("Admins team", admins_team, cx))
                    .when(admin, |col| {
                        col.child(
                            div().flex().child(
                                button("save-teams", "Save teams", true, !self.busy, cx)
                                    .on_click(cx.listener(|page, _, _, cx| page.save_teams(cx))),
                            ),
                        )
                    }),
            )
            .when(admin, |col| {
                col.child(
                    card(cx)
                        .child(heading("Invite", cx))
                        .child(row("GitHub login", login, cx))
                        .child(row("Role", roles, cx))
                        .child(
                            div().flex().child(
                                button("invite", "Invite", true, !self.busy, cx)
                                    .on_click(cx.listener(|page, _, _, cx| page.invite(cx))),
                            ),
                        ),
                )
            })
            .child(card(cx).child(heading("Members", cx)).children(rows))
    }

    fn statuses(&self, admin: bool, cx: &mut Context<Self>) -> gpui::Div {
        let Some(draft) = &self.draft else {
            return div();
        };
        let labels: Vec<&str> = CATEGORIES.iter().map(|(_, l)| *l).collect();
        let rows = draft.statuses.iter().enumerate().map(|(n, s)| {
            let chosen = CATEGORIES.iter().position(|(c, _)| *c == s.category);
            let this = cx.entity().downgrade();
            let category = choice("category", &labels, chosen, admin, cx, move |ix, _, cx| {
                let _ = this.update(cx, |page, cx| {
                    if let Some(d) = &mut page.draft {
                        d.statuses[n].category = CATEGORIES[ix].0;
                    }
                    cx.notify();
                });
            });
            let is_default = draft.default_done.as_ref() == Some(&s.id);
            let done = s.category == StatusCategory::Done;
            let id = s.id.clone();
            let this = cx.entity().downgrade();
            let default = choice("default-done", &["Closed issues go here"], is_default.then_some(0), admin && done, cx, move |_, _, cx| {
                let id = id.clone();
                let _ = this.update(cx, |page, cx| {
                    if let Some(d) = &mut page.draft {
                        d.default_done = Some(id);
                    }
                    cx.notify();
                });
            });
            row(s.name.clone(), div().flex().flex_row().gap(px(12.0)).child(category).when(done, |r| r.child(default)), cx)
                .into_any_element()
        })
        .collect::<Vec<_>>();
        div()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .child(
                card(cx)
                    .child(heading("Status categories", cx))
                    .child(note(
                        "Each Status option's category decides the views and the icons. Closing an issue on GitHub moves it to the default done status (D7).",
                        cx,
                    ))
                    .children(rows)
                    .when(admin, |col| {
                        col.child(
                            div().flex().pt(px(4.0)).child(
                                button("save-statuses", "Save", true, !self.busy, cx)
                                    .on_click(cx.listener(|page, _, _, cx| page.save_statuses(cx))),
                            ),
                        )
                    }),
            )
    }

    fn fields(&self, admin: bool, cx: &mut Context<Self>) -> gpui::Div {
        let theme = theme(cx);
        let Some(w) = self.workspace.read(cx).replica.workspace.clone() else {
            return div();
        };
        let m = &w.spec.mapping;
        let roles = [
            (FieldRole::Status, "Status", m.status.is_some()),
            (FieldRole::Priority, "Priority", m.priority.is_some()),
            (FieldRole::Estimate, "Estimate", m.estimate.is_some()),
            (FieldRole::Start, "Start date", m.start.is_some()),
            (FieldRole::Target, "Target date", m.target.is_some()),
            (FieldRole::Cycle, "Cycle", m.cycle.is_some()),
        ];
        let missing: Vec<FieldRole> = roles.iter().filter(|r| !r.2).map(|r| r.0).collect();
        let levels = self.levels(admin, cx);
        let rows = roles.iter().map(|(_, label, mapped)| {
            row(
                *label,
                div()
                    .text_color(if *mapped { theme.text_primary } else { theme.text_tertiary })
                    .child(if *mapped { "Mapped to a Project field" } else { "Not mapped" }),
                cx,
            )
        });
        let workflows: gpui::AnyElement = match &self.workflows {
            None => note("Loading…", cx).into_any_element(),
            Some(Err(e)) => note(format!("Couldn't read the Project's workflows: {e}"), cx).into_any_element(),
            Some(Ok(list)) => {
                let enabled: Vec<&Workflow> = list.iter().filter(|w| w.enabled).collect();
                let mut col = div().flex().flex_col().gap(px(4.0));
                if !enabled.is_empty() {
                    col = col.child(
                        div()
                            .text_color(theme.state_color(StateTone::Queued))
                            .child("These GitHub workflows are on, and can change an item's Status after Circular does (D43):"),
                    );
                }
                for w in list {
                    col = col.child(row(
                        w.name.clone(),
                        div().text_color(theme.text_tertiary).child(if w.enabled { "On" } else { "Off" }),
                        cx,
                    ));
                }
                col.into_any_element()
            }
        };
        div()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .child(
                card(cx)
                    .child(heading("Project fields", cx))
                    .child(note("Which Project fields hold Circular's properties (D30).", cx))
                    .children(rows)
                    .when(admin && !missing.is_empty(), |col| {
                        col.child(
                            div().flex().pt(px(4.0)).child(
                                button("create-fields", "Create the missing fields on GitHub", true, !self.busy, cx)
                                    .on_click(cx.listener(move |page, _, _, cx| page.create_fields(missing.clone(), cx))),
                            ),
                        )
                    }),
            )
            .when_some(levels, |col, levels| col.child(card(cx).child(levels)))
            .child(card(cx).child(heading("GitHub workflows", cx)).child(workflows))
    }
}

impl TextFieldHost for WorkspaceSettingsPage {
    fn text_field(&mut self) -> Option<&mut TextField> {
        Some(self.form.active_field())
    }

    fn text_field_changed(&mut self, cx: &mut Context<Self>) {
        cx.notify();
    }
}

impl Render for WorkspaceSettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let admin = self.is_admin(cx);
        let body = match self.tab {
            SettingsTab::General => self.general(admin, window, cx),
            SettingsTab::Members => self.members(admin, window, cx),
            SettingsTab::Statuses => self.statuses(admin, cx),
            SettingsTab::Fields => self.fields(admin, cx),
        };
        let loading = self.draft.is_none();
        div()
            .id("workspace-settings")
            .size_full()
            .overflow_y_scroll()
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(12.0))
            .text_size(px(TEXT))
            .track_focus(&self.form.focus)
            .on_key_down(cx.listener(Self::on_key))
            .when(!admin, |col| col.child(note("Only admins can change these.", cx)))
            .when_some(self.error.clone(), |col, e| {
                col.child(
                    div()
                        .mb(px(8.0))
                        .text_color(theme.state_color(StateTone::Failure))
                        .child(SharedString::from(e)),
                )
            })
            .when(loading, |col| col.child(note("Loading…", cx)))
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::ai_logins;

    #[test]
    fn ai_reviewer_logins_split_and_lose_bot_suffixes() {
        assert_eq!(ai_logins("coderabbitai, @my-bot[bot]\nmy-bot  other"), ["coderabbitai", "my-bot", "other"]);
        assert!(ai_logins(" , ").is_empty());
    }
}
