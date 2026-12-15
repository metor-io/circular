//! Every key binding, in one table (plan 07 §7, D48).
//!
//! Dispatch, the ⌘K palette and the `?` sheet all read [`BINDINGS`], so what the sheet says a
//! key does is what it does. Customization comes later.

use gpui::Keystroke;

use crate::views::fields::Field;

/// Where a binding applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Scope {
    /// Anywhere in a workspace, when no text field has the keys.
    Global,
    /// The issue list.
    List,
    /// The board (plan 08 §10.1).
    Board,
    /// The timeline (plan 10 §4.3).
    Timeline,
    /// The peek or the issue page.
    Issue,
    /// The Pull requests view (plan 17 §3.3).
    Pulls,
    /// A pull request's page or peek (plan 17 §9.1).
    Pull,
    /// A pull request's Changes: the diff and its file tree (plan 17 §9.1).
    Changes,
    /// The Docs home: its lists and its browser (D187, D188).
    Docs,
}

impl Scope {
    pub const ALL: [Scope; 9] = [Self::Global, Self::List, Self::Board, Self::Timeline, Self::Issue, Self::Pulls, Self::Pull, Self::Changes, Self::Docs];

    pub fn label(self) -> &'static str {
        match self {
            Self::Global => "Anywhere",
            Self::List => "Issue list",
            Self::Board => "Board",
            Self::Timeline => "Timeline",
            Self::Issue => "Issue",
            Self::Pulls => "Pull requests",
            Self::Pull => "Pull request",
            Self::Changes => "Changes",
            Self::Docs => "Docs",
        }
    }
}

/// What a binding does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Palette,
    Create,
    FocusQuery,
    ToggleSidebar,
    Shortcuts,
    /// The `G` chord.
    GoTo,
    Next,
    Previous,
    /// The neighbouring column on the board.
    Left,
    Right,
    /// Moves the focused card past its neighbour, or to the neighbouring column.
    MoveUp,
    MoveDown,
    MoveLeft,
    MoveRight,
    Mark,
    MarkRange,
    MarkAll,
    ClearMarks,
    Peek,
    Open,
    Edit(Field),
    EditDescription,
    Close,
    /// Moves the focused bar's start and target by these days.
    Nudge { start: i8, end: i8 },
    /// Scrolls the timeline to today.
    Today,
    /// A wider or a narrower timeline scale.
    ScaleOut,
    ScaleIn,
    /// Takes the marked or focused issues off the chart shown.
    RemoveFromChart,
    /// Shows the page's `n`th tab or view, from 0.
    Tab(u8),
    /// The pull request below or above this one in its stack.
    StackDown,
    StackUp,
    /// Moves the diff's line cursor a line, extending the selection with `extend`.
    Line { down: bool, extend: bool },
    /// The next or previous change, file or unresolved thread in the diff.
    Change { forward: bool },
    File { forward: bool },
    Thread { forward: bool },
    /// The revision menu.
    Revisions,
    /// Go to a file.
    GoToFile,
    /// Unified or split.
    Split,
    /// The next whitespace mode.
    Whitespace,
    /// Folds or unfolds the file at the cursor.
    FoldFile,
    /// Folds or unfolds the file tree.
    ToggleTree,
    Find,
    /// Marks the file viewed and moves to the next unviewed one, or unmarks it.
    Viewed,
    /// Comments on the line or range at the cursor, or replies on the thread there.
    Comment,
    /// Resolves or unresolves the thread at the cursor.
    Resolve,
    /// Opens the pending review's submit card.
    SubmitReview,
    /// The reviewers picker.
    Reviewers,
    /// The merge button's menu.
    MergeMenu,
}

/// A modifier a binding needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mod {
    None,
    Shift,
    /// ⌘ on macOS, Ctrl elsewhere.
    Primary,
    /// ⌥ on macOS, Alt elsewhere.
    Alt,
}

/// One key binding.
#[derive(Clone, Copy, Debug)]
pub struct Binding {
    /// gpui's key names, any of which triggers it.
    pub keys: &'static [&'static str],
    pub modifier: Mod,
    pub scope: Scope,
    pub label: &'static str,
    pub action: Action,
}

