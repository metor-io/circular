//! Account settings (`/settings`, plan 07 §9.1): appearance, timestamps and sessions, all
//! kept in this browser except the sessions.

use circular_types::api::SessionInfo;
use circular_types::auth::ClientKind;
use gpui::{App, Context, IntoElement, Render, Task, Window, div, prelude::*, px};
use metor_gpui::{Icon, StateTone, Theme, theme, themes};

use crate::views::common::TEXT;
use crate::platform;
use crate::session::Session;
use crate::settings::Settings;
use crate::views::form::{button, card, choice, danger_button, heading, note, row};
use crate::views::issue::ago;

/// Four of a theme's colors, side by side: background, text, active accent and success.
fn swatch(palette: &Theme) -> gpui::Div {
    [
        palette.bg_primary,
        palette.text_primary,
        palette.state_color(StateTone::Active),
        palette.state_color(StateTone::Success),
    ]
    .into_iter()
    .fold(
        div()
            .flex()
            .flex_row()
            .flex_none()
            .rounded(px(2.0))
            .overflow_hidden()
            .border_1()
            .border_color(palette.border_primary),
        |row, color| row.child(div().size(px(10.0)).bg(color)),
    )
}

/// The account page.
pub struct AccountPage {
    sessions: Option<Result<Vec<SessionInfo>, String>>,
    /// How many times the theme menu has opened, keying its entrance, while it is open.
    theme_menu: Option<usize>,
    theme_menus: usize,
    _load: Option<Task<()>>,
}

impl AccountPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut page = Self {
            sessions: None,
            theme_menu: None,
            theme_menus: 0,
            _load: None,
        };
        page.load(cx);
        page
    }

    /// Opens the theme menu, or closes it and puts back the saved theme.
    fn toggle_theme_menu(&mut self, cx: &mut Context<Self>) {
        if self.theme_menu.take().is_some() {
            Self::preview(None, cx);
        } else {
            self.theme_menus += 1;
            self.theme_menu = Some(self.theme_menus);
        }
        cx.notify();
    }

    /// Shows theme `name` without saving it, or the saved theme again with `None`.
    fn preview(name: Option<&str>, cx: &mut App) {
        let saved = Settings::get(cx).theme.clone();
        let name = name.unwrap_or(&saved);
        if let Some(palette) = themes(cx).into_iter().find(|t| t.name.as_ref() == name) {
            metor_gpui::set_theme(cx, palette);
            cx.refresh_windows();
        }
    }

    /// The theme dropdown, matching metor-ci's (D225): current theme and 4-color swatch, opening
    /// a menu that live-previews each palette on hover.
    fn theme_select(&self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = theme(cx);
        let saved = Settings::get(cx).theme.clone();
        let current = themes(cx)
            .into_iter()
            .find(|t| t.name.as_ref() == saved)
            .unwrap_or_else(|| theme.clone());
        let trigger = button("theme-select", "", false, true, cx)
            .gap(px(8.0))
            .child(swatch(&current))
            .child(current.name.clone())
            .child(Icon::ChevronDown.svg(10.0, theme.text_tertiary))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_theme_menu(cx)));
        let menu = self.theme_menu.map(|opened| {
            let items = themes(cx).into_iter().enumerate().map(|(ix, palette)| {
                let name = palette.name.to_string();
                let on = name == saved;
                let hovered = name.clone();
                metor_gpui::row::row_base(ix, on, cx)
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(if on { theme.text_primary } else { theme.text_secondary })
                            .child(palette.name.clone()),
                    )
                    .child(div().flex_none().child(swatch(&palette)))
                    .on_hover(move |inside, _, cx| {
                        if *inside {
                            Self::preview(Some(&hovered), cx);
                        }
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let name = name.clone();
                        Settings::update(cx, |s| s.theme = name);
                        this.theme_menu = None;
                        cx.notify();
                    }))
            });
            let card = metor_gpui::menu::menu_card(cx)
                .id("theme-menu")
                .occlude()
                .on_hover(|inside, _, cx| {
                    if !*inside {
                        Self::preview(None, cx);
                    }
                })
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    if this.theme_menu.take().is_some() {
                        Self::preview(None, cx);
                        cx.notify();
                    }
                }))
                .children(items);
            metor_gpui::menu::floating(("theme-menu-fade", opened), None, gpui::Anchor::TopLeft, card, cx)
        });
        div().relative().child(trigger).children(menu)
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(client) = Session::get(cx).client().cloned() else {
            return;
        };
        self._load = Some(cx.spawn(async move |page, cx| {
            let result = client.sessions().await;
            if let Err(e) = &result
                && cx.update(|cx| Session::expire(e, cx))
            {
                return;
            }
            let _ = page.update(cx, |page, cx| {
                page.sessions = Some(result.map_err(|e| e.to_string()));
                cx.notify();
            });
        }));
    }

    /// Ends the sessions in `ids`, then reads the list again.
    fn end(&mut self, ids: Vec<circular_types::SessionId>, cx: &mut Context<Self>) {
        let Some(client) = Session::get(cx).client().cloned() else {
            return;
        };
        cx.spawn(async move |page, cx| {
            for id in ids {
                let _ = client.end_session(&id).await;
            }
            let _ = page.update(cx, |page, cx| page.load(cx));
        })
        .detach();
    }

    /// The text for when something happened, as the timestamp setting says.
    pub fn when(at: chrono::DateTime<chrono::Utc>, cx: &App) -> String {
        if Settings::get(cx).absolute_times {
            at.format("%b %-d, %Y %H:%M UTC").to_string()
        } else {
            ago(at, platform::now())
        }
    }
}

