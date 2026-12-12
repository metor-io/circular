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
use gpui::{AnyElement, App, Context, Entity, Focusable, IntoElement, Styled, Window, div, prelude::*, px};
use metor_gpui::{
    Avatar, DatePicker, DatePickerEvent, Leading, Palette, Picker, PickerEvent, PickerItem, theme,
};

use crate::layout::{ordered_statuses, priority_label};
use crate::views::common::{from_jiff, hex_color, option_color, to_jiff};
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

/// A picker open over something, for its owner to draw.
pub enum FieldOverlay {
    Picker(Entity<Picker>),
    Date(Entity<DatePicker>),
}

impl FieldOverlay {
    /// Opens the picker for `field` and focuses it: the choices [`Self::choices`] gives. A
    /// pick becomes a patch for `apply`; `close` runs when the picker is done.
    pub fn open<T: 'static>(
        field: Field,
        (items, date): (Vec<PickerItem>, Option<NaiveDate>),
        apply: impl Fn(IssuePatch, &mut App) + 'static,
        close: fn(&mut T, &mut Window, &mut Context<T>),
        window: &mut Window,
        cx: &mut Context<T>,
    ) -> Self {
        if field.is_date() {
            let value = date.map(to_jiff);
            let picker = cx.new(|cx| DatePicker::new(value, cx));
            cx.subscribe_in(&picker, window, move |this, _, event: &DatePickerEvent, window, cx| {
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
                    apply(patch, cx);
                }
                close(this, window, cx);
            })
            .detach();
            picker.read(cx).focus_handle(cx).focus(window, cx);
            return Self::Date(picker);
        }
        let picker = cx.new(|cx| {
            let p = Picker::new(field.placeholder(), items, cx).width(360.0);
            if field.multiple() { p.multiple() } else { p }
        });
        cx.subscribe_in(&picker, window, move |this, _, event: &PickerEvent, window, cx| match event {
            PickerEvent::Picked(id) => {
                if let Some(patch) = patch_for(field, id) {
                    apply(patch, cx);
                }
                close(this, window, cx);
            }
            PickerEvent::Toggled { id, checked } => {
                if let Some(patch) = toggle_patch(field, id, *checked) {
                    apply(patch, cx);
                }
            }
            PickerEvent::Dismissed => close(this, window, cx),
            PickerEvent::QueryChanged(_) => {}
        })
        .detach();
        picker.read(cx).focus_handle(cx).focus(window, cx);
        Self::Picker(picker)
    }

    /// The choices for `field` over `values`: picker items, or the date a date picker starts at.
    pub fn choices(field: Field, replica: &Replica, values: &[Values]) -> (Vec<PickerItem>, Option<NaiveDate>) {
        let date = values.first().and_then(|v| v.date(field));
        let items = if field.is_date() { Vec::new() } else { picker_items(field, replica, values) };
        (items, date)
    }

    /// The picker, floating over its owner.
    pub fn render(&self, cx: &App) -> AnyElement {
        match self {
            Self::Picker(p) => Palette::new(p.clone()).into_any_element(),
            Self::Date(p) => div()
                .absolute()
                .inset_0()
                .flex()
                .justify_center()
                .pt(px(120.0))
                .bg(theme(cx).scrim())
                .child(p.clone())
                .into_any_element(),
        }
    }
}

/// Opens `field` for `issues` with edits going to the workspace: one issue's edit, or a
/// bulk job for several.
pub fn open_for_issues<T: 'static>(
    field: Field,
    workspace: &Entity<WorkspaceState>,
    issues: Vec<IssueId>,
    close: fn(&mut T, &mut Window, &mut Context<T>),
    window: &mut Window,
    cx: &mut Context<T>,
) -> Option<FieldOverlay> {
    let w = workspace.read(cx);
    let values = Values::of_all(&w.replica, &w.pending, &issues);
    if values.is_empty() {
        return None;
    }
    let choices = FieldOverlay::choices(field, &w.replica, &values);
    let workspace = workspace.clone();
    let apply = move |patch: IssuePatch, cx: &mut App| {
        let issues = issues.clone();
        workspace.update(cx, |w, cx| w.edit_all(issues, patch, cx));
    };
    Some(FieldOverlay::open(field, choices, apply, close, window, cx))
}

/// The choices for `field`, checked where every one of `values` already has them.
pub fn picker_items(field: Field, replica: &Replica, values: &[Values]) -> Vec<PickerItem> {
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
                PickerItem::new(id.clone(), name)
                    .leading(Leading::Swatch(color))
                    .hint(category_label(category))
                    .checked(checked)
            })
            .collect(),
        Field::Priority => std::iter::once(None)
            .chain(Priority::ALL.into_iter().map(Some))
            .map(|p| {
                let id = p.map_or("none".to_string(), |p| priority_label(p).to_lowercase());
                let label = p.map_or("No priority", priority_label);
                PickerItem::new(id, label).checked(all(&|v| v.priority == p))
            })
            .collect(),
        Field::Assignees => {
            let mut users: Vec<_> = replica
                .members
                .values()
                .filter_map(|m| replica.users.get(&m.spec.user))
                .chain(
                    values
                        .iter()
                        .flat_map(|v| v.assignees.iter())
                        .filter_map(|u| replica.users.get(u)),
                )
                .collect();
            users.sort_by(|a, b| a.spec.login.cmp(&b.spec.login));
            users.dedup_by(|a, b| a.id == b.id);
            users
                .into_iter()
                .map(|u| {
                    PickerItem::new(u.id.to_string(), u.spec.login.clone())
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
                    PickerItem::new(l.id.to_string(), l.spec.name.clone())
                        .leading(Leading::Swatch(hex_color(&l.spec.color)))
                        .checked(all(&|v| v.labels.contains(&l.id)))
                })
                .collect()
        }
        Field::Estimate => {
            let scale = ws.map(|w| w.estimate_scale).unwrap_or_default();
            std::iter::once(PickerItem::new("none", "No estimate").checked(all(&|v| v.estimate.is_none())))
                .chain(scale.values().iter().map(|e| {
                    PickerItem::new(e.to_string(), scale.label(*e))
                        .checked(all(&|v| v.estimate == Some(*e)))
                }))
                .collect()
        }
        Field::Cycle => {
            let iterations = ws.map(|w| w.iterations.as_slice()).unwrap_or_default();
            std::iter::once(PickerItem::new("none", "No cycle").checked(all(&|v| v.cycle.is_none())))
                .chain(iterations.iter().rev().map(|it| {
                    PickerItem::new(it.id.to_string(), it.title.clone())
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
