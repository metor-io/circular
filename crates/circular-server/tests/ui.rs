//! The GUI (plan 07 §12) against the real API over `FakeGitHub`.
//!
//! The server runs on the test's tokio runtime. The gpui app runs on a blocking thread with that
//! runtime entered, so the client's sockets work while gpui's test scheduler polls the app's
//! tasks, as metor-ci's harness. Tests wait for the app to catch up with [`Ui::wait`].

mod support;

use std::time::{Duration, Instant};

use circular_client::Client;
use circular_types::api::UpdateWorkspace;
use circular_ui::app::{Root, navigate};
use circular_ui::platform;
use circular_ui::route::Route;
use circular_ui::session::Session;
use circular_ui::settings::Settings;
use circular_ui::layout::Row;
use circular_ui::workspace::Status;
use circular_types::IssueId;
use metor_gpui::Toasts;
use gpui::{BorrowAppContext, TestAppContext, WindowHandle};
use sqlx::PgPool;
use support::*;
use tokio::runtime::Handle;

/// The app, the server's test environment and the runtime it runs on.
struct Ui {
    cx: TestAppContext,
    env: Env,
    runtime: Handle,
}

impl Ui {
    /// Runs `body` with the environment and an app whose session is `who`'s (`None`: signed
    /// out), starting at `location`.
    async fn run(
        pool: PgPool,
        location: &str,
        who: fn(&Env) -> Option<Client>,
        body: impl FnOnce(&mut Ui) + Send + 'static,
    ) {
        let env = Env::new(pool).await;
        let runtime = Handle::current();
        let location = location.to_string();
        tokio::task::spawn_blocking(move || {
            let _entered = runtime.enter();
            let cx = TestAppContext::single();
            cx.executor().allow_parking();
            platform::replace(&location);
            let session = who(&env).map_or_else(
                || Session::new(Client::new(env.base.clone())),
                Session::with_client,
            );
            cx.update(|cx| {
                circular_ui::init(cx);
                cx.set_global(session);
            });
            let mut ui = Ui { cx, env, runtime };
            body(&mut ui);
        })
        .await
        .expect("test body");
    }

    fn open(&mut self) -> WindowHandle<Root> {
        self.cx.add_window(Root::new)
    }

    fn block<T>(&self, future: impl Future<Output = T>) -> T {
        self.runtime.block_on(future)
    }

    /// Lets the app run until `done` holds, failing after 10 seconds.
    fn wait(&mut self, what: &str, mut done: impl FnMut(&mut TestAppContext) -> bool) {
        let deadline = Instant::now() + WAIT;
        loop {
            self.cx.run_until_parked();
            if done(&mut self.cx) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
            // Timers run on the test executor's clock, which moves only when told.
            self.cx.executor().advance_clock(Duration::from_millis(50));
        }
    }

    fn route(&mut self, w: WindowHandle<Root>) -> Route {
        w.read_with(&self.cx, |root, _| root.route().clone()).unwrap()
    }

    /// Waits for the open workspace to be live, and returns how many issues it holds.
    fn live(&mut self, w: WindowHandle<Root>) -> usize {
        let mut count = 0;
        self.wait("the workspace to be live", |cx| {
            w.read_with(cx, |root, cx| {
                root.workspace().is_some_and(|ws| {
                    let ws = ws.read(cx);
                    count = ws.replica.issues.len();
                    ws.status == Status::Live
                })
            })
            .unwrap()
        });
        count
    }

    fn titles(&mut self, w: WindowHandle<Root>) -> Vec<String> {
        w.read_with(&self.cx, |root, cx| {
            let ws = root.workspace().unwrap().read(cx);
            let mut t: Vec<_> = ws.replica.issues.values().map(|i| i.spec.title.clone()).collect();
            t.sort();
            t
        })
        .unwrap()
    }
}

fn alice(env: &Env) -> Option<Client> {
    Some(env.alice.clone())
}

fn nobody(_: &Env) -> Option<Client> {
    None
}

#[sqlx::test(migrations = false)]
async fn db_ui_frame_follows_the_workspace(pool: PgPool) {
    Ui::run(pool, "/", alice, |ui| {
        let w = ui.open();
        // `/` opens the only workspace.
        ui.wait("the redirect", |cx| {
            w.read_with(cx, |root, _| matches!(root.route(), Route::Issues { .. }))
                .unwrap()
        });
        assert_eq!(ui.route(w).to_string(), "/metor/issues");
        assert_eq!(platform::location(), "/metor/issues");
        assert_eq!(ui.live(w), 2);
        assert_eq!(platform::title(), "Issues · Metor");

        // A webhook's change reaches the replica through the watch.
        ui.env.gh.edit_issue(&ui.env.i1.0, "First, renamed", "Body");
        let issue = ui.env.i1.0.clone();
        let runtime = ui.runtime.clone();
        runtime.block_on(async {
            ui.env.edit_issue(&issue).await;
            ui.env.sync.drain().await.unwrap();
        });
        ui.wait("the renamed issue", |cx| {
            w.read_with(cx, |root, cx| {
                root.workspace().unwrap().read(cx).replica.issues.values().any(|i| i.spec.title == "First, renamed")
            })
            .unwrap()
        });
        assert_eq!(ui.titles(w), ["First, renamed", "Second"]);

        // A former slug redirects to the current one, keeping the page.
        let rename = UpdateWorkspace {
            slug: Some("metor-io".parse().unwrap()),
            ..Default::default()
        };
        ui.block(ui.env.root.update_workspace(&ui.env.ws, &rename)).unwrap();
        // The app learns of the rename from /me, which a page load fetches.
        w.update(&mut ui.cx, |_, window, _| window.remove_window()).unwrap();
        ui.cx.update(|cx| cx.update_global::<Session, _>(|s, _| s.me = None));
        platform::replace("/metor/issue/metor-io/ci/2");
        let w2 = ui.open();
        ui.wait("the former slug's redirect", |cx| {
            w2.read_with(cx, |root, _| root.route().to_string() == "/metor-io/issue/metor-io/ci/2")
                .unwrap()
        });
        assert_eq!(platform::location(), "/metor-io/issue/metor-io/ci/2");
        assert_eq!(platform::title(), "ci#2 · Metor");

        // Navigating keeps history; an unknown slug opens nothing.
        ui.cx.update(|cx| navigate(Route::from("/nope/issues"), cx));
        ui.wait("the unknown slug", |cx| {
            w2.read_with(cx, |root, _| root.workspace().is_none()).unwrap()
        });
        assert_eq!(platform::location(), "/nope/issues");
    })
    .await;
}

#[sqlx::test(migrations = false)]
async fn db_ui_sign_in_and_expiry(pool: PgPool) {
    Ui::run(pool, "/metor/my-issues", nobody, |ui| {
        let w = ui.open();
        assert!(!ui.cx.read(|cx| Session::get(cx).is_signed_in()));
        // The sign-in button leaves for the server's login, coming back to this page.
        ui.cx.update(|cx| {
            cx.update_global::<Session, _>(|s, _| s.begin_sign_in("/metor/my-issues"));
        });
        let login: url::Url = platform::opened().last().unwrap().parse().unwrap();
        assert_eq!(login.path(), "/auth/github/login");
        assert_eq!(param(&login, "return_to").as_deref(), Some("/metor/my-issues"));

        // Follow it as the browser would, as alice.
        let alice = ui.env.alice_id.clone();
        let back = ui.block(async {
            let http = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap();
            let r = http.get(login).send().await.unwrap();
            let authorize = location(&r);
            let code = ui.env.gh.authorize(&alice, &authorize);
            let mut callback = ui.env.base.join("auth/github/callback").unwrap();
            callback
                .query_pairs_mut()
                .append_pair("state", &param(&authorize, "state").unwrap())
                .append_pair("code", &code);
            location(&http.get(callback).send().await.unwrap())
        });
        w.update(&mut ui.cx, |_, window, _| window.remove_window()).unwrap();
        platform::replace(&format!("{}?{}", back.path(), back.query().unwrap()));
        let w = ui.open();
        // The code is exchanged, dropped from the URL, and the page shown.
        ui.wait("the handoff", |cx| cx.read(|cx| Session::get(cx).me.is_some()));
        assert_eq!(platform::location(), "/metor/my-issues");
        assert_eq!(ui.live(w), 2);
        // The verifier was used once.
        assert_eq!(Session::take_verifier(), None);

        // Ending the session server-side signs the app out at its next call, keeping the page.
        let client = ui.cx.read(|cx| Session::get(cx).client().cloned()).unwrap();
        ui.block(client.sign_out()).unwrap();
        ui.cx.update(|cx| {
            cx.update_global::<Session, _>(|s, _| s.me = None);
            navigate(Route::from("/metor/issues"), cx);
        });
        // A new window reloads /me, which now fails with 401.
        let w2 = ui.open();
        ui.wait("the sign-out", |cx| cx.read(|cx| !Session::get(cx).is_signed_in()));
        let notice = ui.cx.read(|cx| Session::get(cx).notice.clone());
        assert_eq!(notice.as_deref(), Some("Your session ended. Sign in again."));
        assert_eq!(ui.route(w2).to_string(), "/metor/issues");
    })
    .await;
}

impl Ui {
    /// The list's rows: `# label count` for headers, the issue id for items.
    fn rows(&mut self, w: WindowHandle<Root>) -> Vec<String> {
        w.read_with(&self.cx, |root, cx| {
            let Some(list) = root.list() else {
                return Vec::new();
            };
            list.read(cx)
                .rows()
                .iter()
                .map(|r| match r {
                    Row::Header { label, count, .. } => format!("# {label} {count}"),
                    Row::Item { issue, .. } => issue.to_string(),
                })
                .collect()
        })
        .unwrap()
    }

    fn wait_rows(&mut self, w: WindowHandle<Root>, want: &[&str]) {
        let deadline = Instant::now() + WAIT;
        loop {
            self.cx.run_until_parked();
            let last = self.rows(w);
            if last == want {
                return;
            }
            assert!(Instant::now() < deadline, "rows stayed {last:?}, wanted {want:?}");
            std::thread::sleep(Duration::from_millis(10));
            self.cx.executor().advance_clock(Duration::from_millis(50));
        }
    }

    fn keys(&mut self, w: WindowHandle<Root>, keys: &str) {
        self.cx.simulate_keystrokes(w.into(), keys);
    }

    fn toast(&mut self, text: &str) {
        let deadline = Instant::now() + WAIT;
        loop {
            self.cx.run_until_parked();
            let shown: Vec<String> =
                self.cx.read(|cx| Toasts::items(cx).iter().map(|t| t.message.to_string()).collect());
            if shown.iter().any(|m| m.contains(text)) {
                return;
            }
            assert!(Instant::now() < deadline, "no toast saying {text:?} among {shown:?}");
            std::thread::sleep(Duration::from_millis(10));
            self.cx.executor().advance_clock(Duration::from_millis(50));
        }
    }

    /// Waits for a write job to reach the replica: a bulk edit shows before its request lands.
    fn wait_job(&mut self, w: WindowHandle<Root>) {
        let deadline = Instant::now() + WAIT;
        loop {
            self.cx.run_until_parked();
            let any = w
                .read_with(&self.cx, |root, cx| !root.workspace().unwrap().read(cx).replica.jobs.is_empty())
                .unwrap();
            if any {
                return;
            }
            assert!(Instant::now() < deadline, "no write job arrived");
            std::thread::sleep(Duration::from_millis(10));
            self.cx.executor().advance_clock(Duration::from_millis(50));
        }
    }

    fn pending_empty(&mut self, w: WindowHandle<Root>) -> bool {
        w.read_with(&self.cx, |root, cx| root.workspace().unwrap().read(cx).pending.is_empty())
            .unwrap()
    }
}

#[sqlx::test(migrations = false)]
async fn db_ui_list_edits_filters_and_searches(pool: PgPool) {
    Ui::run(pool, "/metor/issues?view=all", alice, |ui| {
        let w = ui.open();
        ui.live(w);
        let (i1, i2) = (ui.env.i1.0.clone(), ui.env.i2.0.clone());
        ui.wait_rows(w, &["# No status 2", &i1, &i2]);

        // Display opens its menu from inside the list's own update, as the button does.
        w.update(&mut ui.cx, |root, window, cx| {
            let list = root.list().unwrap().clone();
            list.update(cx, |l, cx| l.open_display(None, window, cx));
        })
        .unwrap();
        ui.keys(w, "escape");

        // S on the focused row: the row moves at once, then the replica confirms.
        ui.keys(w, "s");
        ui.keys(w, "enter");
        ui.wait_rows(w, &["# No status 1", &i2, "# Todo 1", &i1]);
        ui.wait("the edit to land", |cx| {
            w.read_with(cx, |root, cx| {
                let ws = root.workspace().unwrap().read(cx);
                let item = ws.replica.item_of(&IssueId::from(i1.clone())).unwrap();
                item.spec.status.is_some() && ws.pending.is_empty()
            })
            .unwrap()
        });

        // A filter narrows the list locally.
        ui.cx.update(|cx| {
            navigate(
                Route::from("/metor/issues?view=all&q=status%3Atodo"),
                cx,
            )
        });
        ui.wait_rows(w, &["# Todo 1", &i1]);

        // Text goes to the server's search, and shows its order in one group.
        let runtime = ui.runtime.clone();
        runtime.block_on(ui.env.search.index_now()).unwrap();
        ui.cx.update(|cx| navigate(Route::from("/metor/issues?view=all&q=Second"), cx));
        ui.wait_rows(w, &["# Results 1", &i2]);

        // Marking both and setting a status is one bulk job. Both move at once (D103); a toast
        // says when the job is done, and by then the replica holds what it wrote.
        ui.cx.update(|cx| navigate(Route::from("/metor/issues?view=all"), cx));
        ui.wait_rows(w, &["# No status 1", &i2, "# Todo 1", &i1]);
        ui.keys(w, if cfg!(target_os = "macos") { "cmd-a" } else { "ctrl-a" });
        ui.keys(w, "s");
        ui.keys(w, "down enter");
        ui.wait_rows(w, &["# In Progress 2", &i1, &i2]);
        ui.wait_job(w);
        runtime.block_on(async {
            let config = circular_server::sync::JobConfig {
                workers: 1,
                batch: 20,
                pause: Duration::ZERO,
            };
            ui.env.sync.drain_jobs(&ui.env.auth, config).await.unwrap();
        });
        ui.toast("Updated 2 issues");
        ui.wait_rows(w, &["# In Progress 2", &i1, &i2]);
        assert!(ui.pending_empty(w));

        // A refused edit rolls back and says why.
        ui.env.gh.deny_writes(&ui.env.alice_id);
        ui.keys(w, "escape");
        ui.keys(w, "s");
        ui.keys(w, "enter");
        ui.toast("Couldn't save");
        assert!(ui.pending_empty(w));
        ui.wait_rows(w, &["# In Progress 2", &i1, &i2]);
    })
    .await;
}

