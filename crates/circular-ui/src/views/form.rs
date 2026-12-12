//! Pieces of the settings and setup forms: labelled rows, buttons, segmented choices, and
//! [`Form`], a page's text fields with one focus between them.

use gpui::{
    AnyElement, App, ClickEvent, Context, Div, ElementId, FocusHandle, IntoElement, KeyDownEvent,
    SharedString, Stateful, Window, div, prelude::*, px,
};
use metor_gpui::{TextField, TextFieldHost, theme};

/// A page's text fields. One has the keys at a time: the one last clicked.
pub struct Form {
    fields: Vec<TextField>,
    active: usize,
    pub focus: FocusHandle,
}

impl Form {
    /// Fields with these placeholders, all empty.
    pub fn new(placeholders: &[&str], cx: &mut App) -> Self {
        Self {
            fields: placeholders.iter().map(|p| TextField::new(*p, cx)).collect(),
            active: 0,
            focus: cx.focus_handle(),
        }
    }

    pub fn text(&self, ix: usize) -> &str {
        &self.fields[ix].text
    }

    pub fn set(&mut self, ix: usize, text: &str) {
        crate::views::common::fill(&mut self.fields[ix], text);
    }

    pub fn active_field(&mut self) -> &mut TextField {
        &mut self.fields[self.active]
    }

    /// Gives `ix` the keys.
    pub fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut App) {
        self.active = ix;
        self.focus.focus(window, cx);
    }

    /// Types `event` into the active field. Returns whether it changed anything.
    pub fn key(&mut self, event: &KeyDownEvent, cx: &mut App) -> bool {
        if event.keystroke.key == "tab" {
            self.active = (self.active + 1) % self.fields.len().max(1);
            return true;
        }
        self.fields[self.active].handle_key_down(event, cx)
    }

    /// Field `ix` as a bordered input, active when it has the keys. `editable` false shows
    /// the text read-only, for members on admin settings.
    pub fn input<V: TextFieldHost + 'static>(
        &self,
        ix: usize,
        editable: bool,
        window: &Window,
        cx: &mut Context<V>,
        activate: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
    ) -> Stateful<Div> {
        let theme = theme(cx);
        let active = editable && self.active == ix && self.focus.is_focused(window);
        let field = &self.fields[ix];
        div()
            .id(("form-field", ix))
            .w(px(320.0))
            .h(px(28.0))
            .px(px(8.0))
            .flex()
            .items_center()
            .rounded(px(4.0))
            .border_1()
            .border_color(if active { theme.control_active } else { theme.border_primary })
            .bg(if editable { theme.bg_secondary } else { theme.bg_primary })
            .when(editable, |d| {
                d.cursor_text()
                    .on_click(cx.listener(move |v, _, window, cx| activate(v, window, cx)))
            })
            .child(if active {
                field.input_element(&self.focus, cx.entity().downgrade()).into_any_element()
            } else {
                field.element().into_any_element()
            })
    }
}

/// A section heading.
pub fn heading(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .mt(px(18.0))
        .mb(px(8.0))
        .text_size(px(13.0))
        .text_color(theme(cx).text_primary)
        .child(text.into())
}

/// A line of explanation under a heading.
pub fn note(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .mb(px(8.0))
        .max_w(px(640.0))
        .text_size(px(12.0))
        .text_color(theme(cx).text_tertiary)
        .child(text.into())
}

/// A label and its control, side by side.
pub fn row(label: impl Into<SharedString>, control: impl IntoElement, cx: &App) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .min_h(px(32.0))
        .child(
            div()
                .w(px(160.0))
                .flex_none()
                .text_color(theme(cx).text_secondary)
                .child(label.into()),
        )
        .child(control)
}

/// A button. `primary` fills it in the accent color; `enabled` false greys it out.
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    primary: bool,
    enabled: bool,
    cx: &App,
) -> Stateful<Div> {
    let theme = theme(cx);
    div()
        .id(id)
        .h(px(28.0))
        .px(px(12.0))
        .flex()
        .flex_none()
        .items_center()
        .rounded(px(4.0))
        .border_1()
        .border_color(if primary { theme.control_active } else { theme.border_primary })
        .bg(if primary { theme.selection_bg } else { theme.bg_elevated })
        .text_color(if enabled { theme.text_primary } else { theme.text_tertiary })
        .when(enabled, |b| b.cursor_pointer().hover(|s| s.bg(theme.selection_bg)))
        .child(label.into())
}

/// One choice of several, as a row of pills with the chosen one lit.
pub fn choice(
    id: &'static str,
    labels: &[&str],
    chosen: Option<usize>,
    enabled: bool,
    cx: &App,
    on_pick: impl Fn(usize, &ClickEvent, &mut Window, &mut App) + Clone + 'static,
) -> AnyElement {
    let theme = theme(cx);
    let pills = labels.iter().enumerate().map(|(ix, label)| {
        let on = chosen == Some(ix);
        let pick = on_pick.clone();
        div()
            .id((id, ix))
            .h(px(24.0))
            .px(px(10.0))
            .flex()
            .items_center()
            .rounded(px(4.0))
            .border_1()
            .border_color(if on { theme.control_active } else { theme.border_primary })
            .bg(if on { theme.selection_bg } else { theme.bg_primary })
            .text_size(px(11.0))
            .text_color(if on { theme.text_primary } else { theme.text_secondary })
            .when(enabled, |p| {
                p.cursor_pointer()
                    .on_click(move |event, window, cx| pick(ix, event, window, cx))
            })
            .child(label.to_string())
    });
    div().flex().flex_row().flex_wrap().gap(px(4.0)).children(pills).into_any_element()
}
