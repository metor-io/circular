//! The property pickers the list, the issue view and the create modal share (§5.6, §6, §8).
//!
//! A picker shows choices for one [`Field`], checked where every target already has them, and
//! turns a pick into an [`IssuePatch`]. Who receives the patch is the opener's business: the
//! list writes it to the selection, the create modal keeps it in its draft.

use chrono::NaiveDate;
use circular_client::{Pending, Replica};
use circular_types::{
    IssueId, IssuePatch, IterationId, LabelId, OptionId, Priority, RepoId, SetEdit,
    StatusCategory, UserId,
};
use gpui::{AppContext, Context, Entity, EntityId, Focusable, Pixels, Point, Window};
use metor_gpui::{Avatar, DatePicker, DatePickerEvent, Leading};

use crate::layout::{ordered_statuses, priority_label};
use crate::views::common::{from_jiff, hex_color, option_color, to_jiff};
use crate::views::menu::{self, Choice, Kind, Overlay, Pick};
use crate::workspace::WorkspaceState;

/// A property a picker edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Status,
    Priority,
    Assignees,
    Labels,
    Estimate,
    Cycle,
    Target,
    Start,
}

impl Field {
    /// The properties in the order a properties block lists them.
    pub const ALL: [Field; 8] = [
        Self::Status,
        Self::Priority,
        Self::Assignees,
        Self::Labels,
        Self::Estimate,
        Self::Cycle,
        Self::Start,
        Self::Target,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Status => "Status",
            Self::Priority => "Priority",
            Self::Assignees => "Assignees",
            Self::Labels => "Labels",
            Self::Estimate => "Estimate",
            Self::Cycle => "Cycle",
            Self::Start => "Start date",
            Self::Target => "Target date",
        }
    }

    fn placeholder(self) -> &'static str {
        match self {
            Self::Status => "Change status…",
            Self::Priority => "Set priority…",
            Self::Assignees => "Assign to…",
            Self::Labels => "Change labels…",
            Self::Estimate => "Set estimate…",
            Self::Cycle => "Set cycle…",
            Self::Start | Self::Target => "",
        }
    }

    /// Whether the picker toggles several choices instead of picking one.
    pub fn multiple(self) -> bool {
        matches!(self, Self::Assignees | Self::Labels)
    }

    pub fn is_date(self) -> bool {
        matches!(self, Self::Start | Self::Target)
    }
}

/// The properties of one issue, or of a draft, as the pickers see them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Values {
    pub repo: Option<RepoId>,
    pub status: Option<OptionId>,
    pub priority: Option<Priority>,
    pub assignees: Vec<UserId>,
    pub labels: Vec<LabelId>,
    pub estimate: Option<f64>,
    pub cycle: Option<IterationId>,
    pub start: Option<NaiveDate>,
    pub target: Option<NaiveDate>,
}

impl Values {
    /// The values of `issue` as the user sees it, through the overlay.
    pub fn of(replica: &Replica, pending: &Pending, issue: &IssueId) -> Option<Self> {
        let v = pending.view(replica, issue)?;
        Some(Self {
            repo: Some(v.issue.repo),
            status: v.item.status,
            priority: v.item.priority,
            assignees: v.issue.assignees,
            labels: v.issue.labels,
            estimate: v.item.estimate,
            cycle: v.item.cycle,
            start: v.item.start,
            target: v.item.target,
        })
    }

    /// The values of each issue in `issues` that the replica holds.
    pub fn of_all(replica: &Replica, pending: &Pending, issues: &[IssueId]) -> Vec<Self> {
        issues
            .iter()
            .filter_map(|i| Self::of(replica, pending, i))
            .collect()
    }