impl Ui {
    fn peek(&mut self, w: WindowHandle<Root>) -> Option<String> {
        w.read_with(&self.cx, |root, cx| root.peek().map(|p| p.read(cx).issue().to_string()))
            .unwrap()
    }

    fn prose(&mut self, w: WindowHandle<Root>, issue: &str) -> Option<String> {
        w.read_with(&self.cx, |root, cx| {
            let ws = root.workspace().unwrap().read(cx);
            ws.replica.bodies.get(&IssueId::from(issue.to_owned())).map(|(_, p)| p.clone())
        })
        .unwrap()
    }

    fn primary(&mut self, w: WindowHandle<Root>, key: &str) {
        let chord = if cfg!(target_os = "macos") { format!("cmd-{key}") } else { format!("ctrl-{key}") };
        self.keys(w, &chord);
    }
}

#[sqlx::test(migrations = false)]
async fn db_ui_peek_edit_and_create(pool: PgPool) {
    Ui::run(pool, "/metor/issues?view=all", alice, |ui| {
        let w = ui.open();
        ui.live(w);
        let (i1, i2) = (ui.env.i1.0.clone(), ui.env.i2.0.clone());
        ui.wait_rows(w, &["# No status 2", &i1, &i2]);

        // Space peeks at the focused row, J moves the peek along, Space again closes it.
        ui.keys(w, "space");
        assert_eq!(ui.peek(w).as_deref(), Some(i1.as_str()));
        ui.keys(w, "j");
        assert_eq!(ui.peek(w).as_deref(), Some(i2.as_str()));
        ui.keys(w, "k");
        let key = IssueId::from(i1.clone());
        ui.wait("the description to load", |cx| {
            w.read_with(cx, |root, cx| {
                let ws = root.workspace().unwrap().read(cx);
                ws.replica.bodies.contains_key(&key)
            })
            .unwrap_or(false)
        });
        assert_eq!(ui.prose(w, &i1).as_deref(), Some("Body"));

        // Enter opens the focused issue's page, and Back returns to the list.
        ui.keys(w, "enter");
        ui.cx.run_until_parked();
        assert_eq!(ui.route(w).to_string(), "/metor/issue/metor-io/ci/1");
        ui.wait("the issue page", |cx| w.read_with(cx, |root, _| root.issue().is_some()).unwrap());
        platform::back();
        ui.wait_rows(w, &["# No status 2", &i1, &i2]);
        assert_eq!(ui.route(w).to_string(), "/metor/issues?view=all");
        ui.keys(w, "space");
        assert_eq!(ui.peek(w).as_deref(), Some(i1.as_str()));
        ui.wait("the description again", |cx| {
            w.read_with(cx, |root, cx| {
                root.workspace().unwrap().read(cx).replica.bodies.contains_key(&key)
            })
            .unwrap()
        });

        // E edits the live description (plan 13). Leaving the editor keeps the text in the
        // shared draft without saving it to GitHub (D129).
        ui.keys(w, "e");
        ui.cx.simulate_input(w.into(), " and more");
        // Enter starts a new line; Escape leaves.
        ui.keys(w, "enter");
        ui.cx.simulate_input(w.into(), "line two");
        ui.keys(w, "escape");
        assert!(!w.read_with(&ui.cx, |root, cx| root.peek().unwrap().read(cx).is_editing()).unwrap());
        let description = |ui: &mut Ui| {
            w.read_with(&ui.cx, |root, cx| root.peek().unwrap().read(cx).description(cx)).unwrap()
        };
        assert_eq!(description(ui).as_deref(), Some("Body and more\nline two"));
        ui.wait("the unsaved draft", |cx| {
            w.read_with(cx, |root, cx| {
                let ws = root.workspace().unwrap().read(cx);
                ws.replica.doc_of(&key).is_some_and(|d| d.spec.dirty())
            })
            .unwrap()
        });
        assert!(ui.env.gh.issue_json(&i1)["body"].as_str().unwrap_or_default().starts_with("Body\n") || ui.env.gh.issue_json(&i1)["body"] == "Body");

        // GitHub changes it meanwhile: Save merges GitHub's text in and asks to check it, and
        // saving again writes both.
        ui.env.gh.edit_issue(&i1, "First", "Changed on GitHub");
        ui.primary(w, "s");
        ui.wait("the merge", |cx| {
            w.read_with(cx, |root, cx| root.peek().unwrap().read(cx).description(cx)).unwrap().as_deref()
                == Some("Changed on GitHub and more\nline two")
        });
        ui.primary(w, "s");
        let deadline = Instant::now() + WAIT;
        while !ui.env.gh.issue_json(&i1)["body"].as_str().unwrap_or_default().starts_with("Changed on GitHub and more\nline two") {
            assert!(Instant::now() < deadline, "the description never reached GitHub");
            ui.cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
            ui.cx.executor().advance_clock(Duration::from_millis(50));
        }

        // The sub-issue composer: a click on its status opens the menu there, and a pick sets it.
        let peek = w.read_with(&ui.cx, |root, _| root.peek().unwrap().clone()).unwrap();
        w.update(&mut ui.cx, |_, window, cx| peek.update(cx, |v, cx| v.add_sub_issue(window, cx))).unwrap();
        let composer = peek.read_with(&ui.cx, |v, _| v.composer().unwrap().clone());
        let before = composer.read_with(&ui.cx, |m, _| m.values().status.clone());
        let at = gpui::point(gpui::px(300.0), gpui::px(300.0));
        w.update(&mut ui.cx, |_, window, cx| {
            composer.update(cx, |m, cx| m.open(circular_ui::views::fields::Field::Status, Some(at), window, cx))
        })
        .unwrap();
        ui.cx.run_until_parked();
        ui.keys(w, "down enter");
        ui.wait("the composer's status", |cx| composer.read_with(cx, |m, _| m.values().status.clone()) != before);
        ui.keys(w, "escape");
        ui.wait("the composer to close", |cx| peek.read_with(cx, |v, _| v.composer().is_none()));

        // Esc closes the peek; C opens the create modal, and ⌘Enter creates.
        ui.keys(w, "escape");
        assert_eq!(ui.peek(w), None);
        ui.keys(w, "c");
        assert!(w.read_with(&ui.cx, |root, _| root.create_modal().is_some()).unwrap());
        ui.cx.simulate_input(w.into(), "Third");

        // A click on the draft's status opens its menu there, and a pick changes the draft; so
        // does a date from the date picker.
        let modal = w.read_with(&ui.cx, |root, _| root.create_modal().unwrap().clone()).unwrap();
        let status = |ui: &mut Ui| modal.read_with(&ui.cx, |m, _| m.values().status.clone());
        let before = status(ui);
        let at = gpui::point(gpui::px(200.0), gpui::px(200.0));
        w.update(&mut ui.cx, |_, window, cx| {
            modal.update(cx, |m, cx| m.open(circular_ui::views::fields::Field::Status, Some(at), window, cx))
        })
        .unwrap();
        ui.cx.run_until_parked();
        ui.keys(w, "down enter");
        ui.wait("the picked status", |cx| modal.read_with(cx, |m, _| m.values().status.clone()) != before);
        w.update(&mut ui.cx, |_, window, cx| {
            modal.update(cx, |m, cx| m.open(circular_ui::views::fields::Field::Target, Some(at), window, cx))
        })
        .unwrap();
        ui.cx.run_until_parked();
        ui.keys(w, "enter");
        ui.wait("the picked date", |cx| modal.read_with(cx, |m, _| m.values().target.is_some()));
        // The test workspace maps no target field, so clear it again before creating.
        w.update(&mut ui.cx, |_, window, cx| {
            modal.update(cx, |m, cx| m.open(circular_ui::views::fields::Field::Target, Some(at), window, cx))
        })
        .unwrap();
        ui.cx.run_until_parked();
        ui.keys(w, "delete");
        ui.wait("the cleared date", |cx| modal.read_with(cx, |m, _| m.values().target.is_none()));
        ui.wait("the menus to close", |cx| {
            !w.read_with(cx, |root, cx| root.create_modal().unwrap().read(cx).has_overlay()).unwrap()
        });

        ui.primary(w, "enter");
        ui.toast("Created");
        ui.wait("the modal to close", |cx| {
            w.read_with(cx, |root, _| root.create_modal().is_none()).unwrap()
        });
        ui.wait("the new issue in the list", |cx| {
            w.read_with(cx, |root, cx| root.list().unwrap().read(cx).rows().len() == 5)
                .unwrap()
        });
    })
    .await;
}

#[sqlx::test(migrations = false)]
async fn db_ui_keys_palette_chord_and_sheet(pool: PgPool) {
    Ui::run(pool, "/metor/issues?view=all", alice, |ui| {
        let w = ui.open();
        ui.live(w);
        let (i1, i2) = (ui.env.i1.0.clone(), ui.env.i2.0.clone());
        ui.wait_rows(w, &["# No status 2", &i1, &i2]);

        // ⌘K finds an issue by its title and opens it.
        ui.primary(w, "k");
        assert!(w.read_with(&ui.cx, |root, _| root.palette().is_some()).unwrap());
        ui.cx.simulate_input(w.into(), "Second");
        ui.keys(w, "enter");
        ui.cx.run_until_parked();
        assert_eq!(ui.route(w).to_string(), "/metor/issue/metor-io/ci/2");
        ui.wait("the issue page", |cx| {
            w.read_with(cx, |root, _| root.issue().is_some()).unwrap()
        });

        // A `repo#n` jumps straight there.
        ui.primary(w, "k");
        ui.cx.simulate_input(w.into(), "ci#1");
        ui.keys(w, "enter");
        ui.cx.run_until_parked();
        assert_eq!(ui.route(w).to_string(), "/metor/issue/metor-io/ci/1");

        // G then M goes to my issues.
        ui.keys(w, "g m");
        ui.cx.run_until_parked();
        assert_eq!(ui.route(w).to_string(), "/metor/my-issues");

        // ? opens the sheet and Esc closes it.
        ui.keys(w, "?");
        assert!(w.read_with(&ui.cx, |root, _| root.sheet_open()).unwrap());
        ui.keys(w, "escape");
        assert!(!w.read_with(&ui.cx, |root, _| root.sheet_open()).unwrap());
    })
    .await;
}


#[sqlx::test(migrations = false)]
async fn db_ui_search_is_instant_and_completes_filters(pool: PgPool) {
    Ui::run(pool, "/metor/issues?view=all", alice, |ui| {
        let (i1, i2) = (ui.env.i1.0.clone(), ui.env.i2.0.clone());
        let bug = ui.env.gh.add_label(&ui.env.repo, "bug", "d73a4a");
        ui.env.gh.set_people_and_labels(&i1, None, &[], &[&bug], None);
        let rt = ui.runtime.clone();
        rt.block_on(ui.env.edit_issue(&i1));
        ui.block(async {
            ui.env.sync.drain().await.unwrap();
            ui.env.search.index_now().await.unwrap();
        });
        let w = ui.open();
        ui.live(w);
        ui.wait_rows(w, &["# No status 2", &i1, &i2]);
        let bar = w.read_with(&ui.cx, |root, cx| root.list().unwrap().read(cx).bar().clone()).unwrap();

        // Words match titles in the replica as they are typed, before the server answers (D184).
        bar.update(&mut ui.cx, |bar, cx| {
            bar.set_text("Seco", cx);
            assert_eq!(bar.results, Some(vec![IssueId::from(i2.clone())]), "the local hit is there at once");
            assert!(!bar.search().read(cx).answered(), "with the server's answer still to come");
        });
        ui.wait_rows(w, &["# Results 1", &i2]);

        // A word only the bodies have finds nothing locally; the server's hits slot in.
        bar.update(&mut ui.cx, |bar, cx| {
            bar.set_text("body", cx);
            assert_eq!(bar.results, Some(Vec::new()));
        });
        ui.wait("the server's hits", |cx| bar.read_with(cx, |b, _| b.results.as_ref().is_some_and(|r| r.len() == 2)));
        bar.update(&mut ui.cx, |bar, cx| bar.set_text("", cx));
        ui.wait_rows(w, &["# No status 2", &i1, &i2]);

        // `/`, then a key: the bar suggests the label filter, then the replica's labels.
        ui.keys(w, "/");
        ui.cx.simulate_input(w.into(), "lab");
        ui.wait("the key suggestion", |cx| bar.read_with(cx, |b, _| b.suggestions() == ["label:"]));
        ui.keys(w, "tab");
        ui.wait("the label suggestions", |cx| bar.read_with(cx, |b, _| b.text() == "label:" && b.suggestions() == ["none", "bug"]));
        ui.cx.simulate_input(w.into(), "b");
        ui.wait("bug alone", |cx| bar.read_with(cx, |b, _| b.suggestions() == ["bug"]));
        // Enter takes a value; the list filters by it and the route follows.
        ui.keys(w, "enter");
        ui.wait("the label taken", |cx| bar.read_with(cx, |b, _| b.text() == "label:bug " && b.suggestions().is_empty()));
        ui.wait_rows(w, &["# No status 1", &i1]);
        assert_eq!(ui.route(w).to_string(), "/metor/issues?view=all&q=label%3Abug+");
        // Escape closes nothing now, and hands the keys back to the page.
        ui.keys(w, "escape");
        assert!(w.read_with(&ui.cx, |root, cx| root.list().unwrap().read(cx).bar().read(cx).suggestions().is_empty()).unwrap());

        // The palette searches every kind with the same words.
        ui.primary(w, "k");
        ui.cx.simulate_input(w.into(), "Firs");
        ui.keys(w, "enter");
        ui.cx.run_until_parked();
        assert_eq!(ui.route(w).to_string(), "/metor/issue/metor-io/ci/1");
    })
    .await;
}
fn root(env: &Env) -> Option<Client> {
    Some(env.root.clone())
}

