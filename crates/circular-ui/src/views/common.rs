//! Small pieces the list, the issue view and the pickers share: status and priority icons,
//! GitHub colors, dates.

use chrono::NaiveDate;
use circular_types::{Priority, StatusCategory};
use gpui::{Div, Hsla, IntoElement, Styled, div, prelude::*, px};
use std::rc::Rc;

use gpui::{Animation, AnimationExt, AnyElement, App, ElementId, InteractiveElement, SharedString, Stateful, Window};
use metor_gpui::button::{icon_button, pressable};
use metor_gpui::row::{PILL_RADIUS, accent_pill};
use metor_gpui::{CONTROL_HEIGHT, CONTROL_RADIUS, Icon, Switch, Theme, TooltipText, theme};

/// A Project option color, by GitHub's name, as a color.
pub fn option_color(name: &str) -> Hsla {
    let hex = match name {
        "GRAY" => 0x8b949e,
        "BLUE" => 0x4493f8,
        "GREEN" => 0x3fb950,
        "YELLOW" => 0xd29922,
        "ORANGE" => 0xdb6d28,
        "RED" => 0xf85149,
        "PINK" => 0xdb61a2,
        "PURPLE" => 0xab7df8,
        _ => 0x8b949e,
    };
    gpui::rgb(hex).into()
}

/// A label's hex color, as GitHub sends it (no `#`).
pub fn hex_color(hex: &str) -> Hsla {
    let n = u32::from_str_radix(hex.trim_start_matches('#'), 16).unwrap_or(0x8b949e);
    gpui::rgb(n).into()
}

/// A status's badge: a rounded square tinted with the status's color, as metor-ci draws job
/// states. Backlog is an empty dashed square; the others carry metor-ci's state icons, so
/// unstarted reads as queued, started as running, done as passed and canceled as cancelled.
pub fn status_icon(category: Option<StatusCategory>, color: Hsla, size: f32) -> Div {
    let badge = div()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(size))
        .rounded(px(size * 0.2));
    let icon = match category {
        None | Some(StatusCategory::Backlog) => {
            return badge.border_1().border_dashed().border_color(color);
        }
        Some(StatusCategory::Unstarted) => Icon::Pause,
        Some(StatusCategory::Started) => Icon::Play,
        Some(StatusCategory::Done) => Icon::Check,
        Some(StatusCategory::Canceled) => Icon::Cancel,
    };
    badge.bg(Theme::dim(color, 0.25)).child(icon.svg(size * 0.6, color))
}

/// A priority's icon: three bars filled to its level, or an exclamation mark for urgent.
pub fn priority_icon(priority: Option<Priority>, theme: &Theme) -> Div {
    let size = px(14.0);
    if priority == Some(Priority::Urgent) {
        return div()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .size(size)
            .rounded(px(3.0))
            .bg(gpui::rgb(0xdb6d28))
            .text_size(px(SMALL))
            .text_color(gpui::black())
            .child("!");
    }
    let level = match priority {
        Some(Priority::High) => 3,
        Some(Priority::Medium) => 2,
        Some(Priority::Low) => 1,
        _ => 0,
    };
    let bars = (1..=3).map(|n| {
        let color = if n <= level {
            theme.text_secondary
        } else {
            Theme::dim(theme.text_tertiary, 0.35)
        };
        div().w(px(3.0)).h(px(3.0 + 3.0 * n as f32)).rounded(px(1.0)).bg(color)
    });
    div()
        .flex_none()
        .flex()
        .flex_row()
        .items_end()
        .justify_center()
        .gap(px(1.5))
        .size(size)
        .when(level == 0, |d| {
            d.items_center()
                .child(div().w(px(10.0)).h(px(1.5)).bg(theme.text_tertiary))
        })
        .when(level > 0, |d| d.children(bars))
}

/// A label pill: a square of the label's color and its name.
pub fn label_pill(name: &str, color: &str, cx: &gpui::App) -> impl IntoElement + use<> {
    let color = hex_color(color);
    accent_pill(Theme::dim(color, 0.6), cx)
        .gap(px(4.0))
        .h(px(18.0))
        .child(div().size(px(6.0)).rounded(px(1.5)).bg(color))
        .child(name.to_string())
}

/// A date as "Dec 12", with the year when it isn't this year's.
pub fn short_date(date: NaiveDate, today: NaiveDate) -> String {
    use chrono::Datelike;
    if date.year() == today.year() {
        date.format("%b %-d").to_string()
    } else {
        date.format("%b %-d %Y").to_string()
    }
}

