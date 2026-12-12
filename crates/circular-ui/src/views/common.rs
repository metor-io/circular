//! Small pieces the list, the issue view and the pickers share: status and priority icons,
//! GitHub colors, dates.

use chrono::NaiveDate;
use circular_types::{Priority, StatusCategory};
use gpui::{Div, Hsla, IntoElement, Styled, div, prelude::*, px};
use metor_gpui::{Theme, row::accent_pill};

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

/// A status's icon, in Linear's shapes: a dotted ring for backlog, a ring for unstarted, a
/// half-filled ring for started, a filled disc for done and a crossed disc for canceled.
pub fn status_icon(category: Option<StatusCategory>, color: Hsla, size: f32) -> Div {
    let ring = div()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(size))
        .rounded_full()
        .border_1()
        .border_color(color);
    match category {
        None | Some(StatusCategory::Backlog) => ring.border_dashed(),
        Some(StatusCategory::Unstarted) => ring,
        Some(StatusCategory::Started) => ring.child(div().size(px(size / 2.0)).rounded_full().bg(color)),
        Some(StatusCategory::Done) => ring.bg(color).child(
            div()
                .text_size(px(size * 0.7))
                .line_height(px(size))
                .text_color(gpui::black())
                .child("✓"),
        ),
        Some(StatusCategory::Canceled) => ring.bg(Theme::dim(color, 0.6)).child(
            div()
                .text_size(px(size * 0.7))
                .line_height(px(size))
                .text_color(gpui::black())
                .child("×"),
        ),
    }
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

/// A label pill: a dot of the label's color and its name.
pub fn label_pill(name: &str, color: &str, cx: &gpui::App) -> impl IntoElement + use<> {
    let color = hex_color(color);
    accent_pill(Theme::dim(color, 0.6), cx)
        .gap(px(4.0))
        .h(px(18.0))
        .child(div().size(px(6.0)).rounded_full().bg(color))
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