#[sqlx::test(migrations = false)]
async fn db_ui_setup_and_settings(pool: PgPool) {
    Ui::run(pool, "/setup", root, |ui| {
        ui.env.gh.add_project(ORG, 2, "Planning", &["Todo", "Doing", "Done"]);
        let w = ui.open();
        ui.wait("the setup page", |cx| {
            w.read_with(cx, |root, _| root.setup_page().is_some()).unwrap()
        });
        let page = w.read_with(&ui.cx, |root, _| root.setup_page().cloned()).unwrap().unwrap();

        // Look up the Project, then create the workspace from what was found.
        ui.cx.update(|cx| {
            page.update(cx, |p, cx| {
                p.set_project(ORG, 2);
                p.look_up(cx);
            })
        });
        ui.wait("the candidate", |cx| {
            cx.read(|cx| {
                let p = page.read(cx);
                assert_eq!(p.error(), None);
                p.candidate().is_some()
            })
        });
        ui.cx.update(|cx| page.update(cx, |p, cx| p.submit(cx)));
        ui.wait("the new workspace", |cx| {
            w.read_with(cx, |root, _| root.route().to_string() == "/planning/issues").unwrap()
        });
        ui.live(w);

        // Rename it in its settings; /me follows.
        ui.cx.update(|cx| navigate(Route::from("/planning/settings"), cx));
        ui.wait("the settings page", |cx| {
            w.read_with(cx, |root, _| root.settings_page().is_some()).unwrap()
        });
        let settings = w.read_with(&ui.cx, |root, _| root.settings_page().cloned()).unwrap().unwrap();
        ui.wait("the settings to load", |cx| {
            w.read_with(cx, |root, cx| root.workspace().unwrap().read(cx).replica.workspace.is_some())
                .unwrap()
        });
        ui.cx.update(|cx| settings.update(cx, |p, cx| p.rename("Plans", cx)));
        ui.wait("the new name", |cx| {
            cx.read(|cx| {
                assert_eq!(settings.read(cx).error(), None);
                Session::get(cx)
                    .me
                    .as_ref()
                    .is_some_and(|me| me.workspaces.iter().any(|w| w.name == "Plans"))
            })
        });

        // The account page lists this session.
        ui.cx.update(|cx| navigate(Route::Account, cx));
        ui.cx.run_until_parked();
        assert_eq!(ui.route(w), Route::Account);
    })
    .await;
}

impl Ui {
    /// The board's columns as `Label: ids`, lanes joined by ` | `.
    fn columns(&mut self, w: WindowHandle<Root>) -> Vec<String> {
        w.read_with(&self.cx, |root, cx| {
            let Some(board) = root.board() else {
                return Vec::new();
            };
            let cells = board.read(cx).cells(cx);
            cells
                .columns
                .iter()
                .enumerate()
                .map(|(col, c)| {
                    let lanes: Vec<String> = (0..cells.cells.len())
                        .map(|lane| cells.cell(lane, col).iter().map(|c| c.issue.to_string()).collect::<Vec<_>>().join(" "))
                        .collect();
                    format!("{}: {}", c.label, lanes.join(" | "))
                })
                .collect()
        })
        .unwrap()
    }

    fn wait_columns(&mut self, w: WindowHandle<Root>, want: &[&str]) {
        let deadline = Instant::now() + WAIT;
        loop {
            self.cx.run_until_parked();
            let last = self.columns(w);
            if last == want {
                return;
            }
            assert!(Instant::now() < deadline, "columns stayed {last:?}, wanted {want:?}");
            std::thread::sleep(Duration::from_millis(10));
            self.cx.executor().advance_clock(Duration::from_millis(50));
        }
    }

    /// Waits until nothing is pending: every write landed and the replica caught up.
    fn wait_settled(&mut self, w: WindowHandle<Root>) {
        self.wait("the writes to land", |cx| {
            w.read_with(cx, |root, cx| root.workspace().unwrap().read(cx).pending.is_empty()).unwrap()
        });
    }
}

#[sqlx::test(migrations = false)]
async fn db_ui_board_moves_and_keys(pool: PgPool) {
    Ui::run(pool, "/metor/issues", alice, |ui| {
        let w = ui.open();
        ui.live(w);
        let (i1, i2) = (ui.env.i1.0.clone(), ui.env.i2.0.clone());

        // G B opens the board: No status holds both, then a column per status.
        ui.keys(w, "g b");
        assert!(matches!(ui.route(w), Route::Board { .. }));
        let both = format!("No status: {i1} {i2}");
        ui.wait_columns(w, &[&both, "Todo: ", "In Progress: ", "Done: "]);

        // The first card starts focused; ⌥→ moves it a column, at once, then for real.
        ui.keys(w, "alt-right");
        let todo = format!("Todo: {i1}");
        let rest = format!("No status: {i2}");
        ui.wait_columns(w, &[&rest, &todo, "In Progress: ", "Done: "]);
        ui.wait_settled(w);
        ui.wait_columns(w, &[&rest, &todo, "In Progress: ", "Done: "]);

        // A drop above `i1` sets the status and the position in one write. No status empties,
        // so its column goes.
        let drop = circular_ui::board::Drop { cards: vec![IssueId::from(i2.clone())], lane: 0, column: 1, slot: 0 };
        w.update(&mut ui.cx, |root, _, cx| {
            root.board().unwrap().clone().update(cx, |b, cx| b.drop(&drop, false, cx));
        })
        .unwrap();
        let ordered = format!("Todo: {i2} {i1}");
        ui.wait_columns(w, &[&ordered, "In Progress: ", "Done: "]);
        ui.wait_settled(w);
        ui.wait_columns(w, &[&ordered, "In Progress: ", "Done: "]);

        // ⌥↑ moves the focused card, `i1`, past its neighbour.
        ui.keys(w, "alt-up");
        let swapped = format!("Todo: {i1} {i2}");
        ui.wait_columns(w, &[&swapped, "In Progress: ", "Done: "]);
        ui.wait_settled(w);
        ui.wait_columns(w, &[&swapped, "In Progress: ", "Done: "]);

        // C opens quick-create in the focused card's column. Enter creates with the column's
        // status and keeps the card open for the next; Escape closes it.
        ui.keys(w, "c");
        let composer = w
            .read_with(&ui.cx, |root, cx| root.board().unwrap().read(cx).composer(cx))
            .unwrap()
            .expect("the quick-create card");
        ui.cx.update(|cx| composer.update(cx, |m, _| m.set_title("Quick one")));
        ui.keys(w, "enter");
        ui.wait("the quick-created issue", |cx| {
            w.read_with(cx, |root, cx| {
                let ws = root.workspace().unwrap().read(cx);
                let created = ws.replica.issues.values().find(|i| i.spec.title == "Quick one");
                let todo = created.and_then(|i| ws.replica.item_of(&i.id)).and_then(|i| i.spec.status.clone());
                ws.pending.is_empty() && todo.is_some_and(|s| ws.replica.workspace.as_ref().unwrap().spec.status(&s).unwrap().name == "Todo")
            })
            .unwrap()
        });
        assert!(w.read_with(&ui.cx, |root, cx| root.board().unwrap().read(cx).composer(cx).is_some()).unwrap());
        ui.keys(w, "escape");
        assert!(w.read_with(&ui.cx, |root, cx| root.board().unwrap().read(cx).composer(cx).is_none()).unwrap());
        let quick = w
            .read_with(&ui.cx, |root, cx| {
                let ws = root.workspace().unwrap().read(cx);
                ws.replica.issues.values().find(|i| i.spec.title == "Quick one").unwrap().id.to_string()
            })
            .unwrap();
        let swapped = format!("Todo: {quick} {i1} {i2}");
        ui.wait_columns(w, &[&swapped, "In Progress: ", "Done: "]);

        // A refused move rolls back and says why.
        ui.env.gh.deny_writes(&ui.env.alice_id);
        ui.keys(w, "alt-right");
        ui.toast("Couldn't move");
        ui.wait_settled(w);
        ui.wait_columns(w, &[&swapped, "In Progress: ", "Done: "]);

        // Space peeks at the focused card.
        ui.keys(w, "space");
        assert_eq!(ui.peek(w), Some(i1.clone()));
    })
    .await;
}

/// A real mouse drag: down on a card, past gpui's threshold, over another column, up.
#[sqlx::test(migrations = false)]
async fn db_ui_board_mouse_drag(pool: PgPool) {
    Ui::run(pool, "/metor/board", alice, |ui| {
        let w = ui.open();
        ui.live(w);
        let (i1, i2) = (ui.env.i1.0.clone(), ui.env.i2.0.clone());
        let both = format!("No status: {i1} {i2}");
        ui.wait_columns(w, &[&both, "Todo: ", "In Progress: ", "Done: "]);
        ui.mouse_drag(w, &i1, 310.0);
        let todo = format!("Todo: {i1}");
        let rest = format!("No status: {i2}");
        ui.wait_columns(w, &[&rest, &todo, "In Progress: ", "Done: "]);
    })
    .await;
}

/// Columns follow GitHub, lanes split them, the query filters, and folds stay.
#[sqlx::test(migrations = false)]
async fn db_ui_board_columns_and_lanes(pool: PgPool) {
    Ui::run(pool, "/metor/board", alice, |ui| {
        let w = ui.open();
        ui.live(w);
        let runtime = ui.runtime.clone();
        let (i1, i2) = (ui.env.i1.0.clone(), ui.env.i2.0.clone());
        let both = format!("No status: {i1} {i2}");
        ui.wait_columns(w, &[&both, "Todo: ", "In Progress: ", "Done: "]);

        // A move on GitHub's own board shows without a reload.
        let project = ui.env.project.clone();
        let status = ui.env.gh.field(&project, "Status");
        let todo = ui.env.gh.option(&project, "Status", "Todo");
        ui.env.gh.set_select(&ui.env.i1.1, &status, &todo);
        let item = ui.env.i1.1.clone();
        runtime.block_on(ui.env.item_event("edited", &item));
        let rest = format!("No status: {i2}");
        let in_todo = format!("Todo: {i1}");
        ui.wait_columns(w, &[&rest, &in_todo, "In Progress: ", "Done: "]);

        // Lanes by assignee: Alice's first, then No assignee. Empty lanes hide.
        let alice = ui.env.alice_id.clone();
        ui.env.gh.set_people_and_labels(&i2, None, &[&alice], &[], None);
        runtime.block_on(ui.env.edit_issue(&i2));
        ui.board_display(w, "lanes:Assignee");
        assert_eq!(ui.lanes(w), ["alice", "No assignee"]);
        let rest = format!("No status: {i2} | ");
        let in_todo = format!("Todo:  | {i1}");
        ui.wait_columns(w, &[&rest, &in_todo, "In Progress:  | ", "Done:  | "]);

        // The query filters cards; lanes left empty hide.
        ui.cx.update(|cx| navigate(Route::from("/metor/board?q=assignee:alice"), cx));
        let only = format!("No status: {i2}");
        ui.wait_columns(w, &[&only, "Todo: ", "In Progress: ", "Done: "]);
        ui.cx.update(|cx| navigate(Route::from("/metor/board"), cx));
        ui.wait_columns(w, &[&rest, &in_todo, "In Progress:  | ", "Done:  | "]);

        // Quick-create in Alice's lane, as its cell's `+` opens it, assigns her and sets Todo.
        w.update(&mut ui.cx, |root, window, cx| {
            root.board().unwrap().clone().update(cx, |b, cx| b.quick_create(0, 1, window, cx));
        })
        .unwrap();
        let composer = w
            .read_with(&ui.cx, |root, cx| root.board().unwrap().read(cx).composer(cx))
            .unwrap()
            .expect("the quick-create card");
        ui.cx.update(|cx| composer.update(cx, |m, _| m.set_title("In a lane")));
        ui.keys(w, if cfg!(target_os = "macos") { "cmd-enter" } else { "ctrl-enter" });
        ui.wait("the issue created in the lane", |cx| {
            w.read_with(cx, |root, cx| {
                let ws = root.workspace().unwrap().read(cx);
                let Some(created) = ws.replica.issues.values().find(|i| i.spec.title == "In a lane") else {
                    return false;
                };
                let status = ws.replica.item_of(&created.id).and_then(|i| i.spec.status.clone());
                ws.pending.is_empty()
                    && created.spec.assignees.iter().any(|a| a.to_string() == alice)
                    && status.is_some_and(|s| ws.replica.workspace.as_ref().unwrap().spec.status(&s).unwrap().name == "Todo")
            })
            .unwrap()
        });
        let created = w
            .read_with(&ui.cx, |root, cx| {
                let ws = root.workspace().unwrap().read(cx);
                ws.replica.issues.values().find(|i| i.spec.title == "In a lane").unwrap().id.to_string()
            })
            .unwrap();
        let rest = format!("No status: {i2} | ");
        let in_todo = format!("Todo: {created} | {i1}");
        ui.wait_columns(w, &[&rest, &in_todo, "In Progress:  | ", "Done:  | "]);

        // A drop into Alice's lane assigns her.
        let drop = circular_ui::board::Drop { cards: vec![IssueId::from(i1.clone())], lane: 0, column: 1, slot: 0 };
        w.update(&mut ui.cx, |root, _, cx| {
            root.board().unwrap().clone().update(cx, |b, cx| b.drop(&drop, false, cx));
        })
        .unwrap();
        let lane_moved = format!("Todo: {i1} {created}");
        ui.wait_columns(w, &[&format!("No status: {i2}"), &lane_moved, "In Progress: ", "Done: "]);
        ui.wait_settled(w);
        assert_eq!(ui.env.gh.issue_json(&i1)["assignees"]["nodes"][0]["id"], alice.as_str());
        ui.board_display(w, "lanes:None");

        // A folded column stays folded after leaving the board and coming back.
        let done = w
            .read_with(&ui.cx, |root, cx| root.board().unwrap().read(cx).cells(cx).columns[3].fold_key())
            .unwrap();
        w.update(&mut ui.cx, |root, _, cx| root.board().unwrap().clone().update(cx, |b, cx| b.fold(done, cx)))
            .unwrap();
        ui.cx.update(|cx| navigate(Route::from("/metor/issues"), cx));
        ui.cx.run_until_parked();
        ui.cx.update(|cx| navigate(Route::from("/metor/board"), cx));
        ui.cx.run_until_parked();
        let folded = w
            .read_with(&ui.cx, |root, cx| root.board().unwrap().read(cx).cells(cx).columns.iter().map(|c| c.folded).collect::<Vec<_>>())
            .unwrap();
        assert_eq!(folded, [false, false, false, true]);
    })
    .await;
}

