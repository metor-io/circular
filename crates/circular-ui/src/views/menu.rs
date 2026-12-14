//! Menus of choices: the property pickers, the repo picker, the workspace switcher and the
//! display options, drawn by metor-gpui's inspector as the ⌘K palette is (D104).
//!
//! A [`Choice`] is plain data, so building the choices stays testable; [`open`] turns them
//! into inspector rows whose picks come back to the owning view as a [`Pick`].

use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext, Context, Entity, EntityId, Focusable, IntoElement, Pixels, Point,
    SharedString, Window, anchored, deferred, div, point, prelude::*, px,
};
use metor_gpui::inspector::rows::{CommandRow, HeaderRow, InspectorRow};
use metor_gpui::{DatePicker, Inspector, InspectorMode};
pub use metor_gpui::Leading;

/// One choice in a menu.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    /// What the owner knows the choice by.
    pub id: SharedString,
    pub label: SharedString,
    /// Choices with the same section sit under one header, in order of first appearance.
    pub section: Option<SharedString>,
    pub leading: Option<Leading>,
    /// Trailing text, such as a shortcut or a key.
    pub hint: Option<SharedString>,
    /// The current value; in a menu of several, whether it's taken.
    pub checked: bool,
}

impl Choice {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            section: None,
            leading: None,
            hint: None,
            checked: false,
        }
    }

    pub fn section(mut self, section: impl Into<SharedString>) -> Self {
        self.section = Some(section.into());
        self
    }

    pub fn leading(mut self, leading: Leading) -> Self {
        self.leading = Some(leading);
        self
    }

    pub fn hint(mut self, hint: impl Into<SharedString>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }
}

/// What the user did in a menu.
#[derive(Clone, Debug, PartialEq)]
pub enum Pick {
    /// Chose one; the menu closes.
    Chose(SharedString),
    /// Took or dropped one in a menu of several, which stays open.
    Toggled(SharedString, bool),
}

/// Whether one choice or several may be taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    One,
    Several,
}

/// Runs a pick against the owning view.
pub type OnPick = Rc<dyn Fn(Pick, &mut Window, &mut App)>;

/// The inspector rows for `choices`: a header per section, then a row per choice.
pub fn rows(choices: Vec<Choice>, kind: Kind, on_pick: &OnPick) -> Vec<Box<dyn InspectorRow>> {
    let mut out: Vec<Box<dyn InspectorRow>> = Vec::new();
    let mut section: Option<SharedString> = None;
    for c in choices {
        if c.section.is_some() && c.section != section {
            section = c.section.clone();
            out.push(Box::new(HeaderRow::new(c.section.clone().unwrap_or_default())));
        }
        out.push(Box::new(row(c, kind, on_pick)));
    }
    out
}

/// A choice's row. Picks run a frame later, after the inspector's dismissal hands focus back,
/// so a pick that opens another menu keeps its focus.
#[expect(clippy::arc_with_non_send_sync, reason = "CommandRow takes an Arc, on gpui's one thread")]
fn row(c: Choice, kind: Kind, on_pick: &OnPick) -> CommandRow {
    let (id, on_pick) = (c.id.clone(), on_pick.clone());
    let row = match kind {
        Kind::One => CommandRow::new(
            c.label,
            Arc::new(move |window: &mut Window, cx: &mut App| {
                let (id, on_pick) = (id.clone(), on_pick.clone());
                window.defer(cx, move |window, cx| on_pick(Pick::Chose(id), window, cx));
            }),
        )
        .with_check(c.checked),
        Kind::Several => CommandRow::toggle(
            c.label,
            c.checked,
            Arc::new(move |on: bool, window: &mut Window, cx: &mut App| {
                let (id, on_pick) = (id.clone(), on_pick.clone());
                window.defer(cx, move |window, cx| on_pick(Pick::Toggled(id, on), window, cx));
            }),
        ),
    };
    let row = match c.leading {
        Some(l) => row.with_leading(l),
        None => row,
    };
    match c.hint {
        Some(h) => row.with_tag(h),
        None => row,
    }
}

/// What a menu is: whether it takes one choice or several, what its search says while empty,
/// and where it opens: at a click, as metor-panel's right-click menus, or centered when `None`.
pub struct Spec<'a> {
    pub kind: Kind,
    pub placeholder: &'a str,
    pub at: Option<Point<Pixels>>,
}

/// Choices that may change while their menu is open: `Some` when they did.
pub type Live = Box<dyn FnMut(&mut App) -> Option<Vec<Choice>>>;

