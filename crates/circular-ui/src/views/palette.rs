//! The ⌘K palette's commands (plan 07 §7).
//!
//! Items carry their command in their id, which [`Command::parse`] reads back when one is
//! picked. Typing filters them all, the replica's issue titles included; text that names an
//! issue as `repo#123` offers a jump to it.

use circular_client::Replica;
use circular_types::{IssueId, Slug};
use metor_gpui::PickerItem;

use crate::route::{IssuesView, MyTab, Route, SettingsTab};
use crate::session::Session;
use crate::views::fields::Field;
use crate::views::list::issue_path;

/// What a palette item does.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// Opens the picker for a property of the selection or the open issue.
    Edit(Field),
    EditDescription,
    Create,
    Shortcuts,
    Go(Route),
    Issue(IssueId),
}

impl Command {
    /// The id an item for this command carries.
    fn id(&self) -> String {
        match self {
            Self::Edit(f) => format!("edit:{}", Field::ALL.iter().position(|x| x == f).unwrap_or(0)),
            Self::EditDescription => "description".into(),
            Self::Create => "create".into(),
            Self::Shortcuts => "shortcuts".into(),
            Self::Go(route) => format!("go:{route}"),
            Self::Issue(id) => format!("issue:{id}"),
        }
    }

    /// The command an item's id names. Jumps carry a `jump:` prefix so their ids differ from
    /// the same issue's item.
    pub fn parse(id: &str) -> Option<Self> {
        let (kind, rest) = id.split_once(':').unwrap_or((id, ""));
        Some(match kind {
            "edit" => Self::Edit(*Field::ALL.get(rest.parse::<usize>().ok()?)?),
            "description" => Self::EditDescription,
            "create" => Self::Create,
            "shortcuts" => Self::Shortcuts,
            "go" => Self::Go(Route::from(rest)),
            "issue" | "jump" => Self::Issue(IssueId::from(rest.to_owned())),
            _ => return None,
        })
    }
}

/// What the palette knows about where it was opened.
pub struct Context<'a> {
    pub slug: Option<&'a Slug>,
    pub replica: Option<&'a Replica>,
    pub session: &'a Session,
    /// Whether there is a selection or an open issue for the property commands.
    pub has_target: bool,
    /// Whether an issue view is open, for "Edit the description".
    pub has_issue: bool,
}

/// The palette's items: actions on the selection, navigation, workspaces, create, then the
/// replica's issues.
pub fn items(c: &Context) -> Vec<PickerItem> {
    let mut items = Vec::new();
    let item = |cmd: Command, label: &str, section: &str| PickerItem::new(cmd.id(), label.to_string()).section(section.to_string());
    if c.has_target {
        for f in Field::ALL {
            items.push(item(Command::Edit(f), &format!("Change {}…", f.label().to_lowercase()), "Selection"));
        }
    }
    if c.has_issue {
        items.push(item(Command::EditDescription, "Edit the description", "Selection"));
    }
    if let Some(slug) = c.slug {
        items.push(item(Command::Create, "Create an issue", "Create"));
        for view in IssuesView::ALL {
            let route = Route::Issues {
                ws: slug.clone(),
                view,
                q: String::new(),
            };
            items.push(item(Command::Go(route), &format!("Go to issues: {}", view.label()), "Navigate"));
        }
        let mine = Route::MyIssues {
            ws: slug.clone(),
            tab: MyTab::Assigned,
        };
        items.push(item(Command::Go(mine), "Go to my issues", "Navigate"));
        let settings = Route::WorkspaceSettings {
            ws: slug.clone(),
            tab: SettingsTab::General,
        };
        items.push(item(Command::Go(settings), "Go to workspace settings", "Navigate"));
    }
    items.push(item(Command::Go(Route::Account), "Go to account settings", "Navigate"));
    items.push(item(Command::Shortcuts, "Keyboard shortcuts", "Help"));
    if let Some(me) = &c.session.me {
        for w in &me.workspaces {
            if Some(&w.slug) == c.slug {
                continue;
            }
            items.push(item(Command::Go(Route::issues(w.slug.clone())), &format!("Switch to {}", w.name), "Workspaces"));
        }
    }
    if let Some(replica) = c.replica {
        let mut issues: Vec<PickerItem> = replica
            .issues
            .values()
            .filter_map(|i| {
                let path = issue_path(replica, &i.id)?;
                Some(
                    item(Command::Issue(i.id.clone()), &i.spec.title, "Issues")
                        .hint(format!("{}#{}", path.repo, path.number)),
                )
            })
            .collect();
        issues.sort_by(|a, b| a.hint.cmp(&b.hint));
        items.extend(issues);
    }
    items
}

/// A jump to the issue `query` names as `repo#123` or `owner/repo#123`, if the replica holds it.
pub fn jump(query: &str, replica: &Replica) -> Option<PickerItem> {
    let (repo, number) = query.trim().split_once('#')?;
    let number: u64 = number.parse().ok()?;
    let (owner, repo) = match repo.split_once('/') {
        Some((o, r)) => (Some(o), r),
        None => (None, repo),
    };
    let issue = replica.issues.values().find(|i| {
        i.spec.number == number
            && replica.repos.get(&i.spec.repo).is_some_and(|r| {
                r.spec.name.eq_ignore_ascii_case(repo)
                    && owner.is_none_or(|o| r.spec.owner.eq_ignore_ascii_case(o))
            })
    })?;
    Some(
        PickerItem::new(format!("jump:{}", issue.id), format!("{query} {}", issue.spec.title))
            .section("Jump"),
    )
}