/// Marked cards drag together and keep their order; a picker on them is one bulk job.
#[sqlx::test(migrations = false)]
async fn db_ui_board_bulk_move(pool: PgPool) {
    Ui::run(pool, "/metor/board", alice, |ui| {
        let w = ui.open();
        ui.live(w);
        let (i1, i2) = (ui.env.i1.0.clone(), ui.env.i2.0.clone());
        let both = format!("No status: {i1} {i2}");
        ui.wait_columns(w, &[&both, "Todo: ", "In Progress: ", "Done: "]);

        ui.keys(w, if cfg!(target_os = "macos") { "cmd-a" } else { "ctrl-a" });
        assert_eq!(ui.board_targets(w).len(), 2);
        ui.mouse_drag(w, &i2, 320.0);
        let moved = format!("Todo: {i1} {i2}");
        ui.wait_columns(w, &[&moved, "In Progress: ", "Done: "]);
        ui.wait_settled(w);
        ui.wait_columns(w, &[&moved, "In Progress: ", "Done: "]);
        let order = ui.env.gh.order(&ui.env.project);
        let (a, b) = (ui.env.i1.1.clone(), ui.env.i2.1.clone());
        let at = |item: &str| order.iter().position(|o| o == item).unwrap();
        assert!(at(&a) < at(&b), "the fake's order keeps i1 before i2: {order:?}");

        // Both still marked: S moves both in one job.
        ui.keys(w, "s");
        ui.keys(w, "down enter");
        let moved = format!("In Progress: {i1} {i2}");
        ui.wait_columns(w, &["Todo: ", &moved, "Done: "]);
        ui.wait_job(w);
    })
    .await;
}

/// Focus by key, a status change the focus follows, a reorder, peek, open and back.
#[sqlx::test(migrations = false)]
async fn db_ui_board_keys_and_peek(pool: PgPool) {
    Ui::run(pool, "/metor/board", alice, |ui| {
        let w = ui.open();
        ui.live(w);
        let (i1, i2) = (ui.env.i1.0.clone(), ui.env.i2.0.clone());
        let both = format!("No status: {i1} {i2}");
        ui.wait_columns(w, &[&both, "Todo: ", "In Progress: ", "Done: "]);

        // J and K move down and up a column.
        assert_eq!(ui.board_focus(w).as_deref(), Some(i1.as_str()));
        ui.keys(w, "j");
        assert_eq!(ui.board_focus(w).as_deref(), Some(i2.as_str()));
        ui.keys(w, "k");
        assert_eq!(ui.board_focus(w).as_deref(), Some(i1.as_str()));

        // S sends the card to Todo and the focus goes with it.
        ui.keys(w, "s");
        ui.keys(w, "enter");
        let rest = format!("No status: {i2}");
        let todo = format!("Todo: {i1}");
        ui.wait_columns(w, &[&rest, &todo, "In Progress: ", "Done: "]);
        assert_eq!(ui.board_focus(w).as_deref(), Some(i1.as_str()));
        ui.wait_settled(w);

        // ← and → move between columns.
        ui.keys(w, "left");
        assert_eq!(ui.board_focus(w).as_deref(), Some(i2.as_str()));
        ui.keys(w, "right");
        assert_eq!(ui.board_focus(w).as_deref(), Some(i1.as_str()));

        // ⌥↓ reorders within the column.
        ui.keys(w, "left s enter");
        let todo = format!("Todo: {i1} {i2}");
        ui.wait_columns(w, &[&todo, "In Progress: ", "Done: "]);
        ui.wait_settled(w);
        ui.keys(w, "k");
        assert_eq!(ui.board_focus(w).as_deref(), Some(i1.as_str()));
        ui.keys(w, "alt-down");
        let todo = format!("Todo: {i2} {i1}");
        ui.wait_columns(w, &[&todo, "In Progress: ", "Done: "]);
        ui.wait_settled(w);

        // Space peeks; J moves the peek along the column.
        ui.keys(w, "k space");
        assert_eq!(ui.peek(w), Some(i2.clone()));
        ui.keys(w, "j");
        assert_eq!(ui.peek(w), Some(i1.clone()));
        ui.keys(w, "space");
        assert_eq!(ui.peek(w), None);

        // Enter opens the page, and Back returns to the board with the focus kept.
        ui.keys(w, "enter");
        ui.cx.run_until_parked();
        assert_eq!(ui.route(w).to_string(), "/metor/issue/metor-io/ci/1");
        platform::back();
        ui.wait_columns(w, &[&todo, "In Progress: ", "Done: "]);
        assert_eq!(ui.board_focus(w).as_deref(), Some(i1.as_str()));
    })
    .await;
}

impl Ui {
    /// Applies a board display choice, as the display menu does.
    fn board_display(&mut self, w: WindowHandle<Root>, id: &str) {
        w.update(&mut self.cx, |root, _, cx| root.board().unwrap().clone().update(cx, |b, cx| b.change_display(id, cx)))
            .unwrap();
        self.cx.run_until_parked();
    }

    /// The board's lane labels.
    fn lanes(&mut self, w: WindowHandle<Root>) -> Vec<String> {
        w.read_with(&self.cx, |root, cx| root.board().unwrap().read(cx).cells(cx).lanes.iter().map(|l| l.label.clone()).collect())
            .unwrap()
    }

    fn board_focus(&mut self, w: WindowHandle<Root>) -> Option<String> {
        self.cx.run_until_parked();
        w.read_with(&self.cx, |root, cx| root.board().unwrap().read(cx).focused().map(ToString::to_string))
            .unwrap()
    }

    fn board_targets(&mut self, w: WindowHandle<Root>) -> Vec<IssueId> {
        w.read_with(&self.cx, |root, cx| root.board().unwrap().read(cx).targets()).unwrap()
    }

    /// Drags `issue`'s card `dx` pixels right with the mouse, past gpui's threshold, and drops it.
    fn mouse_drag(&mut self, w: WindowHandle<Root>, issue: &str, dx: f32) {
        let mut vcx = gpui::VisualTestContext::from_window(w.into(), &self.cx);
        vcx.run_until_parked();
        let selector: &'static str = Box::leak(format!("card {issue}").into_boxed_str());
        let start = vcx.debug_bounds(selector).expect("the card's bounds").center();
        let over = gpui::point(start.x + gpui::px(dx), start.y);
        let mods = gpui::Modifiers::default();
        vcx.simulate_mouse_down(start, gpui::MouseButton::Left, mods);
        for step in 1..=10 {
            let x = start.x + (over.x - start.x) * (step as f32 / 10.0);
            vcx.simulate_mouse_move(gpui::point(x, start.y), Some(gpui::MouseButton::Left), mods);
        }
        let dragging = w.read_with(&vcx, |root, cx| root.board().unwrap().read(cx).dragging(cx)).unwrap();
        assert!(dragging, "the drag didn't start");
        vcx.simulate_mouse_up(over, gpui::MouseButton::Left, mods);
    }
}

impl Ui {
    /// The timeline's rows as `id MM-DD..MM-DD`, depth shown by `>`.
    fn timeline_rows(&mut self, w: WindowHandle<Root>) -> Vec<String> {
        w.read_with(&self.cx, |root, cx| {
            let Some(t) = root.shown_timeline() else {
                return Vec::new();
            };
            t.read(cx)
                .timeline(cx)
                .rows
                .iter()
                .map(|r| {
                    let days = r.days().map(|(s, e)| format!(" {}..{}", s.format("%m-%d"), e.format("%m-%d"))).unwrap_or_default();
                    format!("{}{}{days}", ">".repeat(r.depth as usize), r.issue)
                })
                .collect()
        })
        .unwrap()
    }

    fn wait_timeline(&mut self, w: WindowHandle<Root>, want: &[String]) {
        let deadline = Instant::now() + WAIT;
        loop {
            self.cx.run_until_parked();
            let last = self.timeline_rows(w);
            if last == want {
                return;
            }
            assert!(Instant::now() < deadline, "timeline stayed {last:?}, wanted {want:?}");
            std::thread::sleep(Duration::from_millis(10));
            self.cx.executor().advance_clock(Duration::from_millis(50));
        }
    }

    /// The waiting push's moves, as `id MM-DD..MM-DD`.
    fn preview(&mut self, w: WindowHandle<Root>) -> Option<Vec<String>> {
        w.read_with(&self.cx, |root, cx| {
            let t = root.shown_timeline()?.read(cx);
            t.preview().map(|p| {
                p.outcome
                    .shifts
                    .iter()
                    .map(|s| format!("{} {}..{}", s.issue, s.to.start.format("%m-%d"), s.to.target.format("%m-%d")))
                    .collect()
            })
        })
        .unwrap()
    }
}

/// Dated issues show on the timeline with their link; a nudge that pushes a successor waits
/// for Apply, one that doesn't writes at once, and Escape drops a waiting push.
#[sqlx::test(migrations = false)]
async fn db_ui_timeline_push_and_confirm(pool: PgPool) {
    use circular_types::{CreateFields, IssuePatch, SetEdit, api::FieldRole};
    Ui::run(pool, "/metor/issues", alice, |ui| {
        let (i1, i2) = (ui.env.i1.0.clone(), ui.env.i2.0.clone());
        let day = |s: &str| -> chrono::NaiveDate { s.parse().unwrap() };
        // The Project gains date fields; `i1` runs Dec 1–5 and blocks `i2`, Dec 6–8.
        let runtime = ui.runtime.clone();
        runtime.block_on(async {
            let roles = vec![FieldRole::Start, FieldRole::Target];
            ui.env.root.create_fields(&ui.env.ws, &CreateFields { roles }).await.unwrap();
            let config = circular_server::sync::JobConfig { workers: 1, batch: 20, pause: Duration::ZERO };
            ui.env.sync.drain_jobs(&ui.env.auth, config).await.unwrap();
            let dates = |s: &str, t: &str| IssuePatch {
                start: Some(Some(day(s))),
                target: Some(Some(day(t))),
                ..IssuePatch::default()
            };
            ui.env.alice.edit_issue(&ui.env.ws, &IssueId::from(i1.clone()), &dates("2026-12-01", "2026-12-05")).await.unwrap();
            let blocked = IssuePatch {
                blocked_by: Some(SetEdit::Change { add: vec![IssueId::from(i1.clone())], remove: Vec::new() }),
                ..dates("2026-12-06", "2026-12-08")
            };
            ui.env.alice.edit_issue(&ui.env.ws, &IssueId::from(i2.clone()), &blocked).await.unwrap();
        });
        let w = ui.open();
        ui.live(w);
        ui.keys(w, "g t");
        assert!(matches!(ui.route(w), Route::Timeline { .. }));
        let rows = |a: &str, b: &str| vec![format!("{i1} {a}"), format!("{i2} {b}")];
        ui.wait_timeline(w, &rows("12-01..12-05", "12-06..12-08"));
        let links = w
            .read_with(&ui.cx, |root, cx| root.shown_timeline().unwrap().read(cx).timeline(cx).links.len())
            .unwrap();
        assert_eq!(links, 1);

        // ⇧→ on `i1`, focused first, would push `i2` a day: it waits for Apply.
        ui.keys(w, "shift-right");
        assert_eq!(ui.preview(w), Some(vec![format!("{i2} 12-07..12-09")]));
        let gliding = w.read_with(&ui.cx, |root, cx| root.shown_timeline().unwrap().read(cx).plan().read(cx).in_motion()).unwrap();
        assert!(gliding, "the pushed bar glides to where it would go");
        ui.wait_timeline(w, &rows("12-01..12-05", "12-06..12-08"));
        // A drag leaves focus in the plot; Enter still applies from there.
        w.update(&mut ui.cx, |root, window, cx| {
            let plan = root.shown_timeline().unwrap().read(cx).plan().clone();
            gpui::Focusable::focus_handle(&plan, cx).focus(window, cx);
        })
        .unwrap();
        ui.keys(w, "enter");
        ui.wait_timeline(w, &rows("12-02..12-06", "12-07..12-09"));
        // Apply queued one job for both; it runs when the test drains the queue.
        ui.wait("the schedule job", |cx| {
            w.read_with(cx, |root, cx| {
                let ws = root.workspace().unwrap().read(cx);
                ws.replica.jobs.values().any(|j| matches!(j.spec.task, circular_types::JobKind::Schedule { .. }))
            })
            .unwrap()
        });
        runtime.block_on(async {
            let config = circular_server::sync::JobConfig { workers: 1, batch: 20, pause: Duration::ZERO };
            ui.env.sync.drain_jobs(&ui.env.auth, config).await.unwrap();
        });
        ui.wait_settled(w);
        ui.wait_timeline(w, &rows("12-02..12-06", "12-07..12-09"));

        // Earlier moves nothing else, so it writes at once.
        ui.keys(w, "shift-left");
        assert_eq!(ui.preview(w), None);
        ui.wait_timeline(w, &rows("12-01..12-05", "12-07..12-09"));
        ui.wait_settled(w);

        // Two days later would push `i2`; Escape drops it and nothing moves.
        ui.keys(w, "shift-right");
        ui.wait_settled(w);
        ui.keys(w, "shift-right");
        assert_eq!(ui.preview(w), Some(vec![format!("{i2} 12-08..12-10")]));
        ui.keys(w, "escape");
        assert_eq!(ui.preview(w), None);
        ui.wait_timeline(w, &rows("12-02..12-06", "12-07..12-09"));

        // A link from `i2` back to `i1` would close a loop: refused, and nothing changes.
        w.update(&mut ui.cx, |root, _, cx| {
            let t = root.shown_timeline().unwrap().clone();
            t.update(cx, |t, cx| {
                t.link(IssueId::from(i2.clone()), IssueId::from(i1.clone()), circular_types::meta::LinkKind::Fs, cx)
            });
        })
        .unwrap();
        ui.toast("Can't link");
        assert_eq!(ui.preview(w), None);
    })
    .await;
}