impl Binding {
    const fn new(keys: &'static [&'static str], modifier: Mod, scope: Scope, label: &'static str, action: Action) -> Self {
        Self {
            keys,
            modifier,
            scope,
            label,
            action,
        }
    }

    /// Whether `ks` presses this binding.
    pub fn matches(&self, ks: &Keystroke) -> bool {
        let m = &ks.modifiers;
        let primary = metor_gpui::primary_modifier(m);
        // Keys typed as a shifted character (`?`) arrive with shift held.
        let shifted_char = !ks.key.chars().all(|c| c.is_ascii_alphanumeric()) && ks.key.len() == 1;
        let mods_ok = match self.modifier {
            Mod::None => !primary && !m.alt && (!m.shift || shifted_char),
            Mod::Shift => m.shift && !primary && !m.alt,
            Mod::Primary => primary && !m.alt && !m.shift,
            Mod::Alt => m.alt && !primary && !m.shift,
        };
        mods_ok && self.keys.contains(&ks.key.as_str())
    }

    /// The keys as the sheet shows them, such as `⇧C` or `⌘K`.
    pub fn display(&self) -> String {
        let primary = if metor_gpui::is_mac() { "⌘" } else { "Ctrl+" };
        let key = |k: &str| match k {
            "up" => "↑".to_string(),
            "down" => "↓".to_string(),
            "left" => "←".to_string(),
            "right" => "→".to_string(),
            "enter" => "Enter".to_string(),
            "escape" => "Esc".to_string(),
            "space" => "Space".to_string(),
            k => k.to_uppercase(),
        };
        let keys: Vec<String> = self.keys.iter().map(|k| key(k)).collect();
        let prefix = match self.modifier {
            Mod::None => "",
            Mod::Shift => "⇧",
            Mod::Primary => primary,
            Mod::Alt => if metor_gpui::is_mac() { "⌥" } else { "Alt+" },
        };
        keys.iter().map(|k| format!("{prefix}{k}")).collect::<Vec<_>>().join(" / ")
    }
}

use Action as A;
use Mod::{Alt as O, None as N, Primary as P, Shift as S};
use Scope::{Board as B, Changes as D, Docs as H, Global as G, Issue as I, List as L, Pull as R, Pulls as Q, Timeline as T};