    /// Applies the properties `patch` sets; it ignores the rest.
    pub fn apply(&mut self, patch: &IssuePatch) {
        if let Some(s) = &patch.status {
            self.status.clone_from(s);
        }
        if let Some(p) = patch.priority {
            self.priority = p;
        }
        if let Some(a) = &patch.assignees {
            self.assignees = a.applied(&self.assignees);
        }
        if let Some(l) = &patch.labels {
            self.labels = l.applied(&self.labels);
        }
        if let Some(e) = patch.estimate {
            self.estimate = e;
        }
        if let Some(c) = &patch.cycle {
            self.cycle.clone_from(c);
        }
        if let Some(d) = patch.start {
            self.start = d;
        }
        if let Some(d) = patch.target {
            self.target = d;
        }
    }

    /// The patch that sets every property this draft holds, for `create_issue`.
    pub fn patch(&self) -> IssuePatch {
        let set = |v: &[UserId]| (!v.is_empty()).then(|| SetEdit::Set(v.to_vec()));
        IssuePatch {
            status: self.status.clone().map(Some),
            priority: self.priority.map(Some),
            assignees: set(&self.assignees),
            labels: (!self.labels.is_empty()).then(|| SetEdit::Set(self.labels.clone())),
            estimate: self.estimate.map(Some),
            cycle: self.cycle.clone().map(Some),
            start: self.start.map(Some),
            target: self.target.map(Some),
            ..Default::default()
        }
    }

    /// The date `field` holds, for a date field.
    pub fn date(&self, field: Field) -> Option<NaiveDate> {
        match field {
            Field::Start => self.start,
            _ => self.target,
        }
    }
}

/// Opens the picker for `field` and focuses it: the choices [`choices`] gives, as a menu, or
/// the date picker. A pick becomes a patch for `apply`, which runs on the owner; `close` runs with the overlay's id
/// when it is done.
pub fn open<T: 'static>(
    field: Field,
    (items, date): (Vec<Choice>, Option<NaiveDate>),
    at: Option<Point<Pixels>>,
    apply: impl Fn(&mut T, IssuePatch, &mut Context<T>) + 'static,
    close: fn(&mut T, EntityId, &mut Window, &mut Context<T>),
    window: &mut Window,
    cx: &mut Context<T>,
) -> Overlay {
    if field.is_date() {
        let value = date.map(to_jiff);
        let picker = cx.new(|cx| DatePicker::new(value, cx));
        let parent = window.focused(cx);
        cx.subscribe_in(&picker, window, move |this, picker, event: &DatePickerEvent, window, cx| {
            if let DatePickerEvent::Picked(date) = event {
                let date = date.map(from_jiff);
                let patch = match field {
                    Field::Start => IssuePatch {
                        start: Some(date),
                        ..Default::default()
                    },
                    _ => IssuePatch {
                        target: Some(date),
                        ..Default::default()
                    },
                };
                apply(this, patch, cx);
            }
            if let Some(parent) = &parent {
                parent.focus(window, cx);
            }
            close(this, picker.entity_id(), window, cx);
        })
        .detach();
        picker.read(cx).focus_handle(cx).focus(window, cx);
        return Overlay::Date(picker, at);
    }
    let kind = if field.multiple() { Kind::Several } else { Kind::One };
    let menu = menu::open(
        items,
        menu::Spec { kind, placeholder: field.placeholder(), at },
        move |this, pick, _, cx| {
            let patch = match pick {
                Pick::Chose(id) => patch_for(field, &id),
                Pick::Toggled(id, on) => toggle_patch(field, &id, on),
            };
            if let Some(patch) = patch {
                apply(this, patch, cx);
            }
        },
        close,
        window,
        cx,
    );
    Overlay::Menu(menu)
}

/// The choices for `field` over `values`: menu choices, or the date a date picker starts at.
pub fn choices(field: Field, replica: &Replica, values: &[Values]) -> (Vec<Choice>, Option<NaiveDate>) {
    let date = values.first().and_then(|v| v.date(field));
    let items = if field.is_date() { Vec::new() } else { picker_items(field, replica, values) };
    (items, date)
}