/// A chart (plan 10 §3): made from the sidebar's +, named in place, filled, reordered by a
/// drag, an undated member drawn out of Unscheduled, a member removed with ⌫, then deleted.
#[sqlx::test(migrations = false)]
async fn db_ui_chart_build(pool: PgPool) {
    use circular_client::ChartEdit;
    use circular_types::{CreateFields, IssuePatch, api::FieldRole};
    use metor_gpui::plan::{End, PlanEvent, RowTarget};
    Ui::run(pool, "/metor/issues", alice, |ui| {
        let (i1, i2) = (IssueId::from(ui.env.i1.0.clone()), IssueId::from(ui.env.i2.0.clone()));
        let day = |s: &str| -> chrono::NaiveDate { s.parse().unwrap() };
        let runtime = ui.runtime.clone();
        runtime.block_on(async {
            let roles = vec![FieldRole::Start, FieldRole::Target];
            ui.env.root.create_fields(&ui.env.ws, &CreateFields { roles }).await.unwrap();
            let config = circular_server::sync::JobConfig { workers: 1, batch: 20, pause: Duration::ZERO };
            ui.env.sync.drain_jobs(&ui.env.auth, config).await.unwrap();
            let dates =
                IssuePatch { start: Some(Some(day("2026-12-01"))), target: Some(Some(day("2026-12-05"))), ..IssuePatch::default() };
            ui.env.alice.edit_issue(&ui.env.ws, &i1, &dates).await.unwrap();
        });
        let w = ui.open();
        ui.live(w);

        // The sidebar's + makes "Untitled chart" and opens it with its name in edit.
        w.update(&mut ui.cx, |root, _, cx| root.new_chart(cx)).unwrap();
        ui.wait("the chart page", |cx| w.read_with(cx, |root, _| matches!(root.route(), Route::Chart { .. })).unwrap());
        let chart = |ui: &mut Ui| {
            w.read_with(&ui.cx, |root, cx| {
                let t = root.shown_timeline()?.read(cx);
                let id = t.chart()?.clone();
                t.workspace.read(cx).chart(&id)
            })
            .unwrap()
        };
        ui.cx.run_until_parked();
        ui.primary(w, "a");
        ui.cx.simulate_input(w.into(), "Launch");
        ui.keys(w, "enter");
        assert_eq!(chart(ui).unwrap().name, "Launch");

        // Members: the dated `i1` draws a bar; the undated `i2` sits under Unscheduled.
        let id = w.read_with(&ui.cx, |root, cx| root.shown_timeline().unwrap().read(cx).chart().cloned()).unwrap().unwrap();
        w.update(&mut ui.cx, |root, _, cx| {
            let ws = root.workspace().unwrap().clone();
            ws.update(cx, |w, cx| w.edit_chart(&id, ChartEdit::Append(vec![i1.clone(), i2.clone()]), cx));
        })
        .unwrap();
        ui.wait_timeline(w, &[format!("{i1} 12-01..12-05"), format!("{i2}")]);
        let unscheduled =
            w.read_with(&ui.cx, |root, cx| root.shown_timeline().unwrap().read(cx).timeline(cx).unscheduled).unwrap();
        assert_eq!(unscheduled, Some(1));

        // Dragging `i2` above `i1` reorders the chart, which the server keeps.
        let emit = |ui: &mut Ui, event: PlanEvent<IssueId>| {
            w.update(&mut ui.cx, |root, _, cx| {
                let plan = root.shown_timeline().unwrap().read(cx).plan().clone();
                plan.update(cx, |_, cx| cx.emit(event));
            })
            .unwrap();
        };
        emit(ui, PlanEvent::Reordered { rows: vec![i2.clone()], target: RowTarget::Before(i1.clone()) });
        assert_eq!(chart(ui).unwrap().rows, [i2.clone(), i1.clone()]);
        ui.wait_settled(w);
        let saved = w
            .read_with(&ui.cx, |root, cx| root.workspace().unwrap().read(cx).replica.charts.get(&id).map(|c| c.spec.rows.clone()))
            .unwrap();
        assert_eq!(saved, Some(vec![i2.clone(), i1.clone()]));

        // Drawing on `i2`'s row gives it dates, so it leaves Unscheduled for its place.
        let (s, e) = (jiff::civil::date(2026, 12, 8), jiff::civil::date(2026, 12, 9));
        emit(ui, PlanEvent::Drawn { row: i2.clone(), start: s, end: e });
        ui.wait_timeline(w, &[format!("{i2} 12-08..12-09"), format!("{i1} 12-01..12-05")]);
        ui.wait_settled(w);

        // A link drawn from `i1`'s finish to `i2`'s start already holds, so it is written at once,
        // through the schedule job.
        emit(ui, PlanEvent::Linked { from: i1.clone(), from_end: End::Finish, to: i2.clone(), to_end: End::Start });
        assert_eq!(ui.preview(w), None);
        ui.wait("the link's job", |cx| {
            w.read_with(cx, |root, cx| {
                let ws = root.workspace().unwrap().read(cx);
                ws.replica.jobs.values().any(|j| matches!(j.spec.task, circular_types::JobKind::Schedule { .. }))
            })
            .unwrap()
        });
        runtime.block_on(async {
            let config = circular_server::sync::JobConfig { workers: 1, batch: 20, pause: Duration::ZERO };
            ui.env.sync.drain_jobs(&ui.env.auth, config).await.unwrap();
        });
        ui.wait_settled(w);
        ui.wait("the link", |cx| {
            w.read_with(cx, |root, cx| root.shown_timeline().unwrap().read(cx).timeline(cx).links.len() == 1).unwrap()
        });

        // Dropping `i2` into `i1` makes it a sub-issue: written to GitHub, drawn under it.
        emit(ui, PlanEvent::Reordered { rows: vec![i2.clone()], target: RowTarget::Into(i1.clone()) });
        ui.wait_timeline(w, &[format!("{i1} 12-01..12-05"), format!(">{i2} 12-08..12-09")]);
        ui.wait_settled(w);
        let parent = w
            .read_with(&ui.cx, |root, cx| root.workspace().unwrap().read(cx).replica.issues.get(&i2).and_then(|h| h.spec.parent.clone()))
            .unwrap();
        assert_eq!(parent, Some(i1.clone()));

        // ⌫ takes the focused row, `i2` once K and J reach it, off the chart; deleting the chart
        // goes back to the timeline.
        ui.keys(w, "k k j backspace");
        ui.wait_timeline(w, &[format!("{i1} 12-01..12-05")]);
        ui.wait_settled(w);
        w.update(&mut ui.cx, |root, _, cx| {
            let t = root.shown_timeline().unwrap().clone();
            t.update(cx, |t, cx| t.delete_chart(cx));
        })
        .unwrap();
        ui.wait("the timeline", |cx| w.read_with(cx, |root, _| matches!(root.route(), Route::Timeline { .. })).unwrap());
        ui.wait_settled(w);
        let left = w.read_with(&ui.cx, |root, cx| root.workspace().unwrap().read(cx).charts().len()).unwrap();
        assert_eq!(left, 0);
    })
    .await;
}

impl Ui {
    fn wait_doc(&mut self, w: WindowHandle<Root>, path: &str, text: impl Fn(&str) -> bool) {
        self.wait(&format!("{path} to show"), |cx| {
            w.read_with(cx, |root, cx| {
                root.docs().is_some_and(|d| {
                    let d = d.read(cx);
                    d.file().is_some_and(|(_, p)| p == path) && d.text(cx).is_some_and(|t| text(&t))
                })
            })
            .unwrap()
        });
    }
}

#[sqlx::test(migrations = false)]
async fn db_ui_docs_page_opens_from_a_pasted_url(pool: PgPool) {
    use circular_types::DocsConfig;

    // The app starts at the file's URL, before the first snapshot names the repo.
    Ui::run(pool, "/metor/docs/metor-io/ci/docs/a.md", alice, |ui| {
        let repo = ui.env.repo.clone();
        ui.env.gh.push_file(&repo, "main", "docs/a.md", "# Alpha\n");
        let u = UpdateWorkspace {
            docs: Some(DocsConfig { enabled: true, repos: Default::default() }),
            ..UpdateWorkspace::default()
        };
        ui.block(async {
            ui.env.root.update_workspace(&ui.env.ws, &u).await.unwrap();
            ui.env.sync.drain().await.unwrap();
        });
        let w = ui.open();
        ui.wait_doc(w, "docs/a.md", |t| t == "# Alpha");
    })
    .await;
}

#[sqlx::test(migrations = false)]
async fn db_ui_docs_page_draws_code_tables_and_diagrams(pool: PgPool) {
    use circular_types::DocsConfig;
    use metor_gpui::Token;

    // Plan 15: one page with each rich block. The test platform doesn't shape real text, so
    // where cells and diagrams land is metor-gpui's to test; this checks the page parses them
    // and paints them without failing.
    const PAGE: &str = "# Rich\n\n```rust\nfn main() {}\n```\n\n| a | b |\n| - | -: |\n| 1 | 2 |\n\n```mermaid\nflowchart LR\nA[Start] --> B[Done]\n```\n";
    Ui::run(pool, "/metor/docs/metor-io/ci/docs/rich.md", alice, |ui| {
        let repo = ui.env.repo.clone();
        ui.env.gh.push_file(&repo, "main", "docs/rich.md", PAGE);
        let u = UpdateWorkspace {
            docs: Some(DocsConfig { enabled: true, repos: Default::default() }),
            ..UpdateWorkspace::default()
        };
        ui.block(async {
            ui.env.root.update_workspace(&ui.env.ws, &u).await.unwrap();
            ui.env.sync.drain().await.unwrap();
        });
        let w = ui.open();
        ui.wait_doc(w, "docs/rich.md", |t| t == PAGE.trim_end() || t == PAGE);
        ui.wait("the page to be drawn", |cx| {
            w.read_with(cx, |root, cx| {
                let docs = root.docs().unwrap().read(cx);
                let reader = &docs.live_text().unwrap().reader;
                reader.point_of(0).is_some()
            })
            .unwrap()
        });
        w.read_with(&ui.cx, |root, cx| {
            let docs = root.docs().unwrap().read(cx);
            let highlight = docs.live_text().unwrap().reader.highlight();
            let languages: Vec<&str> = highlight.fences.iter().map(|f| f.language.as_str()).collect();
            assert_eq!(languages, ["rust", "mermaid"]);
            let fn_keyword = highlight.runs.iter().find(|r| r.style.token == Some(Token::Keyword));
            assert_eq!(fn_keyword.map(|r| &PAGE[r.range.clone()]), Some("fn"), "Rust is highlighted");
        })
        .unwrap();
    })
    .await;
}

#[sqlx::test(migrations = false)]
async fn db_ui_docs_pull_request_documents_in_the_tree(pool: PgPool) {
    use circular_types::DocsConfig;

    // A pull request opened on GitHub adds a document under a pinned folder; another changes
    // a published one (D180).
    Ui::run(pool, "/metor/docs", alice, |ui| {
        let repo = ui.env.repo.clone();
        ui.env.gh.push_file(&repo, "main", "docs/a.md", "# Alpha\n");
        let u = UpdateWorkspace {
            docs: Some(DocsConfig { enabled: true, repos: Default::default() }),
            ..UpdateWorkspace::default()
        };
        ui.block(async {
            ui.env.root.update_workspace(&ui.env.ws, &u).await.unwrap();
            ui.env.sync.drain().await.unwrap();
        });
        let guide = ui.env.gh.add_pr(&repo, 12, "Add a guide", "main", "guide");
        ui.env.gh.push_pr(&guide, &[("docs/guide.md", Some("# Guide\n\nHow to.\n"))]);
        let fix = ui.env.gh.add_pr(&repo, 13, "Fix alpha", "main", "alpha-fix");
        ui.env.gh.push_pr(&fix, &[("docs/a.md", Some("# Alpha\n\nFixed.\n"))]);
        for pr in [&guide, &fix] {
            let opened = ui.env.gh.pr_payload(pr, "opened");
            let rt = ui.runtime.clone();
            rt.block_on(ui.env.deliver("pull_request", opened));
        }
        ui.block(async { ui.env.sync.drain().await.unwrap() });
        let w = ui.open();

        // The tree lists the new file by name with its pill, and the published one with its.
        let listed = |ui: &mut Ui| {
            w.read_with(&ui.cx, |root, cx| root.docs().map(|d| d.read(cx).listed(cx)).unwrap_or_default()).unwrap()
        };
        ui.wait("the pull requests' documents", |cx| {
            w.read_with(cx, |root, cx| root.docs().is_some_and(|d| d.read(cx).listed(cx).len() == 2)).unwrap()
        });
        assert_eq!(listed(ui), [("Alpha".to_owned(), vec![13]), ("guide".to_owned(), vec![12])]);

        // The published page offers its pull request; the new file opens on its own.
        let at = |path: &str, pr: Option<u64>| Route::Docs {
            ws: "metor".parse().unwrap(),
            at: Some(circular_ui::route::DocPath { owner: ORG.into(), repo: "ci".into(), path: path.into(), pr }),
            q: String::new(),
        };
        ui.cx.update(|cx| navigate(at("docs/a.md", Some(13)), cx));
        ui.wait_doc(w, "docs/a.md", |t| t == "# Alpha\n\nFixed.");
        ui.cx.update(|cx| navigate(at("docs/a.md", None), cx));
        ui.wait_doc(w, "docs/a.md", |t| t == "# Alpha");
        // A file only a pull request has goes to that pull request's text.
        ui.cx.update(|cx| navigate(at("docs/guide.md", None), cx));
        ui.wait("the guide in #12", |cx| w.read_with(cx, |root, cx| root.docs().unwrap().read(cx).pr() == Some(12)).unwrap());
        ui.wait_doc(w, "docs/guide.md", |t| t.starts_with("# Guide"));
    })
    .await;
}