/// Every binding, in the order the sheet lists them.
pub const BINDINGS: &[Binding] = &[
    Binding::new(&["k"], P, G, "Command palette", A::Palette),
    Binding::new(&["c"], N, G, "Create an issue", A::Create),
    Binding::new(&["g"], N, G, "Go to…", A::GoTo),
    Binding::new(&["["], N, G, "Collapse the sidebar", A::ToggleSidebar),
    Binding::new(&["?"], N, G, "Keyboard shortcuts", A::Shortcuts),
    Binding::new(&["/"], N, L, "Filter or search", A::FocusQuery),
    Binding::new(&["j", "down"], N, L, "Next issue", A::Next),
    Binding::new(&["k", "up"], N, L, "Previous issue", A::Previous),
    Binding::new(&["x"], N, L, "Select", A::Mark),
    Binding::new(&["x"], S, L, "Select a range", A::MarkRange),
    Binding::new(&["a"], P, L, "Select all", A::MarkAll),
    Binding::new(&["escape"], N, L, "Clear the selection", A::ClearMarks),
    Binding::new(&["space"], N, L, "Peek", A::Peek),
    Binding::new(&["enter"], N, L, "Open", A::Open),
    Binding::new(&["s"], N, L, "Status", A::Edit(Field::Status)),
    Binding::new(&["p"], N, L, "Priority", A::Edit(Field::Priority)),
    Binding::new(&["a"], N, L, "Assignees", A::Edit(Field::Assignees)),
    Binding::new(&["l"], N, L, "Labels", A::Edit(Field::Labels)),
    Binding::new(&["e"], N, L, "Estimate", A::Edit(Field::Estimate)),
    Binding::new(&["c"], S, L, "Cycle", A::Edit(Field::Cycle)),
    Binding::new(&["d"], S, L, "Target date", A::Edit(Field::Target)),
    Binding::new(&["s"], S, L, "Start date", A::Edit(Field::Start)),
    Binding::new(&["/"], N, B, "Filter or search", A::FocusQuery),
    Binding::new(&["j", "down"], N, B, "Next card", A::Next),
    Binding::new(&["k", "up"], N, B, "Previous card", A::Previous),
    Binding::new(&["left"], N, B, "Column to the left", A::Left),
    Binding::new(&["right"], N, B, "Column to the right", A::Right),
    Binding::new(&["up"], O, B, "Move the card up", A::MoveUp),
    Binding::new(&["down"], O, B, "Move the card down", A::MoveDown),
    Binding::new(&["left"], O, B, "Move the card left", A::MoveLeft),
    Binding::new(&["right"], O, B, "Move the card right", A::MoveRight),
    Binding::new(&["x"], N, B, "Select", A::Mark),
    Binding::new(&["x"], S, B, "Select a range", A::MarkRange),
    Binding::new(&["a"], P, B, "Select all", A::MarkAll),
    Binding::new(&["escape"], N, B, "Clear the selection", A::ClearMarks),
    Binding::new(&["space"], N, B, "Peek", A::Peek),
    Binding::new(&["enter"], N, B, "Open", A::Open),
    Binding::new(&["c"], N, B, "Create in this column", A::Create),
    Binding::new(&["s"], N, B, "Status", A::Edit(Field::Status)),
    Binding::new(&["p"], N, B, "Priority", A::Edit(Field::Priority)),
    Binding::new(&["a"], N, B, "Assignees", A::Edit(Field::Assignees)),
    Binding::new(&["l"], N, B, "Labels", A::Edit(Field::Labels)),
    Binding::new(&["e"], N, B, "Estimate", A::Edit(Field::Estimate)),
    Binding::new(&["c"], S, B, "Cycle", A::Edit(Field::Cycle)),
    Binding::new(&["d"], S, B, "Target date", A::Edit(Field::Target)),
    Binding::new(&["s"], S, B, "Start date", A::Edit(Field::Start)),
    Binding::new(&["/"], N, T, "Filter or search", A::FocusQuery),
    Binding::new(&["j", "down"], N, T, "Next issue", A::Next),
    Binding::new(&["k", "up"], N, T, "Previous issue", A::Previous),
    Binding::new(&["x"], N, T, "Select", A::Mark),
    Binding::new(&["a"], P, T, "Select all", A::MarkAll),
    Binding::new(&["escape"], N, T, "Clear the selection", A::ClearMarks),
    Binding::new(&["space"], N, T, "Peek", A::Peek),
    Binding::new(&["enter"], N, T, "Open", A::Open),
    Binding::new(&["left"], S, T, "Move the bar a day earlier", A::Nudge { start: -1, end: -1 }),
    Binding::new(&["right"], S, T, "Move the bar a day later", A::Nudge { start: 1, end: 1 }),
    Binding::new(&["left"], O, T, "Target a day earlier", A::Nudge { start: 0, end: -1 }),
    Binding::new(&["right"], O, T, "Target a day later", A::Nudge { start: 0, end: 1 }),
    Binding::new(&["t"], N, T, "Today", A::Today),
    Binding::new(&["-"], N, T, "Zoom out", A::ScaleOut),
    Binding::new(&["="], N, T, "Zoom in", A::ScaleIn),
    Binding::new(&["backspace"], N, T, "Remove from the chart", A::RemoveFromChart),
    Binding::new(&["s"], N, T, "Status", A::Edit(Field::Status)),
    Binding::new(&["p"], N, T, "Priority", A::Edit(Field::Priority)),
    Binding::new(&["a"], N, T, "Assignees", A::Edit(Field::Assignees)),
    Binding::new(&["l"], N, T, "Labels", A::Edit(Field::Labels)),
    Binding::new(&["e"], N, T, "Estimate", A::Edit(Field::Estimate)),
    Binding::new(&["c"], S, T, "Cycle", A::Edit(Field::Cycle)),
    Binding::new(&["d"], S, T, "Target date", A::Edit(Field::Target)),
    Binding::new(&["s"], S, T, "Start date", A::Edit(Field::Start)),
    Binding::new(&["e"], N, I, "Edit the description", A::EditDescription),
    Binding::new(&["s"], N, I, "Status", A::Edit(Field::Status)),
    Binding::new(&["p"], N, I, "Priority", A::Edit(Field::Priority)),
    Binding::new(&["a"], N, I, "Assignees", A::Edit(Field::Assignees)),
    Binding::new(&["l"], N, I, "Labels", A::Edit(Field::Labels)),
    Binding::new(&["c"], S, I, "Cycle", A::Edit(Field::Cycle)),
    Binding::new(&["d"], S, I, "Target date", A::Edit(Field::Target)),
    Binding::new(&["s"], S, I, "Start date", A::Edit(Field::Start)),
    Binding::new(&["escape"], N, I, "Close the peek", A::Close),
    Binding::new(&["/"], N, Q, "Filter", A::FocusQuery),
    Binding::new(&["j", "down"], N, Q, "Next pull request", A::Next),
    Binding::new(&["k", "up"], N, Q, "Previous pull request", A::Previous),
    Binding::new(&["space"], N, Q, "Peek", A::Peek),
    Binding::new(&["enter"], N, Q, "Open", A::Open),
    Binding::new(&["1"], N, Q, "For me", A::Tab(0)),
    Binding::new(&["2"], N, Q, "Open pull requests", A::Tab(1)),
    Binding::new(&["3"], N, Q, "Merged", A::Tab(2)),
    Binding::new(&["1"], N, R, "Overview", A::Tab(0)),
    Binding::new(&["2"], N, R, "Changes", A::Tab(1)),
    Binding::new(&["j"], S, R, "Down the stack", A::StackDown),
    Binding::new(&["k"], S, R, "Up the stack", A::StackUp),
    Binding::new(&["e"], N, R, "Edit the description", A::EditDescription),
    Binding::new(&["r"], N, R, "Reviewers", A::Reviewers),
    Binding::new(&["a"], N, R, "Assignees", A::Edit(Field::Assignees)),
    Binding::new(&["l"], N, R, "Labels", A::Edit(Field::Labels)),
    Binding::new(&["r"], S, R, "Submit review", A::SubmitReview),
    Binding::new(&["m"], S, R, "Merge menu", A::MergeMenu),
    Binding::new(&["enter"], N, R, "Open the peek as a page", A::Open),
    Binding::new(&["escape"], N, R, "Close the peek", A::Close),
    Binding::new(&["down"], N, D, "Next line", A::Line { down: true, extend: false }),
    Binding::new(&["up"], N, D, "Previous line", A::Line { down: false, extend: false }),
    Binding::new(&["down"], S, D, "Extend the range down", A::Line { down: true, extend: true }),
    Binding::new(&["up"], S, D, "Extend the range up", A::Line { down: false, extend: true }),
    Binding::new(&["j"], N, D, "Next change", A::Change { forward: true }),
    Binding::new(&["k"], N, D, "Previous change", A::Change { forward: false }),
    Binding::new(&["n"], N, D, "Next file", A::File { forward: true }),
    Binding::new(&["p"], N, D, "Previous file", A::File { forward: false }),
    Binding::new(&["n"], S, D, "Next unresolved thread", A::Thread { forward: true }),
    Binding::new(&["p"], S, D, "Previous unresolved thread", A::Thread { forward: false }),
    Binding::new(&["o"], N, D, "Fold or unfold the file", A::FoldFile),
    Binding::new(&["t"], N, D, "Go to file", A::GoToFile),
    Binding::new(&["s"], N, D, "Unified or split", A::Split),
    Binding::new(&["w"], N, D, "Next whitespace mode", A::Whitespace),
    Binding::new(&["v"], S, D, "Revisions", A::Revisions),
    Binding::new(&["[", "{"], S, D, "Fold the file tree", A::ToggleTree),
    Binding::new(&["f"], P, D, "Find", A::Find),
    Binding::new(&["enter"], N, D, "Comment on the line or range; reply on a thread", A::Comment),
    Binding::new(&["v"], N, D, "Viewed, then the next unviewed file", A::Viewed),
    Binding::new(&["x"], N, D, "Resolve or unresolve the thread", A::Resolve),
    Binding::new(&["escape"], N, D, "Clear the range, or close find", A::Close),
    Binding::new(&["/"], N, H, "Search documents", A::FocusQuery),
    Binding::new(&["j", "down"], N, H, "Next document", A::Next),
    Binding::new(&["k", "up"], N, H, "Previous document", A::Previous),
    Binding::new(&["left"], N, H, "Out to the folder", A::Left),
    Binding::new(&["right"], N, H, "Into the folder", A::Right),
    Binding::new(&["enter"], N, H, "Open", A::Open),
    Binding::new(&["1"], N, H, "Pinned", A::Tab(0)),
    Binding::new(&["2"], N, H, "Browse", A::Tab(1)),
];

