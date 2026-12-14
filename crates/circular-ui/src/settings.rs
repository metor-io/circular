//! Per-browser preferences, kept in `localStorage` as one JSON value (gap-fill 5).

use std::collections::{BTreeMap, BTreeSet};

use circular_types::{RepoId, WorkspaceId};
use gpui::{App, Global};
use metor_gpui::{MotionPreference, ThemeRegistry, UiSettings};
use serde::{Deserialize, Serialize};

use crate::layout::Display;
use crate::review::PullDisplay;
use crate::platform::{self, Store};

const KEY: &str = "circular.settings";

/// The sidebar's width range in pixels.
pub const SIDEBAR_WIDTH: std::ops::RangeInclusive<f32> = 160.0..=400.0;
/// The Docs tree's width range in pixels.
pub const DOCS_TREE_WIDTH: std::ops::RangeInclusive<f32> = 180.0..=520.0;

/// Preferences, held as a [`Global`]. Change them with [`Settings::update`], which saves and
/// applies them.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// A metor-gpui palette name; unknown names fall back to Dark.
    pub theme: String,
    pub reduced_motion: bool,
    pub sidebar_width: f32,
    /// Show the sidebar as a rail of icons (`[`).
    pub sidebar_collapsed: bool,
    /// The workspace `/` opens.
    pub last_workspace: Option<WorkspaceId>,
    /// Each list view's display options, by view (§5.3, gap-fill 5).
    pub displays: BTreeMap<String, Display>,
    /// Each list view's folded groups, by view.
    pub folded: BTreeMap<String, BTreeSet<String>>,
    /// The repo the create modal last created in, which it starts with (§8).
    pub last_repo: Option<RepoId>,
    /// Show dates rather than "3h ago" (§9.1).
    pub absolute_times: bool,
    /// The issue view's properties column is folded away.
    pub properties_collapsed: bool,
    pub docs_tree_width: f32,
    /// The Docs section's pinned tree is folded away.
    pub docs_tree_collapsed: bool,
    /// Underline misspelled words in descriptions and documents.
    pub spell_check: bool,
    /// Words spell checking accepts besides the dictionary's.
    pub dictionary: BTreeSet<String>,
    /// The Pull requests view's display options (plan 17 §3.1).
    pub pull_display: PullDisplay,
    /// Changes shows the diff split rather than unified (plan 17 §5.2, D167).
    pub diff_split: bool,
    /// Changes wraps long lines rather than scrolling them sideways.
    pub diff_wrap: bool,
    /// Changes marks moved blocks of code.
    pub diff_moves: bool,
    /// Changes' file tree is folded away.
    pub changes_tree_collapsed: bool,
    /// The properties column is folded away on Changes, apart from Overview's (plan 17 §5.2).
    pub changes_properties_collapsed: bool,
    /// Threads and activity from bots and AI reviewers show in full rather than folded to
    /// one line (plan 17 decision 13, D176).
    pub ai_expanded: bool,
    /// The merge method last used in each repository, which the merge button offers first
    /// (plan 17 gap-fill 7).
    pub merge_methods: BTreeMap<RepoId, circular_types::pull::MergeMethod>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "Dark".to_string(),
            reduced_motion: false,
            sidebar_width: 220.0,
            sidebar_collapsed: false,
            last_workspace: None,
            displays: BTreeMap::new(),
            folded: BTreeMap::new(),
            last_repo: None,
            absolute_times: false,
            properties_collapsed: false,
            docs_tree_width: 248.0,
            docs_tree_collapsed: false,
            spell_check: true,
            dictionary: BTreeSet::new(),
            pull_display: PullDisplay::default(),
            diff_split: false,
            diff_wrap: false,
            diff_moves: true,
            changes_tree_collapsed: false,
            changes_properties_collapsed: true,
            ai_expanded: false,
            merge_methods: BTreeMap::new(),
        }
    }
}

impl Global for Settings {}

impl Settings {
    /// The saved settings, or the defaults when there are none or they don't parse.
    pub fn load() -> Self {
        platform::load(Store::Local, KEY)
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default()
    }

    /// Installs these settings as the global and applies the theme, motion preference and
    /// spell checking.
    pub fn install(self, cx: &mut App) {
        metor_gpui::Spelling::set(cx, self.spell_check, self.dictionary.iter().map(String::as_str));
        cx.set_global(UiSettings {
            motion: if self.reduced_motion {
                MotionPreference::Reduced
            } else {
                MotionPreference::Full
            },
            ..UiSettings::default()
        });
        let registry = cx.default_global::<ThemeRegistry>();
        let theme = registry.startup_theme(Some(&self.theme));
        metor_gpui::set_theme(cx, theme);
        cx.set_global(self);
    }

    /// Changes the settings, saves them and redraws. Unchanged settings aren't written.
    pub fn update(cx: &mut App, change: impl FnOnce(&mut Settings)) {
        let mut settings = cx.global::<Settings>().clone();
        change(&mut settings);
        settings.sidebar_width = settings
            .sidebar_width
            .clamp(*SIDEBAR_WIDTH.start(), *SIDEBAR_WIDTH.end());
        settings.docs_tree_width = settings
            .docs_tree_width
            .clamp(*DOCS_TREE_WIDTH.start(), *DOCS_TREE_WIDTH.end());
        if settings == *cx.global::<Settings>() {
            return;
        }
        if let Ok(json) = serde_json::to_string(&settings) {
            platform::save(Store::Local, KEY, &json);
        }
        settings.install(cx);
        cx.refresh_windows();
    }

    /// The settings global.
    pub fn get(cx: &App) -> &Self {
        cx.global::<Self>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_or_broken_json_falls_back_to_defaults() {
        let partial: Settings = serde_json::from_str(r#"{"sidebar_collapsed": true}"#).unwrap();
        assert!(partial.sidebar_collapsed);
        assert_eq!(partial.theme, "Dark");
        assert!(serde_json::from_str::<Settings>("not json").is_err());
        assert_eq!(Settings::load(), Settings::default());
    }
}