#[sqlx::test(migrations = false)]
async fn db_ui_docs_home_lists_pinned_documents_and_browses(pool: PgPool) {
    use circular_types::DocsConfig;

    Ui::run(pool, "/metor/docs", alice, |ui| {
        let repo = ui.env.repo.clone();
        ui.env.gh.push_file(&repo, "main", "docs/a.md", "# Alpha\n");
        ui.env.gh.push_file(&repo, "main", "docs/design/sync.md", "# Sync design\n\nWebhooks first.\n");
        let u = UpdateWorkspace {
            docs: Some(DocsConfig { enabled: true, repos: Default::default() }),
            ..UpdateWorkspace::default()
        };
        ui.block(async {
            ui.env.root.update_workspace(&ui.env.ws, &u).await.unwrap();
            ui.env.sync.drain().await.unwrap();
            ui.env.search.index_now().await.unwrap();
        });
        let w = ui.open();
        ui.live(w);
        let docs = |ui: &mut Ui| w.read_with(&ui.cx, |root, _| root.docs().unwrap().clone()).unwrap();
        let rows = |ui: &mut Ui| w.read_with(&ui.cx, |root, cx| root.docs().map(|d| d.read(cx).home_rows(cx)).unwrap_or_default()).unwrap();
        let row = |title: &str, place: &str| (title.to_owned(), place.to_owned());

        // Pinned lists the pinned folder's documents by title, each with its path below it
        // (D187).
        ui.wait("the pinned documents", |cx| {
            w.read_with(cx, |root, cx| root.docs().is_some_and(|d| d.read(cx).home_rows(cx).len() == 2)).unwrap()
        });
        assert_eq!(rows(ui), [row("Alpha", "a.md"), row("Sync design", "design/sync.md")]);
        let sections = docs(ui).read_with(&ui.cx, |d, cx| d.sections(cx).into_iter().map(|s| s.label).collect::<Vec<_>>());
        assert_eq!(sections, ["docs/"]);

        // The bar finds documents by title at once, by text when the server answers.
        let bar = docs(ui).read_with(&ui.cx, |d, _| d.bar().clone());
        bar.update(&mut ui.cx, |bar, cx| bar.set_text("sync", cx));
        assert_eq!(rows(ui), [row("Sync design", "docs/design/sync.md")]);
        bar.update(&mut ui.cx, |bar, cx| bar.set_text("webhooks", cx));
        ui.wait("the text hit", |cx| {
            w.read_with(cx, |root, cx| root.docs().unwrap().read(cx).home_rows(cx).len() == 1).unwrap()
        });
        bar.update(&mut ui.cx, |bar, cx| bar.set_text("", cx));

        // Browse is Finder's columns; the arrows walk into a nested folder and Enter opens the
        // file (D188).
        ui.keys(w, "2");
        ui.cx.run_until_parked();
        assert_eq!(ui.route(w).to_string(), "/metor/docs/metor-io/ci");
        let columns = |ui: &mut Ui| docs(ui).read_with(&ui.cx, |d, cx| d.browser(cx));
        let names = |c: &[(String, bool)]| c.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>();
        ui.wait("the repo's root", |cx| {
            w.read_with(cx, |root, cx| root.docs().unwrap().read(cx).browser(cx).get(1).is_some_and(|c| !c.is_empty())).unwrap()
        });
        assert_eq!(columns(ui)[0], [("metor-io/ci".to_owned(), true)]);
        assert!(names(&columns(ui)[1]).contains(&"docs".to_owned()));
        // Right goes into the repo, Down to docs/, whose column opens.
        let first_docs = names(&columns(ui)[1]).iter().position(|n| n == "docs").unwrap();
        ui.keys(w, "right");
        for _ in 0..first_docs {
            ui.keys(w, "down");
        }
        ui.wait("docs/ open", |cx| {
            w.read_with(cx, |root, cx| root.docs().unwrap().read(cx).browser(cx).get(2).is_some_and(|c| !c.is_empty())).unwrap()
        });
        // Folders list first.
        assert_eq!(names(&columns(ui)[2]), ["design", "a.md"]);
        ui.keys(w, "right");
        ui.wait("design/ open", |cx| {
            w.read_with(cx, |root, cx| root.docs().unwrap().read(cx).browser(cx).get(3).is_some_and(|c| !c.is_empty())).unwrap()
        });
        assert_eq!(ui.route(w).to_string(), "/metor/docs/metor-io/ci/docs/design");
        assert_eq!(columns(ui)[3], [("sync.md".to_owned(), false)]);
        ui.keys(w, "right");
        assert_eq!(columns(ui)[3], [("sync.md".to_owned(), true)]);
        ui.keys(w, "enter");
        ui.wait_doc(w, "docs/design/sync.md", |t| t.starts_with("# Sync design"));

        // The document's path links back to the browser at its folder; Docs goes home.
        ui.cx.update(|cx| navigate(Route::from("/metor/docs/metor-io/ci/docs/design"), cx));
        ui.wait("the browser again", |cx| {
            w.read_with(cx, |root, cx| root.docs().unwrap().read(cx).file().is_none()).unwrap()
        });
        assert_eq!(docs(ui).read_with(&ui.cx, |d, _| d.tab()), circular_ui::views::docs::Tab::Browse);
        ui.keys(w, "1");
        ui.cx.run_until_parked();
        assert_eq!(ui.route(w).to_string(), "/metor/docs");
    })
    .await;
}
#[sqlx::test(migrations = false)]
async fn db_ui_docs_spelling_fixes_and_learns_words(pool: PgPool) {
    use circular_types::DocsConfig;
    use circular_types::RepoId;
    use circular_types::api::OpenDocPull;
    use metor_gpui::Misspelling;

    const PAGE: &str = "# Notes\n\nTeh metor rocket.\n";
    Ui::run(pool, "/metor/docs/metor-io/ci/docs/notes.md", alice, |ui| {
        let repo = ui.env.repo.clone();
        ui.env.gh.push_file(&repo, "main", "docs/notes.md", PAGE);
        let u = UpdateWorkspace {
            docs: Some(DocsConfig { enabled: true, repos: Default::default() }),
            ..UpdateWorkspace::default()
        };
        ui.block(async {
            ui.env.root.update_workspace(&ui.env.ws, &u).await.unwrap();
            ui.env.sync.drain().await.unwrap();
        });
        let w = ui.open();
        ui.wait_doc(w, "docs/notes.md", |t| t.trim_end() == PAGE.trim_end());
        // The published text takes no fixes (D179); its pull request's does.
        let at = PAGE.find("Teh").unwrap();
        let teh = Misspelling { range: at..at + 3, word: "Teh".into(), suggestions: vec!["The".into(), "Ten".into()] };
        w.update(&mut ui.cx, |root, _, cx| {
            let docs = root.docs().unwrap().clone();
            docs.update(cx, |d, cx| d.spelling_pick(&teh, "fix-0", cx));
        })
        .unwrap();
        ui.cx.run_until_parked();
        let shown = w.read_with(&ui.cx, |root, cx| root.docs().unwrap().read(cx).text(cx)).unwrap();
        assert_eq!(shown.as_deref().map(str::trim_end), Some(PAGE.trim_end()));
        let open = OpenDocPull { repo: RepoId::from(repo.clone()), path: "docs/notes.md".into(), title: "Docs: Notes".into() };
        let pull = ui.block(ui.env.alice.open_doc_pull(&ui.env.ws, &open)).unwrap();
        let in_pull = Route::Docs {
            ws: "metor".parse().unwrap(),
            at: Some(circular_ui::route::DocPath { owner: ORG.into(), repo: "ci".into(), path: "docs/notes.md".into(), pr: Some(pull.number) }),
            q: String::new(),
        };
        ui.cx.update(|cx| navigate(in_pull, cx));
        ui.wait("the pull request's text", |cx| w.read_with(cx, |root, cx| root.docs().unwrap().read(cx).pr() == Some(pull.number)).unwrap());
        ui.wait_doc(w, "docs/notes.md", |t| t.trim_end() == PAGE.trim_end());
        w.update(&mut ui.cx, |root, _, cx| {
            let docs = root.docs().unwrap().clone();
            docs.update(cx, |d, cx| d.spelling_pick(&teh, "fix-0", cx));
        })
        .unwrap();
        ui.wait_doc(w, "docs/notes.md", |t| t.starts_with("# Notes\n\nThe metor rocket."));

        // A fix whose word has changed since the menu opened does nothing.
        w.update(&mut ui.cx, |root, _, cx| {
            let docs = root.docs().unwrap().clone();
            docs.update(cx, |d, cx| d.spelling_pick(&teh, "fix-1", cx));
        })
        .unwrap();
        ui.wait_doc(w, "docs/notes.md", |t| t.starts_with("# Notes\n\nThe metor rocket."));

        let at = PAGE.find("metor").unwrap();
        let metor = Misspelling { range: at..at + 5, word: "metor".into(), suggestions: Vec::new() };
        w.update(&mut ui.cx, |root, _, cx| {
            let docs = root.docs().unwrap().clone();
            docs.update(cx, |d, cx| d.spelling_pick(&metor, "add", cx));
            assert!(Settings::get(cx).dictionary.contains("metor"), "the word is learned");
        })
        .unwrap();
    })
    .await;
}

#[sqlx::test(migrations = false)]
async fn db_ui_docs_pages_links_saves_and_mentions(pool: PgPool) {
    use circular_types::live::Target;
    use circular_types::{DocsConfig, RepoId};

    const A: &str = "# Alpha\n\nAlpha talks about #1 and the [beta](beta.md) page.\n";
    Ui::run(pool, "/metor/docs", alice, |ui| {
        let repo = ui.env.repo.clone();
        ui.env.gh.push_file(&repo, "main", "docs/a.md", A);
        ui.env.gh.push_file(&repo, "main", "docs/beta.md", "# Beta\n\nThe second page.\n");
        let u = UpdateWorkspace {
            docs: Some(DocsConfig { enabled: true, repos: Default::default() }),
            ..UpdateWorkspace::default()
        };
        ui.block(async {
            ui.env.root.update_workspace(&ui.env.ws, &u).await.unwrap();
            ui.env.sync.drain().await.unwrap();
            ui.env.search.index_now().await.unwrap();
        });
        ui.env.sync.attach_live(ui.env.live.clone());
        let w = ui.open();
        ui.live(w);

        // The pinned tree holds the mirrored documents by title.
        ui.wait("the pinned documents", |cx| {
            w.read_with(cx, |root, cx| {
                let ws = root.workspace().unwrap().read(cx);
                let mut titles: Vec<_> = ws.replica.documents.values().map(|d| d.spec.title.clone()).collect();
                titles.sort();
                root.docs().is_some() && titles == ["Alpha", "Beta"]
            })
            .unwrap()
        });

        // A page opens from its route, with the file's text.
        let at = |path: &str| Route::Docs {
            ws: "metor".parse().unwrap(),
            at: Some(circular_ui::route::DocPath { owner: ORG.into(), repo: "ci".into(), path: path.into(), pr: None }),
            q: String::new(),
        };
        ui.cx.update(|cx| navigate(at("docs/a.md"), cx));
        ui.wait_doc(w, "docs/a.md", |t| t == A.trim_end());

        // A relative link opens the linked page.
        let docs = w.read_with(&ui.cx, |root, _| root.docs().unwrap().clone()).unwrap();
        let claimed = w.update(&mut ui.cx, |_, window, cx| docs.update(cx, |d, cx| d.follow_link("beta.md", window, cx))).unwrap();
        assert!(claimed);
        ui.wait_doc(w, "docs/beta.md", |t| t.starts_with("# Beta"));
        ui.cx.update(|cx| navigate(at("docs/a.md"), cx));
        ui.wait_doc(w, "docs/a.md", |t| t == A.trim_end());

        // The published text is static: E asks for a pull request's title first, and nothing
        // edits until it opens (D179).
        ui.keys(w, "e");
        ui.cx.run_until_parked();
        assert!(!docs.read_with(&ui.cx, |d, _| d.is_editing()));
        assert!(ui.env.gh.pulls(&repo).is_empty());
        // The title starts as `Docs: Alpha`; Enter opens the draft pull request, and the page
        // goes to its text, editing.
        ui.keys(w, "enter");
        ui.wait("editing in the pull request", |cx| docs.read_with(cx, |d, _| d.is_editing() && d.pr().is_some()));
        let pulls = ui.env.gh.pulls(&repo);
        assert_eq!(pulls.len(), 1);
        assert!(pulls[0].draft && pulls[0].title == "Docs: Alpha");
        assert_eq!(docs.read_with(&ui.cx, |d, _| d.pr()), Some(pulls[0].number));
        let branch = pulls[0].head.clone();

        // Escape leaves the draft unsaved, and ⌘S commits it on the pull request's branch.
        ui.cx.simulate_input(w.into(), "\nMore.");
        ui.keys(w, "escape");
        assert!(!docs.read_with(&ui.cx, |d, _| d.is_editing()));
        let target = Target::RepoFile { repo: RepoId::from(repo.clone()), branch: branch.clone(), path: "docs/a.md".into() };
        ui.wait("the unsaved draft", |cx| {
            w.read_with(cx, |root, cx| root.workspace().unwrap().read(cx).doc_of(&target).is_some_and(|d| d.spec.dirty())).unwrap()
        });
        ui.primary(w, "s");
        ui.wait("the save", |cx| {
            w.read_with(cx, |root, cx| root.workspace().unwrap().read(cx).doc_of(&target).is_some_and(|d| !d.spec.dirty())).unwrap()
        });
        assert!(ui.env.gh.file(&repo, &branch, "docs/a.md").unwrap().ends_with("More.\n"));
        assert_eq!(ui.env.gh.file(&repo, "main", "docs/a.md").as_deref(), Some(A));
        assert_eq!(ui.env.gh.pulls(&repo).len(), 1);

        // New document asks for a title in the Inspector, then opens the new file editing
        // after its heading.
        w.update(&mut ui.cx, |_, window, cx| docs.update(cx, |d, cx| d.new_document(None, None, window, cx))).unwrap();
        ui.cx.run_until_parked();
        ui.cx.simulate_input(w.into(), "Gamma notes");
        ui.cx.run_until_parked();
        ui.keys(w, "enter");
        ui.wait_doc(w, "docs/gamma-notes.md", |t| t.starts_with("# Gamma notes"));
        ui.wait("the new document's editor", |cx| docs.read_with(cx, |d, _| d.is_editing()));
        assert_eq!(ui.env.gh.pulls(&repo).len(), 2);

        // The issue page lists the documents that mention it.
        let issue = IssueId::from(ui.env.i1.0.clone());
        let route = w
            .read_with(&ui.cx, |root, cx| {
                circular_ui::views::list::issue_route(&"metor".parse().unwrap(), &root.workspace().unwrap().read(cx).replica, &issue)
            })
            .unwrap()
            .unwrap();
        ui.cx.update(|cx| navigate(route, cx));
        ui.wait("Mentioned in", |cx| {
            w.read_with(cx, |root, cx| root.issue().is_some_and(|v| v.read(cx).mentions().len() == 1)).unwrap()
        });
    })
    .await;
}

