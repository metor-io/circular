//! Account settings (`/settings`, plan 07 §9.1): appearance, timestamps and sessions, all
//! kept in this browser except the sessions.

use circular_types::api::SessionInfo;
use circular_types::auth::ClientKind;
use gpui::{App, Context, IntoElement, Render, SharedString, Task, Window, div, prelude::*, px};
use metor_gpui::{ThemeRegistry, theme};

use crate::views::common::TEXT;
use crate::platform;
use crate::session::Session;
use crate::settings::Settings;
use crate::views::form::{button, choice, heading, note, row};
use crate::views::issue::ago;

/// The account page.
pub struct AccountPage {
    sessions: Option<Result<Vec<SessionInfo>, String>>,
    _load: Option<Task<()>>,
}

impl AccountPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut page = Self {
            sessions: None,
            _load: None,
        };
        page.load(cx);
        page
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
        let names: Vec<SharedString> = cx
            .try_global::<ThemeRegistry>()
            .map(|r| r.themes().iter().map(|t| t.name.clone()).collect())
            .unwrap_or_default();
        let labels: Vec<&str> = names.iter().map(|n| n.as_ref()).collect();
        let chosen = names.iter().position(|n| n.as_ref() == settings.theme);
        let themes = choice("theme", &labels, chosen, true, cx, {
            let names = names.clone();
            move |ix, _, cx| {
                let name = names[ix].to_string();
                Settings::update(cx, |s| s.theme = name);
            }
        });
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
                        button("end-others", "Sign out everywhere else", false, true, cx)
                            .on_click(cx.listener(move |page, _, _, cx| page.end(others.clone(), cx))),
                    );
                }
            }
        }
        div()
            .id("account")
            .size_full()
            .overflow_y_scroll()
            .p(px(24.0))
            .flex()
            .flex_col()
            .text_size(px(TEXT))
            .child(heading("Appearance", cx))
            .child(row("Theme", themes, cx))
            .child(row("Motion", motion, cx))
            .child(row("Timestamps", times, cx))
            .child(heading("Writing", cx))
            .child(row("Spell check", spelling, cx))
            .children(dictionary)
            .child(note("These are kept in this browser.", cx))
            .child(heading("Sessions", cx))
            .child(sessions)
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
            ))
    }
}