impl Render for AccountPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let settings = Settings::get(cx).clone();
        let login = Session::get(cx).me.as_ref().map(|m| m.login.clone()).unwrap_or_default();
        let themes = self.theme_select(cx);
        let motion = choice(
            "motion",
            &["Full", "Reduced"],
            Some(usize::from(settings.reduced_motion)),
            true,
            cx,
            |ix, _, cx| Settings::update(cx, |s| s.reduced_motion = ix == 1),
        );
        let times = choice(
            "times",
            &["Relative", "Absolute"],
            Some(usize::from(settings.absolute_times)),
            true,
            cx,
            |ix, _, cx| Settings::update(cx, |s| s.absolute_times = ix == 1),
        );
        let spelling = choice(
            "spelling",
            &["On", "Off"],
            Some(usize::from(!settings.spell_check)),
            true,
            cx,
            |ix, _, cx| Settings::update(cx, |s| s.spell_check = ix == 0),
        );
        let added = settings.dictionary.len();
        let dictionary = (added > 0).then(|| {
            let words = if added == 1 { "1 added word".to_owned() } else { format!("{added} added words") };
            row(
                words,
                button("clear-dictionary", "Clear", false, true, cx).on_click(|_, _, cx| Settings::update(cx, |s| s.dictionary.clear())),
                cx,
            )
        });
        let mut sessions = div().flex().flex_col().gap(px(4.0));
        match &self.sessions {
            None => sessions = sessions.child(note("Loading…", cx)),
            Some(Err(e)) => sessions = sessions.child(note(format!("Couldn't read your sessions: {e}"), cx)),
            Some(Ok(list)) => {
                for (n, s) in list.iter().enumerate() {
                    let kind = match s.client {
                        ClientKind::Web => "Browser",
                        ClientKind::Native => "App or CLI",
                    };
                    let id = s.id.clone();
                    let line = format!(
                        "{kind} · signed in {} · last seen {}",
                        Self::when(s.signed_in_at, cx),
                        Self::when(s.last_seen_at, cx)
                    );
                    sessions = sessions.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(12.0))
                            .min_h(px(30.0))
                            .child(div().w(px(460.0)).text_color(theme.text_secondary).child(line))
                            .child(if s.current {
                                div().text_color(theme.text_tertiary).child("This session").into_any_element()
                            } else {
                                button(("end-session", n), "Sign out", false, true, cx)
                                    .on_click(cx.listener(move |page, _, _, cx| page.end(vec![id.clone()], cx)))
                                    .into_any_element()
                            }),
                    );
                }
                let others: Vec<_> = list.iter().filter(|s| !s.current).map(|s| s.id.clone()).collect();
                if !others.is_empty() {
                    sessions = sessions.child(
                        div().flex().pt(px(4.0)).child(
                            danger_button("end-others", "Sign out everywhere else", true, cx)
                                .on_click(cx.listener(move |page, _, _, cx| page.end(others.clone(), cx))),
                        ),
                    );
                }
            }
        }
        div()
            .id("account")
            .size_full()
            .overflow_y_scroll()
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(16.0))
            .text_size(px(TEXT))
            .child(
                card(cx)
                    .child(heading("Appearance", cx))
                    .child(row("Theme", themes, cx))
                    .child(row("Motion", motion, cx))
                    .child(row("Timestamps", times, cx))
                    .child(note("These are kept in this browser.", cx)),
            )
            .child(
                card(cx)
                    .child(heading("Writing", cx))
                    .child(row("Spell check", spelling, cx))
                    .children(dictionary),
            )
            .child(
                card(cx)
                    .child(heading("Sessions", cx))
                    .child(sessions),
            )
            .child(
                card(cx)
                    .child(heading("Account", cx))
                    .child(row(
                        format!("Signed in as {login}"),
                        button("sign-out", "Sign out", false, true, cx).on_click(|_, _, cx| {
                            let client = Session::get(cx).client().cloned();
                            cx.update_global::<Session, _>(|s, _| s.sign_out());
                            if let Some(client) = client {
                                // Ends the session on the server too; the local token is gone either way.
                                cx.spawn(async move |_| {
                                    let _ = client.sign_out().await;
                                })
                                .detach();
                            }
                        }),
                        cx,
                    )),
            )
    }
}