/// The Pull requests view's rows: `# label count` for a section, `#n` for a pull request, with
/// ` · why` when For me says why.
fn pull_rows(w: WindowHandle<Root>, cx: &TestAppContext) -> Vec<String> {
    use circular_ui::review::PullRow;
    w.read_with(cx, |root, cx| {
            let Some(list) = root.pulls() else {
                return Vec::new();
            };
            let ws = root.workspace().unwrap().read(cx);
            list.read(cx)
                .rows()
                .iter()
                .map(|r| match r {
                    PullRow::Header { label, count, .. } => format!("# {label} {count}"),
                    PullRow::Item { pull, why } => {
                        let n = ws.replica.pulls.get(pull).map_or_else(|| "?".to_owned(), |p| format!("#{}", p.spec.number));
                        why.as_ref().map_or_else(|| n.clone(), |why| format!("{n} · {why}"))
                    }
                })
                .collect()
        })
        .unwrap()
}

/// Changes' rows: `H path` for a header, `N text [action]` for a notice, `+ 2 text` for a line
/// (its sign and number), `F n` for a fold and `T` for a thread.
fn changes_rows(w: WindowHandle<Root>, cx: &TestAppContext) -> Vec<String> {
    use metor_gpui::diff::{DiffRow, LineKind};
    w.read_with(cx, |root, cx| {
        let Some(changes) = root.pull().and_then(|p| p.read(cx).changes()) else {
            return Vec::new();
        };
        changes
            .read(cx)
            .rows(cx)
            .rows()
            .iter()
            .map(|r| match r {
                DiffRow::File(h) => format!("H {}", h.path),
                DiffRow::Notice(n) => match &n.action {
                    Some(a) => format!("N {} [{a}]", n.text),
                    None => format!("N {}", n.text),
                },
                DiffRow::Fold(f) => format!("F {}", f.hidden),
                DiffRow::Line(l) => {
                    let (sign, n) = match l.kind {
                        LineKind::Added => ('+', l.new),
                        LineKind::Removed => ('-', l.old),
                        LineKind::Context => (' ', l.new),
                    };
                    format!("{sign} {} {}", n.unwrap_or(0), l.text)
                }
                DiffRow::Block { .. } => "T".to_owned(),
            })
            .collect()
    })
    .unwrap()
}

#[sqlx::test(migrations = false)]
async fn db_ui_pulls_inbox_and_overview(pool: PgPool) {
    use circular_github::fake::FakeReviewer;
    use circular_types::pull::ReviewConfig;
    use circular_ui::route::{PullView, PullsTab};

    Ui::run(pool, "/metor/pulls", alice, |ui| {
        let (repo, alice_id) = (ui.env.repo.clone(), ui.env.alice_id.clone());
        let bob = ui.env.gh.add_user("bob");
        // Bob asks Alice to review; Alice has a draft of her own and an open one waiting.
        let asked = ui.env.gh.add_pr(&repo, 20, "Review me", "main", "f");
        ui.env.gh.with_pr(&asked, |p| {
            p.author = Some(bob.clone());
            p.body = "Please look at **this**.".to_owned();
        });
        ui.env.gh.request_pr_review(&asked, FakeReviewer::User(alice_id.clone()), Some(&bob));
        let draft = ui.env.gh.add_pr(&repo, 21, "Half done", "main", "g");
        ui.env.gh.with_pr(&draft, |p| {
            p.author = Some(alice_id.clone());
            p.draft = true;
        });
        let mine = ui.env.gh.add_pr(&repo, 22, "Waiting on review", "main", "h");
        ui.env.gh.with_pr(&mine, |p| p.author = Some(alice_id.clone()));
        let u = UpdateWorkspace {
            reviews: Some(ReviewConfig { enabled: true, ..ReviewConfig::default() }),
            ..UpdateWorkspace::default()
        };
        ui.block(async {
            ui.env.root.update_workspace(&ui.env.ws, &u).await.unwrap();
            ui.env.sync.drain().await.unwrap();
        });

        let w = ui.open();
        ui.live(w);
        let want = ["# Needs your review 1", "#20 · review requested", "# Waiting on others 1", "#22", "# Drafts 1", "#21"];
        ui.wait("the For me sections", |cx| pull_rows(w, cx) == want);

        // The Open tab lists all three, under their repository.
        ui.cx.update(|cx| {
            navigate(Route::Pulls { ws: "metor".parse().unwrap(), tab: PullsTab::Open, q: String::new() }, cx)
        });
        ui.wait("the Open tab", |cx| {
            w.read_with(cx, |root, cx| root.pulls().is_some_and(|p| p.read(cx).tab() == PullsTab::Open)).unwrap()
        });
        let rows = pull_rows(w, &ui.cx);
        assert_eq!(rows, ["# ci 3", "#22", "#21", "#20"]);

        // G P comes back to For me, the default, which the route leaves out (D189).
        ui.keys(w, "g p");
        ui.wait("For me again", |cx| {
            w.read_with(cx, |root, cx| root.pulls().is_some_and(|p| p.read(cx).tab() == PullsTab::ForMe)).unwrap()
        });
        assert_eq!(ui.route(w).to_string(), "/metor/pulls");

        // Opening one shows its Overview, with the body from the detail.
        let path = circular_ui::route::IssuePath { owner: "metor-io".into(), repo: "ci".into(), number: 20 };
        ui.cx.update(|cx| {
            navigate(Route::Pull { ws: "metor".parse().unwrap(), pull: path.clone(), view: PullView::Overview }, cx)
        });
        ui.wait("the pull request's detail", |cx| {
            w.read_with(cx, |root, cx| {
                let Some(page) = root.pull() else {
                    return false;
                };
                let ws = root.workspace().unwrap().read(cx);
                page.read(cx).loaded()
                    && ws.replica.pull_bodies.get(page.read(cx).pull()).is_some_and(|(_, b)| b.contains("**this**"))
            })
            .unwrap()
        });
        assert_eq!(ui.route(w), Route::Pull { ws: "metor".parse().unwrap(), pull: path.clone(), view: PullView::Overview });

        // Its number as an issue's route goes to the pull request instead.
        let issue = Route::Issue { ws: "metor".parse().unwrap(), issue: path.clone() };
        ui.cx.update(|cx| navigate(issue, cx));
        ui.wait("the redirect to the pull request", |cx| {
            w.read_with(cx, |root, _| matches!(root.route(), Route::Pull { .. })).unwrap()
        });

        // Bob pushes v2: a Rust file and a lockfile.
        let (before, after) = ui.env.gh.push_pr(
            &asked,
            &[("src/lib.rs", Some("fn main() {\n    let x = 1;\n}\n")), ("Cargo.lock", Some("lock\n"))],
        );
        let payload = ui.env.gh.synchronize_payload(&asked, &before, &after);
        let rt = ui.runtime.clone();
        rt.block_on(async {
            ui.env.deliver("pull_request", payload).await;
            ui.env.sync.drain().await.unwrap();
        });

        ui.wait("v2 in the replica", |cx| {
            w.read_with(cx, |root, cx| root.workspace().unwrap().read(cx).replica.revisions.len() == 2).unwrap()
        });

        // Changes lists every change since the base, in the tree's order, and draws the
        // files' rows once their blobs are in; the lockfile waits behind Load diff.
        let changes = PullView::Changes(Default::default());
        ui.cx.update(|cx| navigate(Route::Pull { ws: "metor".parse().unwrap(), pull: path.clone(), view: changes }, cx));
        ui.wait("the diff's first rows", |cx| {
            changes_rows(w, cx).iter().any(|r| r == "+ 2     let x = 1;")
        });
        let rows = changes_rows(w, &ui.cx);
        assert_eq!(rows[0], "H src/lib.rs");
        assert_eq!(&rows[1..4], ["+ 1 fn main() {", "+ 2     let x = 1;", "+ 3 }"]);
        assert!(rows.contains(&"H Cargo.lock".to_owned()));
        assert!(rows.contains(&"N Generated [Load diff]".to_owned()));
        assert!(rows.contains(&"+ 1 1".to_owned()), "pr-20.txt's line: {rows:?}");
        let range = w
            .read_with(&ui.cx, |root, cx| root.pull().and_then(|p| p.read(cx).changes()).and_then(|c| c.read(cx).range()))
            .unwrap();
        assert_eq!(range, Some(circular_ui::review::changes::RevRange { from: circular_ui::route::Rev::Base, to: 2 }));

        // J puts the cursor on the first change, and the route follows it; S splits.
        ui.keys(w, "j");
        ui.wait("the cursor's line in the route", |cx| {
            w.read_with(cx, |root, _| match root.route() {
                Route::Pull { view: PullView::Changes(at), .. } => {
                    at.file.as_deref() == Some("src/lib.rs") && at.line.is_some_and(|l| l.line == 1)
                }
                _ => false,
            })
            .unwrap()
        });
        ui.keys(w, "s");
        ui.cx.run_until_parked();
        assert!(ui.cx.update(|cx| Settings::get(cx).diff_split));
        ui.keys(w, "s");
        ui.cx.run_until_parked();
        assert!(!ui.cx.update(|cx| Settings::get(cx).diff_split));

        // Leaving closes it: the detail goes.
        ui.cx.update(|cx| navigate(Route::issues("metor".parse().unwrap()), cx));
        ui.wait("the detail to go", |cx| {
            w.read_with(cx, |root, cx| root.workspace().unwrap().read(cx).replica.pull_bodies.is_empty()).unwrap()
        });
    })
    .await;
}

/// The draft cards Changes shows: each one's first comment, and whether it is pending.
fn draft_cards(w: WindowHandle<Root>, cx: &TestAppContext) -> Vec<(String, bool)> {
    w.read_with(cx, |root, cx| {
        let Some(changes) = root.pull().and_then(|p| p.read(cx).changes()) else {
            return Vec::new();
        };
        let rows = changes.read(cx).rows(cx);
        let mut cards: Vec<(String, bool)> = rows
            .cards()
            .values()
            .filter(|c| c.draft)
            .filter_map(|c| c.comments.first().map(|m| (m.body.clone(), m.pending)))
            .collect();
        cards.sort();
        cards
    })
    .unwrap()
}

/// Viewed progress as the Pull requests view's column reads it.
fn viewed_progress(w: WindowHandle<Root>, pull: &circular_types::PullId, cx: &TestAppContext) -> Option<(usize, usize)> {
    w.read_with(cx, |root, cx| {
        let r = &root.workspace()?.read(cx).replica;
        let total = r.pulls.get(pull)?.spec.changed_files as usize;
        let p = circular_ui::review::thread::Progress::of(r.viewer_of(pull).map(|v| &v.spec), total)?;
        Some((p.viewed, p.total))
    })
    .unwrap()
}