/// The action `ks` presses in `scope`.
pub fn action(scope: Scope, ks: &Keystroke) -> Option<Action> {
    BINDINGS
        .iter()
        .find(|b| b.scope == scope && b.matches(ks))
        .map(|b| b.action)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ks(s: &'static str) -> Keystroke {
        Keystroke::parse(s).unwrap()
    }

    #[test]
    fn keys_find_their_actions() {
        let palette = if cfg!(target_os = "macos") { "cmd-k" } else { "ctrl-k" };
        assert_eq!(action(Scope::Global, &ks(palette)), Some(Action::Palette));
        assert_eq!(action(Scope::List, &ks("k")), Some(Action::Previous));
        assert_eq!(action(Scope::List, &ks("shift-x")), Some(Action::MarkRange));
        assert_eq!(action(Scope::List, &ks("x")), Some(Action::Mark));
        assert_eq!(action(Scope::Issue, &ks("e")), Some(Action::EditDescription));
        assert_eq!(action(Scope::List, &ks("e")), Some(Action::Edit(Field::Estimate)));
        assert_eq!(action(Scope::Global, &ks("shift-?")), Some(Action::Shortcuts));
        assert_eq!(action(Scope::Global, &ks("alt-c")), None);
        assert_eq!(action(Scope::Board, &ks("alt-down")), Some(Action::MoveDown));
        assert_eq!(action(Scope::Board, &ks("down")), Some(Action::Next));
        assert_eq!(action(Scope::Board, &ks("right")), Some(Action::Right));
        assert_eq!(action(Scope::Timeline, &ks("shift-right")), Some(Action::Nudge { start: 1, end: 1 }));
        assert_eq!(action(Scope::Timeline, &ks("alt-left")), Some(Action::Nudge { start: 0, end: -1 }));
        assert_eq!(action(Scope::Timeline, &ks("t")), Some(Action::Today));
        assert_eq!(action(Scope::Pulls, &ks("3")), Some(Action::Tab(2)));
        assert_eq!(action(Scope::Pulls, &ks("down")), Some(Action::Next));
        assert_eq!(action(Scope::Pull, &ks("shift-j")), Some(Action::StackDown));
        assert_eq!(action(Scope::Pull, &ks("j")), None);
        assert_eq!(action(Scope::Changes, &ks("j")), Some(Action::Change { forward: true }));
        assert_eq!(action(Scope::Changes, &ks("shift-n")), Some(Action::Thread { forward: true }));
        assert_eq!(action(Scope::Changes, &ks("shift-v")), Some(Action::Revisions));
        assert_eq!(action(Scope::Changes, &ks("v")), Some(Action::Viewed));
        assert_eq!(action(Scope::Changes, &ks("enter")), Some(Action::Comment));
        assert_eq!(action(Scope::Pull, &ks("shift-r")), Some(Action::SubmitReview));
        assert_eq!(action(Scope::Pull, &ks("r")), Some(Action::Reviewers));
        assert_eq!(action(Scope::Pull, &ks("shift-m")), Some(Action::MergeMenu));
        // ⇧[ arrives as `[` with shift natively and as `{` on the web.
        assert_eq!(action(Scope::Changes, &ks("shift-[")), Some(Action::ToggleTree));
        assert_eq!(action(Scope::Changes, &ks("shift-{")), Some(Action::ToggleTree));
        assert_eq!(action(Scope::Changes, &ks("[")), None);
    }

    /// No two bindings in a scope share a key, so the table never shadows itself.
    #[test]
    fn no_binding_is_shadowed() {
        for (i, a) in BINDINGS.iter().enumerate() {
            for b in &BINDINGS[i + 1..] {
                let clash = a.scope == b.scope
                    && a.modifier == b.modifier
                    && a.keys.iter().any(|k| b.keys.contains(k));
                assert!(!clash, "{} and {} share a key", a.label, b.label);
            }
        }
    }
}