/// A date as metor-gpui's date picker holds it.
pub fn to_jiff(d: NaiveDate) -> jiff::civil::Date {
    use chrono::Datelike;
    jiff::civil::Date::new(d.year() as i16, d.month() as i8, d.day() as i8)
        .unwrap_or(jiff::civil::Date::ZERO)
}

/// A date the date picker picked.
pub fn from_jiff(d: jiff::civil::Date) -> NaiveDate {
    NaiveDate::from_ymd_opt(i32::from(d.year()), d.month() as u32, d.day() as u32).unwrap_or_default()
}

/// Fills `field` with `text`, the cursor after it, for editing what is already there.
pub fn fill(field: &mut metor_gpui::TextField, text: &str) {
    field.set_text(text);
    field.press(text.len(), 1, false);
    field.release();
}

/// A slider between named choices, metor-ci's `selector`: the page's tabs, a list's List/Table
/// switch and the settings' choices. `pick` gets the chosen position.
pub fn selector(
    id: impl Into<ElementId>,
    labels: &[&str],
    chosen: Option<usize>,
    pick: impl Fn(usize, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Stateful<Div> {
    let labels = labels.iter().map(|l| SharedString::from(l.to_string())).collect();
    let theme = theme(cx);
    // Sunk into the header, with the chosen option raised as a selected sidebar item is, as
    // metor-ci draws it.
    Switch::choice(labels, chosen, CONTROL_HEIGHT - 4.0, cx)
        .fit()
        .track(theme.bg_secondary)
        .knob(theme.bg_primary, theme.text_primary)
        .on_pick(Rc::new(pick))
        .apply(div().id(id), &theme)
}

/// A 22px icon button with a tooltip, as metor-ci's headers draw them. The caller adds the
/// click.
pub fn icon_action(id: impl Into<ElementId>, icon: Icon, tooltip: impl Into<SharedString>, cx: &App) -> Stateful<Div> {
    let theme = theme(cx);
    pressable(
        icon_button(id, icon, theme.text_secondary, gpui::transparent_black(), tooltip, CONTROL_HEIGHT - 6.0),
        &theme,
    )
}

/// The chevron that collapses or expands a column, metor-ci's `collapse_toggle`. The caller
/// adds the click.
pub fn collapse_toggle(id: impl Into<ElementId>, icon: Icon, label: &'static str, cx: &App) -> Stateful<Div> {
    let theme = theme(cx);
    let hover = theme.bg_primary;
    div()
        .id(id)
        .flex_none()
        .size(px(CONTROL_HEIGHT - 6.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(CONTROL_RADIUS))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .tooltip(move |_, cx| TooltipText::build(label.into(), cx))
        .child(icon.svg(12.0, theme.text_secondary))
}

/// A page's top bar, metor-ci's list header: 44px, the title, then `controls` on the right.
pub fn page_bar(title: impl IntoElement, controls: Vec<gpui::AnyElement>, cx: &App) -> Div {
    let theme = theme(cx);
    div()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .h(px(44.0))
        .px(px(16.0))
        .border_b_1()
        .border_color(theme.border_primary)
        .child(div().flex_1().min_w_0().flex().flex_row().items_center().gap(px(6.0)).text_size(px(HEADING)).text_color(theme.text_primary).child(title))
        .children(controls)
}

/// Lets go of `focus` when a press lands outside `el`, so a text field's caret goes away and
/// the app's shortcuts come back (the root takes the keys when nothing has them), as
/// metor-ci's popovers close on a press outside.
pub fn release_outside<E: InteractiveElement>(el: E, focus: &gpui::FocusHandle) -> E {
    let focus = focus.clone();
    el.on_mouse_down_out(move |_, window, cx| {
        if focus.is_focused(window) {
            window.blur(cx);
        }
    })
}

/// Sub-issue progress as Linear shows it: a ring filled to `done` of `total`, and the count, in
/// a pill.
pub fn progress_pill(done: usize, total: usize, cx: &App) -> Div {
    let theme = theme(cx);
    let fraction = if total == 0 { 0.0 } else { done as f32 / total as f32 };
    let (track, fill) = (Theme::dim(theme.text_tertiary, 0.35), theme.control_active);
    let ring = gpui::canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let center = bounds.center();
            let radius = bounds.size.width.min(bounds.size.height) / 2.0 - px(1.5);
            let arc = |from: f32, to: f32| {
                let mut path = gpui::PathBuilder::stroke(px(2.0));
                let steps = ((to - from) * 48.0).ceil().max(1.0) as usize;
                for n in 0..=steps {
                    let t = from + (to - from) * n as f32 / steps as f32;
                    // From twelve o'clock, clockwise.
                    let angle = std::f32::consts::TAU * t - std::f32::consts::FRAC_PI_2;
                    let p = gpui::point(center.x + radius * angle.cos(), center.y + radius * angle.sin());
                    if n == 0 {
                        path.move_to(p);
                    } else {
                        path.line_to(p);
                    }
                }
                path.build().ok()
            };
            if let Some(path) = arc(0.0, 1.0) {
                window.paint_path(path, track);
            }
            if fraction > 0.0
                && let Some(path) = arc(0.0, fraction)
            {
                window.paint_path(path, fill);
            }
        },
    )
    .size(px(14.0));
    div()
        .flex_none()
        .h(px(22.0))
        .px(px(8.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .rounded(px(PILL_RADIUS))
        .border_1()
        .border_color(theme.border_primary)
        .text_size(px(TEXT))
        .text_color(theme.text_secondary)
        .child(ring)
        .child(format!("{done}/{total}"))
}

/// The elbow that joins a nested sub-issue to the parent above it, as Linear draws it.
pub fn elbow(cx: &App) -> Div {
    let theme = theme(cx);
    div()
        .flex_none()
        .w(px(10.0))
        .h(px(12.0))
        .mb(px(10.0))
        .border_l_1()
        .border_b_1()
        .rounded_bl(px(4.0))
        .border_color(theme.border_primary)
}

/// Body text: rows, table cells, buttons, chips, fields and menus. metor-gpui's `LABEL_SIZE`,
/// which the root sets, so most text needs no size of its own.
pub const TEXT: f32 = 12.0;
/// Secondary text: hints, counts, timestamps and pills.
pub const SMALL: f32 = 11.0;
/// Section headings and page-bar titles.
pub const HEADING: f32 = 14.0;
/// An issue's title on its page or peek, and other page titles.
pub const TITLE: f32 = 20.0;
/// A level-one heading in a description, Markdown's `#` (D134).
pub const H1: f32 = 18.0;
/// A level-two heading in a description (D134).
pub const H2: f32 = 16.0;
/// The sizes a description's lines are laid out at: body text, and headings from `H1` down to
/// `TEXT` at level four.
pub const PROSE: metor_gpui::editor::Scale = metor_gpui::editor::Scale {
    text: gpui::px(TEXT),
    headings: [gpui::px(H1), gpui::px(H2), gpui::px(HEADING), gpui::px(TEXT), gpui::px(TEXT), gpui::px(TEXT)],
};
/// The title's line height: what metor's `TextField::font_size` gives it, so the title reads the
/// same shown and edited.
pub const TITLE_LINE: f32 = TITLE * 20.0 / 12.0;

/// A popup that has closed, still drawn where it was while it fades out.
///
/// The owner notes what it shows each frame with [`track`](Self::track), so every way of
/// closing a popup fades it, and draws [`leaving`](Self::leaving) with [`fade_out`].
pub struct Leaving<T> {
    shown: Option<T>,
    leaving: Option<(T, web_time::Instant, usize)>,
    count: usize,
}

impl<T> Default for Leaving<T> {
    fn default() -> Self {
        Self { shown: None, leaving: None, count: 0 }
    }
}

impl<T: Clone + PartialEq> Leaving<T> {
    /// Notes the popup shown this frame. One shown last frame that isn't now starts fading.
    pub fn track(&mut self, now: Option<&T>, cx: &App) {
        if self.shown.as_ref() == now {
            return;
        }
        if let Some(prev) = self.shown.take()
            && metor_gpui::motion::enabled(cx)
        {
            self.count += 1;
            self.leaving = Some((prev, web_time::Instant::now() + metor_gpui::motion::MENU_EXIT, self.count));
        }
        self.shown = now.cloned();
    }

    /// The popup fading out and the id its fade is keyed by, asking for frames until it's gone.
    pub fn leaving(&mut self, window: &Window) -> Option<(T, ElementId)> {
        let (item, until, count) = self.leaving.as_ref()?;
        if web_time::Instant::now() >= *until {
            self.leaving = None;
            return None;
        }
        window.request_animation_frame();
        Some((item.clone(), ("leaving", *count).into()))
    }
}

/// `popup` fading in as it opens. `id` keys the fade: give each opening its own.
pub fn fade_in<E: Styled + IntoElement + 'static>(id: impl Into<ElementId>, popup: E, cx: &App) -> AnyElement {
    if !metor_gpui::motion::enabled(cx) {
        return popup.into_any_element();
    }
    popup
        .with_animation(
            id,
            Animation::new(metor_gpui::motion::PALETTE_ENTER).with_easing(gpui::ease_out_quint()),
            |p, t| p.opacity(t),
        )
        .into_any_element()
}

/// `popup` fading out after it has closed, keyed by the id [`Leaving::leaving`] gives.
pub fn fade_out<E: Styled + IntoElement + 'static>(id: ElementId, popup: E) -> AnyElement {
    popup
        .with_animation(id, Animation::new(metor_gpui::motion::MENU_EXIT), |p, t| p.opacity(1.0 - t))
        .into_any_element()
}

/// A context menu's `card` at `at`, fading in as metor's `floating` draws it, or fading out
/// where it was when `leaving` gives the fade's id.
pub fn float_menu(
    id: &'static str,
    at: gpui::Point<gpui::Pixels>,
    card: impl IntoElement,
    leaving: Option<ElementId>,
    cx: &App,
) -> AnyElement {
    let Some(fade) = leaving else {
        return metor_gpui::menu::floating(id, Some(at), gpui::Anchor::TopLeft, card, cx);
    };
    gpui::deferred(
        gpui::anchored()
            .position(at)
            .anchor(gpui::Anchor::TopLeft)
            .snap_to_window_with_margin(px(8.0))
            .child(fade_out(fade, div().child(card))),
    )
    .with_priority(1)
    .into_any_element()
}

/// A panel's openness, easing from shut (0) to open (1) and back as the setting behind it
/// changes, so the panel slides rather than jumps.
#[derive(Default)]
pub struct Ease {
    fade: Option<metor_gpui::Fade>,
    open: bool,
}

impl Ease {
    /// How open the panel is this frame, now that the setting says `open`. The first frame
    /// settles where the setting is, so nothing slides as a page loads.
    pub fn amount(&mut self, open: bool, window: &Window, cx: &App) -> f32 {
        let target = if open { 1.0 } else { 0.0 };
        let fade = self.fade.get_or_insert_with(|| metor_gpui::Fade::settled(target));
        if open != self.open {
            if open {
                fade.enter(metor_gpui::motion::SECTION_SLIDE);
            } else {
                fade.exit(metor_gpui::motion::SECTION_SLIDE);
            }
        }
        self.open = open;
        fade.opacity(window, cx)
    }
}

/// Keeps a key a text field took from reaching the root's shortcuts, except paste: a browser
/// fires its paste event, which is the only way to read the clipboard there, only if the key
/// goes on unhandled.
pub fn hold_key(event: &gpui::KeyDownEvent, cx: &mut gpui::App) {
    let ks = &event.keystroke;
    if !(ks.key == "v" && metor_gpui::primary_modifier(&ks.modifiers)) {
        cx.stop_propagation();
    }
}

/// The mark on a row whose document has unsaved changes (plan 13 §8): a small square in the
/// draft color, naming who made them on hover.
pub fn draft_mark(replica: &circular_client::Replica, doc: &circular_types::Object<circular_types::live::Doc>, theme: &metor_gpui::Theme) -> Option<AnyElement> {
    let session = doc.spec.session.as_ref().filter(|s| s.dirty_since.is_some())?;
    let names: Vec<String> = session
        .contributors
        .iter()
        .map(|u| replica.users.get(u).map_or_else(|| "someone".to_owned(), |u| u.spec.login.clone()))
        .collect();
    let tip = gpui::SharedString::from(match names.as_slice() {
        [] => "Unsaved changes".to_owned(),
        [one] => format!("Unsaved changes by {one}"),
        [rest @ .., last] => format!("Unsaved changes by {} and {last}", rest.join(", ")),
    });
    Some(
        div()
            .id(gpui::SharedString::from(format!("draft-{}", doc.id)))
            .flex_none()
            .size(px(7.0))
            .rounded(px(2.0))
            .bg(theme.state_color(metor_gpui::StateTone::Queued))
            .tooltip(move |_, cx| metor_gpui::TooltipText::build(tip.clone(), cx))
            .into_any_element(),
    )
}