#[sqlx::test(migrations = false)]
async fn db_ui_pulls_review(pool: PgPool) {
    use circular_github::fake::FakeReviewer;
    use circular_types::pull::{ReviewConfig, ReviewState};
    use circular_ui::route::{IssuePath, PullView};

    Ui::run(pool, "/metor/issues", alice, |ui| {
        let (repo, alice_id) = (ui.env.repo.clone(), ui.env.alice_id.clone());
        let bob = ui.env.gh.add_user("bob");
        let asked = ui.env.gh.add_pr(&repo, 20, "Review me", "main", "f");
        ui.env.gh.with_pr(&asked, |p| p.author = Some(bob.clone()));
        ui.env.gh.request_pr_review(&asked, FakeReviewer::User(alice_id.clone()), Some(&bob));
        let u = UpdateWorkspace {
            reviews: Some(ReviewConfig { enabled: true, ..ReviewConfig::default() }),
            ..UpdateWorkspace::default()
        };
        ui.block(async {
            ui.env.root.update_workspace(&ui.env.ws, &u).await.unwrap();
            ui.env.sync.drain().await.unwrap();
        });
        let (before, after) = ui.env.gh.push_pr(&asked, &[("src/lib.rs", Some("fn main() {\n    let x = 1;\n}\n"))]);
        let payload = ui.env.gh.synchronize_payload(&asked, &before, &after);
        let rt = ui.runtime.clone();
        rt.block_on(async {
            ui.env.deliver("pull_request", payload).await;
            ui.env.sync.drain().await.unwrap();
        });

        let ws: circular_types::Slug = "metor".parse().unwrap();
        let path = IssuePath { owner: "metor-io".into(), repo: "ci".into(), number: 20 };
        let changes = Route::Pull { ws: ws.clone(), pull: path.clone(), view: PullView::Changes(Default::default()) };
        let w = ui.open();
        ui.live(w);
        ui.cx.update(|cx| navigate(changes.clone(), cx));
        ui.wait("the diff's rows", |cx| changes_rows(w, cx).iter().any(|r| r == "+ 2     let x = 1;"));
        let pull = w.read_with(&ui.cx, |root, cx| root.pull().unwrap().read(cx).pull().clone()).unwrap();
        ui.wait("the caller's viewer", |cx| viewed_progress(w, &pull, cx).is_some());

        // Enter on a line opens the composer; Escape leaves it, adding the comment to the
        // pending review (D170). The draft shows as Pending at once.
        ui.keys(w, "j");
        ui.keys(w, "enter");
        ui.wait("the composer", |cx| {
            w.read_with(cx, |root, cx| {
                root.pull().and_then(|p| p.read(cx).changes()).is_some_and(|c| c.read(cx).composer().is_some())
            })
            .unwrap()
        });
        ui.cx.simulate_input(w.into(), "Is this right?");
        ui.keys(w, "escape");
        ui.wait("the draft card", |cx| draft_cards(w, cx) == [("Is this right?".to_owned(), true)]);
        ui.wait_gh("the draft on GitHub", |gh| gh.pending_review(asked.as_str(), &alice_id).is_some());

        // It survives a reconnect: a new window reads it back from GitHub's pending review.
        w.update(&mut ui.cx, |_, window, _| window.remove_window()).unwrap();
        let w = ui.open();
        ui.live(w);
        ui.cx.update(|cx| navigate(changes.clone(), cx));
        ui.wait("the draft after a reconnect", |cx| draft_cards(w, cx) == [("Is this right?".to_owned(), true)]);
        let pill = w
            .read_with(&ui.cx, |root, cx| {
                let ws = root.workspace().unwrap().read(cx);
                circular_ui::review::thread::draft_count(ws.viewer(&pull).as_ref())
            })
            .unwrap();
        assert_eq!(pill, 1);

        // V marks the file viewed, which the queue's progress follows.
        ui.keys(w, "j");
        ui.keys(w, "v");
        ui.wait_gh("the viewed mark on GitHub", |gh| {
            gh.viewed_marks(asked.as_str(), &alice_id).get("src/lib.rs").map(String::as_str) == Some("VIEWED")
        });
        ui.wait("the queue's progress", |cx| viewed_progress(w, &pull, cx) == Some((1, 2)));

        // ⇧R opens the submit card; ⌘Enter submits the drafts and the summary, which another
        // member then reads.
        ui.keys(w, "shift-r");
        ui.wait("the submit card", |cx| {
            w.read_with(cx, |root, cx| root.pull().is_some_and(|p| p.read(cx).review_bar().read(cx).is_open())).unwrap()
        });
        ui.cx.simulate_input(w.into(), "Two questions.");
        ui.keys(w, if cfg!(target_os = "macos") { "cmd-enter" } else { "ctrl-enter" });
        ui.toast("Review submitted");
        assert!(ui.env.gh.pending_review(asked.as_str(), &alice_id).is_none());
        let detail = ui.block(ui.env.root.pull_detail(&ui.env.ws, &pull)).unwrap();
        let review = detail.reviews.iter().find(|r| r.spec.author.as_ref().is_some_and(|a| a.to_string() == alice_id)).expect("Alice's review");
        assert_eq!(review.spec.state, ReviewState::Commented);
        assert_eq!(review.spec.body, "Two questions.");
        assert!(detail.comments.iter().any(|c| c.spec.body == "Is this right?"));
        ui.wait("no drafts left", |cx| draft_cards(w, cx).is_empty());

        // A write GitHub refuses rolls back, and says so.
        ui.env.gh.deny_writes(&alice_id);
        ui.cx.update(|cx| navigate(changes.clone(), cx));
        ui.keys(w, "v");
        ui.toast("Couldn't");
        ui.wait("the rollback", |cx| viewed_progress(w, &pull, cx) == Some((1, 2)));
    })
    .await;
}


#[sqlx::test(migrations = false)]
async fn db_ui_pulls_merge_and_find(pool: PgPool) {
    use circular_types::pull::{MergeMethod, ReviewConfig};
    use circular_ui::review::merge::MergeAction;
    use circular_ui::route::{IssuePath, PullView, PullsTab};
    use circular_ui::views::merge::MergeIssue;

    Ui::run(pool, "/metor/issues", alice, |ui| {
        let repo = ui.env.repo.clone();
        let bob = ui.env.gh.add_user("bob");
        let pr = ui.env.gh.add_pr(&repo, 30, "Zebra crossing", "main", "g");
        ui.env.gh.with_pr(&pr, |p| {
            p.author = Some(bob.clone());
            p.body = "Teaches the giraffe to merge.".into();
        });
        let u = UpdateWorkspace {
            reviews: Some(ReviewConfig { enabled: true, ..ReviewConfig::default() }),
            ..UpdateWorkspace::default()
        };
        ui.block(async {
            ui.env.root.update_workspace(&ui.env.ws, &u).await.unwrap();
            ui.env.sync.drain().await.unwrap();
        });
        let (before, after) = ui.env.gh.push_pr(&pr, &[("src/merge.rs", Some("fn one() {}\n"))]);
        let payload = ui.env.gh.synchronize_payload(&pr, &before, &after);
        let rt = ui.runtime.clone();
        rt.block_on(async {
            ui.env.deliver("pull_request", payload).await;
            ui.env.sync.drain().await.unwrap();
        });

        let ws: circular_types::Slug = "metor".parse().unwrap();
        let path = IssuePath { owner: "metor-io".into(), repo: "ci".into(), number: 30 };
        let w = ui.open();
        ui.live(w);
        let overview = Route::Pull { ws: ws.clone(), pull: path, view: PullView::Overview };
        ui.wait("the pull request in the replica", |cx| {
            w.read_with(cx, |root, cx| root.workspace().is_some_and(|ws| !ws.read(cx).replica.pulls.is_empty())).unwrap()
        });

        // ⌘K finds the pull request by its title and opens it.
        ui.primary(w, "k");
        ui.cx.simulate_input(w.into(), "Zebra crossing");
        ui.keys(w, "enter");
        ui.cx.run_until_parked();
        assert_eq!(ui.route(w), overview);

        // The Pull requests view's words go to the server's search, which finds the body.
        rt.block_on(ui.env.search.index_now()).unwrap();
        ui.cx.update(|cx| navigate(Route::Pulls { ws: ws.clone(), tab: PullsTab::Open, q: "giraffe".into() }, cx));
        ui.wait("the search's hit", |cx| pull_rows(w, cx) == ["# Results 1", "#30"]);
        ui.cx.update(|cx| navigate(Route::Pulls { ws: ws.clone(), tab: PullsTab::Open, q: "okapi".into() }, cx));
        ui.wait("no hits", |cx| pull_rows(w, cx) == ["# Results 0"]);
        ui.cx.update(|cx| navigate(overview.clone(), cx));
        let control = |w: WindowHandle<Root>, cx: &TestAppContext| {
            w.read_with(cx, |root, cx| root.pull().and_then(|p| p.read(cx).merge_bar().read(cx).control(cx))).unwrap()
        };
        ui.wait("the merge button", |cx| {
            control(w, cx).is_some_and(|c| c.primary == Some(MergeAction::Merge(MergeMethod::Squash)))
        });

        // Bob pushes while Alice looks, before any webhook: her merge is refused, and the page
        // says what changed and offers the new revision.
        let (pushed, moved) = ui.env.gh.push_pr(&pr, &[("src/merge.rs", Some("fn one() {}\nfn two() {}\n"))]);
        let bar = w.read_with(&ui.cx, |root, cx| root.pull().unwrap().read(cx).merge_bar().clone()).unwrap();
        bar.update(&mut ui.cx, |b, cx| b.confirm(MergeAction::Merge(MergeMethod::Squash), None, cx));
        ui.wait("the moved head", |cx| {
            bar.read_with(cx, |b, _| matches!(b.issue(), Some(MergeIssue::Moved { moved: m, .. }) if m.head == moved))
        });
        // What changed fills in once GitHub's webhook records the new revision.
        let payload = ui.env.gh.synchronize_payload(&pr, &pushed, &moved);
        rt.block_on(async {
            ui.env.deliver("pull_request", payload).await;
            ui.env.sync.drain().await.unwrap();
        });
        ui.wait("the changed flow", |cx| {
            bar.read_with(cx, |b, _| {
                matches!(b.issue(), Some(MergeIssue::Moved { moved: m, .. }) if m.head == moved && m.to == Some(3) && m.files == ["src/merge.rs"])
            })
        });
        assert_eq!(ui.env.gh.pr(&pr).state, "OPEN");

        // "Merge v3 anyway" sends it again against the new head, and it merges.
        bar.update(&mut ui.cx, |b, cx| b.retry(cx));
        ui.wait_gh("the merge on GitHub", |gh| gh.pr(&pr).state == "MERGED");
        ui.wait("the button gone", |cx| control(w, cx).is_none());
        assert!(bar.read_with(&ui.cx, |b, _| b.issue().is_none()));
    })
    .await;
}
impl Ui {
    /// Lets the app run until the fake GitHub holds what `done` looks for.
    fn wait_gh(&mut self, what: &str, done: impl Fn(&circular_github::fake::FakeGitHub) -> bool) {
        let deadline = Instant::now() + WAIT;
        loop {
            self.cx.run_until_parked();
            if done(&self.env.gh) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
            self.cx.executor().advance_clock(Duration::from_millis(50));
        }
    }
}

#[sqlx::test(migrations = false)]
async fn db_ui_pulls_draft_jump_lands_on_its_card(pool: PgPool) {
    use circular_client::PullEdit;
    use circular_types::pull::{ReviewConfig, Side, ThreadSubject};
    use circular_types::review::NewThread;
    use circular_ui::review::thread::draft_lines;
    use circular_ui::route::{IssuePath, PullView};
    use circular_ui::views::review_bar::ReviewBarEvent;

    Ui::run(pool, "/metor/issues", alice, |ui| {
        let repo = ui.env.repo.clone();
        let pr = ui.env.gh.add_pr(&repo, 30, "Many files", "main", "many");
        let u = UpdateWorkspace {
            reviews: Some(ReviewConfig { enabled: true, ..ReviewConfig::default() }),
            ..UpdateWorkspace::default()
        };
        ui.block(async {
            ui.env.root.update_workspace(&ui.env.ws, &u).await.unwrap();
            ui.env.sync.drain().await.unwrap();
        });
        // Forty files of sixty lines: the late ones are diffed only as they're needed.
        let text: String = (1..=60).map(|i| format!("line {i}\n")).collect();
        let names: Vec<String> = (0..40).map(|i| format!("f{i:02}.rs")).collect();
        let files: Vec<(&str, Option<&str>)> = names.iter().map(|n| (n.as_str(), Some(text.as_str()))).collect();
        let (before, after) = ui.env.gh.push_pr(&pr, &files);
        let payload = ui.env.gh.synchronize_payload(&pr, &before, &after);
        let rt = ui.runtime.clone();
        rt.block_on(async {
            ui.env.deliver("pull_request", payload).await;
            ui.env.sync.drain().await.unwrap();
        });

        let path = IssuePath { owner: "metor-io".into(), repo: "ci".into(), number: 30 };
        let changes = Route::Pull { ws: "metor".parse().unwrap(), pull: path, view: PullView::Changes(Default::default()) };
        let w = ui.open();
        ui.live(w);
        ui.cx.update(|cx| navigate(changes.clone(), cx));
        ui.wait("the pull request page", |cx| w.read_with(cx, |root, _| root.pull().is_some()).unwrap());
        let pull = w.read_with(&ui.cx, |root, cx| root.pull().unwrap().read(cx).pull().clone()).unwrap();
        ui.wait("the caller's viewer", |cx| viewed_progress(w, &pull, cx).is_some());

        let draft = |ui: &mut Ui, file: &str, line: u32| {
            let t = NewThread {
                path: file.into(),
                subject: ThreadSubject::Line { side: Side::Right, line, start: None },
                body: format!("On {file}:{line}"),
            };
            w.update(&mut ui.cx, |root, _, cx| {
                let ws = root.workspace().unwrap().clone();
                ws.update(cx, |ws, cx| ws.pull_edit(&pull, PullEdit::DraftThread(t), "add a draft", cx));
            })
            .unwrap();
        };
        let lines = |cx: &TestAppContext| {
            w.read_with(cx, |root, cx| {
                let ws = root.workspace().unwrap().read(cx);
                ws.replica.viewer_of(&pull).map(|v| draft_lines(&v.spec, &ws.replica)).unwrap_or_default()
            })
            .unwrap()
        };
        draft(ui, "f20.rs", 5);
        ui.wait("the first draft on GitHub", |cx| lines(cx).iter().any(|d| d.place == "f20.rs:5" && !d.id.starts_with("pending_")));
        let first = lines(&ui.cx).into_iter().find(|d| d.place == "f20.rs:5").unwrap();
        ui.env.gh.outdate_pr_thread(&ui.env.gh.pr_thread_of(&first.id));
        draft(ui, "f38.rs", 50);
        ui.wait("both drafts, one outdated", |cx| {
            let l = lines(cx);
            l.iter().any(|d| d.place == "f20.rs:5 · outdated") && l.iter().any(|d| d.place == "f38.rs:50" && !d.id.starts_with("pending_"))
        });

        // Each jump lands on its card, under the sticky header: a row or two above it. Going
        // between them makes each jump move.
        for place in ["f38.rs:50", "f20.rs:5 · outdated", "f38.rs:50"] {
            let d = lines(&ui.cx).into_iter().find(|d| d.place == place).unwrap();
            let bar = w.read_with(&ui.cx, |root, cx| root.pull().unwrap().read(cx).review_bar().clone()).unwrap();
            ui.cx.update(|cx| bar.update(cx, |_, cx| cx.emit(ReviewBarEvent::Jump(d.clone()))));
            ui.wait(&format!("the jump to {place}"), |cx| {
                w.read_with(cx, |root, cx| {
                    let Some(c) = root.pull().and_then(|p| p.read(cx).changes()) else {
                        return false;
                    };
                    let c = c.read(cx);
                    match (c.top_row(cx), c.thread_row(&d.thread, cx)) {
                        (Some(top), Some(card)) => top <= card && card - top <= 2,
                        _ => false,
                    }
                })
                .unwrap()
            });
        }
    })
    .await;
}
