//! Small pieces the list, the issue view and the pickers share: status and priority icons,
//! GitHub colors, dates.

use chrono::NaiveDate;
use circular_types::{Priority, StatusCategory};
use gpui::{Div, Hsla, IntoElement, Styled, div, prelude::*, px};
use std::rc::Rc;

use gpui::{App, ElementId, InteractiveElement, SharedString, Stateful, Window};
use metor_gpui::button::{icon_button, pressable};
use metor_gpui::{CONTROL_HEIGHT, CONTROL_RADIUS, Icon, Switch, Theme, TooltipText, row::accent_pill, theme};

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
            .text_size(px(10.0))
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
    Switch::choice(labels, chosen, CONTROL_HEIGHT - 4.0, cx)
        .fit()
        .on_pick(Rc::new(pick))
        .apply(div().id(id), &theme(cx))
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
        .child(div().flex_1().min_w_0().flex().flex_row().items_center().gap(px(6.0)).text_size(px(15.0)).text_color(theme.text_primary).child(title))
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
