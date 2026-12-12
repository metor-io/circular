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
    /// The peek or the issue page.
    Issue,
}

impl Scope {
    pub const ALL: [Scope; 3] = [Self::Global, Self::List, Self::Issue];

    pub fn label(self) -> &'static str {
        match self {
            Self::Global => "Anywhere",
            Self::List => "Issue list",
            Self::Issue => "Issue",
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
    Mark,
    MarkRange,
    MarkAll,
    ClearMarks,
    Peek,
    Open,
    Edit(Field),
    EditDescription,
    Close,
}

/// A modifier a binding needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mod {
    None,
    Shift,
    /// ⌘ on macOS, Ctrl elsewhere.
    Primary,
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
        };
        mods_ok && self.keys.contains(&ks.key.as_str())
    }

    /// The keys as the sheet shows them, such as `⇧C` or `⌘K`.
    pub fn display(&self) -> String {
        let primary = if cfg!(target_os = "macos") { "⌘" } else { "Ctrl+" };
        let key = |k: &str| match k {
            "up" => "↑".to_string(),
            "down" => "↓".to_string(),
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
        };
        keys.iter().map(|k| format!("{prefix}{k}")).collect::<Vec<_>>().join(" / ")
    }
}

use Action as A;
use Mod::{None as N, Primary as P, Shift as S};
use Scope::{Global as G, Issue as I, List as L};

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
    Binding::new(&["e"], N, I, "Edit the description", A::EditDescription),
    Binding::new(&["s"], N, I, "Status", A::Edit(Field::Status)),
    Binding::new(&["p"], N, I, "Priority", A::Edit(Field::Priority)),
    Binding::new(&["a"], N, I, "Assignees", A::Edit(Field::Assignees)),
    Binding::new(&["l"], N, I, "Labels", A::Edit(Field::Labels)),
    Binding::new(&["c"], S, I, "Cycle", A::Edit(Field::Cycle)),
    Binding::new(&["d"], S, I, "Target date", A::Edit(Field::Target)),
    Binding::new(&["s"], S, I, "Start date", A::Edit(Field::Start)),
    Binding::new(&["escape"], N, I, "Close the peek", A::Close),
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