/// Opens `choices` as a menu and focuses it: at `at`, as metor-panel's right-click menus, when
/// a click opened it, otherwise centered as the palette. Picks go to `on_pick` on the owner;
/// `on_close` runs once the menu has faded out, with the menu's id, so the owner can tell it
/// from one opened since. Focus returns to whatever had it before.
pub fn open<T: 'static>(
    choices: Vec<Choice>,
    spec: Spec,
    on_pick: impl Fn(&mut T, Pick, &mut Window, &mut Context<T>) + 'static,
    on_close: impl Fn(&mut T, EntityId, &mut Window, &mut Context<T>) + 'static,
    window: &mut Window,
    cx: &mut Context<T>,
) -> Entity<Inspector> {
    let mut choices = Some(choices);
    let live: Live = Box::new(move |_| choices.take());
    open_live(live, spec, on_pick, on_close, window, cx)
}

/// Opens a menu as [`open`] does, whose choices `live` gives: once at the start, and again
/// whenever it answers `Some`, as when a pick changes what the others show.
pub fn open_live<T: 'static>(
    mut live: Live,
    spec: Spec,
    on_pick: impl Fn(&mut T, Pick, &mut Window, &mut Context<T>) + 'static,
    on_close: impl Fn(&mut T, EntityId, &mut Window, &mut Context<T>) + 'static,
    window: &mut Window,
    cx: &mut Context<T>,
) -> Entity<Inspector> {
    let Spec { kind, placeholder, at } = spec;
    let owner = cx.weak_entity();
    let on_pick: OnPick = Rc::new(move |pick, window, cx| {
        owner.update(cx, |t, cx| on_pick(t, pick, window, cx)).ok();
    });
    let first = rows(live(cx).unwrap_or_default(), kind, &on_pick);
    let parent = window.focused(cx);
    let placeholder = placeholder.to_owned();
    let menu = cx.new(|cx| {
        let mode = at.map_or(InspectorMode::Centered, InspectorMode::Anchored);
        let mut menu = Inspector::new(first, mode, cx);
        if !placeholder.is_empty() {
            menu.set_placeholder(&placeholder);
        }
        if let Some(parent) = parent {
            menu.set_parent_focus(parent);
        }
        menu.follow(Box::new(move |cx| live(cx).map(|c| rows(c, kind, &on_pick))));
        menu
    });
    cx.subscribe_in(&menu, window, move |t, menu, _: &metor_gpui::motion::Closed, window, cx| {
        on_close(t, menu.entity_id(), window, cx);
    })
    .detach();
    menu.focus_handle(cx).focus(window, cx);
    menu
}

/// Opens `rows` as a menu, at `at` or centered, as [`open`] does: for a page of text rows and
/// commands, such as a commit message and its confirmation, which choices can't hold.
pub fn open_rows<T: 'static>(
    rows: Vec<Box<dyn InspectorRow>>,
    at: Option<Point<Pixels>>,
    on_close: impl Fn(&mut T, EntityId, &mut Window, &mut Context<T>) + 'static,
    window: &mut Window,
    cx: &mut Context<T>,
) -> Entity<Inspector> {
    let parent = window.focused(cx);
    let menu = cx.new(|cx| {
        let mode = at.map_or(InspectorMode::Centered, InspectorMode::Anchored);
        let mut menu = Inspector::new(rows, mode, cx);
        if let Some(parent) = parent {
            menu.set_parent_focus(parent);
        }
        menu
    });
    cx.subscribe_in(&menu, window, move |t, menu, _: &metor_gpui::motion::Closed, window, cx| {
        on_close(t, menu.entity_id(), window, cx);
    })
    .detach();
    menu.focus_handle(cx).focus(window, cx);
    menu
}

/// What floats over a view while a property is being picked: a menu, or the date picker,
/// which is a menu card of its own.
pub enum Overlay {
    Menu(Entity<Inspector>),
    /// The picker, and where the click that opened it was.
    Date(Entity<DatePicker>, Option<Point<Pixels>>),
}

impl Overlay {
    /// The entity, to tell this overlay from one opened since.
    pub fn id(&self) -> EntityId {
        match self {
            Self::Menu(m) => m.entity_id(),
            Self::Date(d, _) => d.entity_id(),
        }
    }

    /// Whether this is the overlay `id` names.
    pub fn is(this: &Option<Self>, id: EntityId) -> bool {
        this.as_ref().is_some_and(|o| o.id() == id)
    }

    /// The overlay: a menu places itself; the date picker opens at its click, or where the
    /// palette does.
    pub fn render(&self, window: &Window, cx: &App) -> AnyElement {
        // The inspector fades itself; the date picker fades in as the menus do.
        let date = |d: &Entity<DatePicker>| crate::views::common::fade_in(("date", d.entity_id()), div().child(d.clone()), cx);
        match self {
            Self::Menu(m) => m.clone().into_any_element(),
            Self::Date(d, Some(at)) => deferred(anchored().position(*at).snap_to_window().child(date(d)))
                .with_priority(1)
                .into_any_element(),
            Self::Date(d, None) => {
                let size = window.viewport_size();
                let centered = div().w(size.width).h(size.height).flex().flex_col().items_center().pt(px(80.0)).child(date(d));
                deferred(anchored().position(point(px(0.0), px(0.0))).child(centered))
                    .with_priority(1)
                    .into_any_element()
            }
        }
    }
}