/// Opens `field` for `issues` with edits going to the workspace: one issue's edit, or a
/// bulk job for several.
pub fn open_for_issues<T: 'static>(
    field: Field,
    workspace: &Entity<WorkspaceState>,
    issues: Vec<IssueId>,
    at: Option<Point<Pixels>>,
    close: fn(&mut T, EntityId, &mut Window, &mut Context<T>),
    window: &mut Window,
    cx: &mut Context<T>,
) -> Option<Overlay> {
    let w = workspace.read(cx);
    let values = Values::of_all(&w.replica, &w.pending, &issues);
    if values.is_empty() {
        return None;
    }
    let choices = choices(field, &w.replica, &values);
    let workspace = workspace.clone();
    let apply = move |_: &mut T, patch: IssuePatch, cx: &mut Context<T>| {
        let issues = issues.clone();
        workspace.update(cx, |w, cx| w.edit_all(issues, patch, cx));
    };
    Some(open(field, choices, at, apply, close, window, cx))
}

/// The choices for `field`, checked where every one of `values` already has them.
pub fn picker_items(field: Field, replica: &Replica, values: &[Values]) -> Vec<Choice> {
    let all = |f: &dyn Fn(&Values) -> bool| !values.is_empty() && values.iter().all(f);
    let ws = replica.workspace.as_ref().map(|w| &w.spec);
    match field {
        Field::Status => ordered_statuses(replica)
            .into_iter()
            .map(|(id, category, name)| {
                let color = ws
                    .and_then(|w| w.statuses.iter().find(|s| s.id.as_ref() == id))
                    .map_or(gpui::rgb(0x8b949e).into(), |s| option_color(&s.color));
                let checked = all(&|v| v.status.as_ref().is_some_and(|s| s.as_ref() == id));
                Choice::new(id.clone(), name)
                    .leading(Leading::Swatch(color))
                    .hint(category_label(category))
                    .checked(checked)
            })
            .collect(),
        // Only the levels the Project's field has an option for: the server refuses the rest.
        Field::Priority => std::iter::once(None)
            .chain(
                Priority::ALL
                    .into_iter()
                    .filter(|p| ws.and_then(|w| w.mapping.priority.as_ref()).is_some_and(|f| f.options.contains_key(p)))
                    .map(Some),
            )
            .map(|p| {
                let id = p.map_or("none".to_string(), |p| priority_label(p).to_lowercase());
                let label = p.map_or("No priority", priority_label);
                Choice::new(id, label).checked(all(&|v| v.priority == p))
            })
            .collect(),
        Field::Assignees => {
            // Everyone the workspace knows: its members, and the authors and assignees of its
            // issues, which include you once you have signed in.
            let mut users: Vec<_> = replica.users.values().collect();
            users.sort_by(|a, b| a.spec.login.cmp(&b.spec.login));
            users.dedup_by(|a, b| a.id == b.id);
            users
                .into_iter()
                .map(|u| {
                    Choice::new(u.id.to_string(), u.spec.login.clone())
                        .leading(Leading::Avatar(
                            Avatar::new(u.spec.login.clone()).url(u.spec.avatar_url.clone()),
                        ))
                        .checked(all(&|v| v.assignees.contains(&u.id)))
                })
                .collect()
        }
        Field::Labels => {
            // Labels belong to a repo; the first target's repo's are offered.
            let repo = values.first().and_then(|v| v.repo.clone());
            let mut labels: Vec<_> = replica
                .labels
                .values()
                .filter(|l| Some(&l.spec.repo) == repo.as_ref())
                .collect();
            labels.sort_by_key(|l| l.spec.name.to_lowercase());
            labels
                .into_iter()
                .map(|l| {
                    Choice::new(l.id.to_string(), l.spec.name.clone())
                        .leading(Leading::Swatch(hex_color(&l.spec.color)))
                        .checked(all(&|v| v.labels.contains(&l.id)))
                })
                .collect()
        }
        Field::Estimate => {
            let scale = ws.map(|w| w.estimate_scale).unwrap_or_default();
            std::iter::once(Choice::new("none", "No estimate").checked(all(&|v| v.estimate.is_none())))
                .chain(scale.values().iter().map(|e| {
                    Choice::new(e.to_string(), scale.label(*e))
                        .checked(all(&|v| v.estimate == Some(*e)))
                }))
                .collect()
        }
        Field::Cycle => {
            let iterations = ws.map(|w| w.iterations.as_slice()).unwrap_or_default();
            std::iter::once(Choice::new("none", "No cycle").checked(all(&|v| v.cycle.is_none())))
                .chain(iterations.iter().rev().map(|it| {
                    Choice::new(it.id.to_string(), it.title.clone())
                        .hint(it.start.format("%b %-d").to_string())
                        .checked(all(&|v| v.cycle.as_ref() == Some(&it.id)))
                }))
                .collect()
        }
        Field::Target | Field::Start => Vec::new(),
    }
}

/// The label a status category goes by.
pub fn category_label(c: StatusCategory) -> &'static str {
    match c {
        StatusCategory::Backlog => "Backlog",
        StatusCategory::Unstarted => "Unstarted",
        StatusCategory::Started => "Started",
        StatusCategory::Done => "Done",
        StatusCategory::Canceled => "Canceled",
    }
}

/// The edit a single-choice pick makes.
pub fn patch_for(field: Field, id: &str) -> Option<IssuePatch> {
    let none = id == "none";
    Some(match field {
        Field::Status => IssuePatch {
            status: Some(Some(OptionId::from(id.to_owned()))),
            ..Default::default()
        },
        Field::Priority => IssuePatch {
            priority: Some(if none {
                None
            } else {
                Some(*Priority::ALL.iter().find(|p| priority_label(**p).to_lowercase() == id)?)
            }),
            ..Default::default()
        },
        Field::Estimate => IssuePatch {
            estimate: Some(if none { None } else { Some(id.parse().ok()?) }),
            ..Default::default()
        },
        Field::Cycle => IssuePatch {
            cycle: Some((!none).then(|| IterationId::from(id.to_owned()))),
            ..Default::default()
        },
        _ => return None,
    })
}

/// The edit checking or unchecking a multiple-choice item makes.
pub fn toggle_patch(field: Field, id: &str, checked: bool) -> Option<IssuePatch> {
    fn change<T>(v: T, checked: bool) -> SetEdit<T> {
        let (add, remove) = if checked {
            (vec![v], Vec::new())
        } else {
            (Vec::new(), vec![v])
        };
        SetEdit::Change { add, remove }
    }
    Some(match field {
        Field::Assignees => IssuePatch {
            assignees: Some(change(UserId::from(id.to_owned()), checked)),
            ..Default::default()
        },
        Field::Labels => IssuePatch {
            labels: Some(change(LabelId::from(id.to_owned()), checked)),
            ..Default::default()
        },
        _ => return None,
    })
}

/// A short text for a property's value, for a properties block.
pub fn value_text(field: Field, v: &Values, replica: &Replica) -> Option<String> {
    let ws = replica.workspace.as_ref().map(|w| &w.spec);
    match field {
        Field::Status => {
            let s = v.status.as_ref()?;
            Some(ws?.status(s)?.name.clone())
        }
        Field::Priority => v.priority.map(|p| priority_label(p).to_string()),
        Field::Assignees => (!v.assignees.is_empty()).then(|| {
            v.assignees
                .iter()
                .map(|u| replica.users.get(u).map_or("?", |u| u.spec.login.as_str()))
                .collect::<Vec<_>>()
                .join(", ")
        }),
        Field::Labels => (!v.labels.is_empty()).then(|| {
            v.labels
                .iter()
                .map(|l| replica.labels.get(l).map_or("?", |l| l.spec.name.as_str()))
                .collect::<Vec<_>>()
                .join(", ")
        }),
        Field::Estimate => {
            let e = v.estimate?;
            Some(ws.map_or(e.to_string(), |w| w.estimate_scale.label(e)))
        }
        Field::Cycle => {
            let c = v.cycle.as_ref()?;
            Some(ws?.iterations.iter().find(|it| &it.id == c)?.title.clone())
        }
        Field::Start => v.start.map(|d| d.format("%b %-d, %Y").to_string()),
        Field::Target => v.target.map(|d| d.format("%b %-d, %Y").to_string()),
    }
}
