//! Live descriptions (plan 13 §12): joining over the watch, relaying ops between clients,
//! saving to GitHub, ingesting GitHub's edits, snapshots and the autosave. They serve the API
//! and watch streams, so they share the serial `db_api_` group.

mod support;

use circular_client::{LiveDoc, Outbox, Watch, WatchEvent};
use circular_server::live::{Live, LiveConfig};
use circular_types::api::{ClientFrame, WatchFrame};
use circular_types::codes::Code;
use circular_types::live::{Doc, Target};
use circular_types::*;
use sqlx::PgPool;
use support::*;

fn id<T: From<String>>(s: &str) -> T {
    T::from(s.to_owned())
}

/// One client's live description: its watch and its document.
struct Peer {
    watch: Watch,
    outbox: Outbox,
    doc: LiveDoc,
}

impl Peer {
    /// Opens a watch as `client`, joins `issue`'s description and waits for its state.
    async fn join(env: &Env, client: &circular_client::Client, issue: &str, text: &str) -> Self {
        let mut watch = client.watch(&env.ws, None);
        let outbox = watch.outbox();
        frames_until(&mut watch, caught_up).await;
        let doc = LiveDoc::new(Target::IssueBody { issue: id(issue) }, text);
        outbox.send(doc.join());
        let mut peer = Self { watch, outbox, doc };
        peer.until(|d, _| d.joined()).await;
        peer
    }

    /// Feeds frames to the document until `done` holds, sending whatever it has to send.
    async fn until(&mut self, mut done: impl FnMut(&LiveDoc, &WatchFrame) -> bool) {
        tokio::time::timeout(WAIT, async {
            loop {
                let Some(Ok(WatchEvent::Frame(f))) = self.watch.next().await else {
                    panic!("the watch ended");
                };
                let applied = self.doc.apply(&f);
                if applied.rejoin || applied.diverged {
                    if applied.diverged {
                        self.doc.diverged();
                    }
                    self.outbox.send(self.doc.join());
                }
                self.flush();
                if done(&self.doc, &f) {
                    return;
                }
            }
        })
        .await
        .expect("timed out");
    }

    fn flush(&mut self) {
        while let Some(f) = self.doc.outgoing() {
            self.outbox.send(f);
        }
    }

    fn edit(&mut self, range: std::ops::Range<usize>, text: &str) {
        self.doc.edit(&[(range, text)], 0);
        self.doc.break_group();
        self.flush();
    }

    async fn settle(&mut self) {
        if !self.doc.settled() {
            self.until(|d, _| d.settled()).await;
        }
    }
}

async fn doc_of(env: &Env, issue: &str) -> Object<Doc> {
    let r = env.replica(&env.root).await;
    r.doc_of(&id(issue)).cloned().expect("no doc")
}

fn body(env: &Env, issue: &str) -> String {
    env.gh.issue_json(issue)["body"].as_str().unwrap_or_default().to_owned()
}

#[sqlx::test(migrations = false)]
async fn db_api_live_edit_relay_and_save(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let i1 = env.i1.0.clone();
    let mut a = Peer::join(&env, &env.alice, &i1, "Body").await;
    let mut b = Peer::join(&env, &env.root, &i1, "Body").await;
    assert_eq!(a.doc.text(), "Body");
    assert_ne!(a.doc.replica(), b.doc.replica());

    // Concurrent edits at both ends converge on both clients.
    a.edit(4..4, " from alice");
    b.edit(0..0, "Root: ");
    a.settle().await;
    b.settle().await;
    let want = "Root: Body from alice";
    if a.doc.text() != want {
        a.until(|d, _| d.text() == want).await;
    }
    if b.doc.text() != want {
        b.until(|d, _| d.text() == want).await;
    }

    // The draft is dirty, names both, and GitHub has the old text.
    let doc = doc_of(&env, &i1).await;
    let session = doc.spec.session.clone().unwrap();
    assert!(session.dirty_since.is_some());
    assert_eq!(session.contributors.len(), 2);
    assert!(body(&env, &i1).starts_with("Body"));

    // Undo takes back only this client's edit.
    a.doc.undo().unwrap();
    a.flush();
    a.settle().await;
    assert_eq!(a.doc.text(), "Root: Body");
    a.doc.redo().unwrap();
    a.flush();
    a.settle().await;

    // Save writes the text the client has to GitHub as the presser, and the draft is clean.
    let req = a.doc.save_request().unwrap();
    let saved = env.alice.save_doc(&env.ws, a.doc.doc.as_ref().unwrap(), &req).await?;
    assert!(body(&env, &i1).starts_with(want), "{}", body(&env, &i1));
    let session = saved.spec.session.clone().unwrap();
    assert!(session.dirty_since.is_none() && session.contributors.is_empty());
    assert_eq!(saved.spec.saves.len(), 1);
    assert_eq!(saved.spec.saves[0].contributors.len(), 2);
    assert!(env.gh.writes().iter().any(|(_, actor)| *actor == env.alice_id));

    // A stale epoch is refused.
    let err = env
        .alice
        .save_doc(&env.ws, a.doc.doc.as_ref().unwrap(), &circular_types::live::SaveRequest { epoch: 99, through: 0 })
        .await
        .unwrap_err();
    assert!(err.is(Code::DocNotLive), "{err}");
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_live_github_edits_merge_into_the_draft(pool: PgPool) -> R {
    let mut env = Env::new(pool).await;
    let i1 = env.i1.0.clone();
    let mut a = Peer::join(&env, &env.alice, &i1, "Body").await;
    a.edit(4..4, " and more");
    a.settle().await;

    // Saving after GitHub changed answers doc_changed, with GitHub's text merged in.
    env.gh.edit_issue(&i1, "First", "New Body");
    let req = a.doc.save_request().unwrap();
    let doc = a.doc.doc.clone().unwrap();
    let err = env.alice.save_doc(&env.ws, &doc, &req).await.unwrap_err();
    assert!(err.is(Code::DocChanged), "{err}");
    a.until(|d, _| d.text() == "New Body and more").await;
    let req = a.doc.save_request().unwrap();
    env.alice.save_doc(&env.ws, &doc, &req).await?;
    assert!(body(&env, &i1).starts_with("New Body and more"));

    // An edit on GitHub reaches the draft through sync and the ingest pass.
    a.edit(0..0, "# ");
    a.settle().await;
    env.gh.edit_issue(&i1, "First", "New Body and more, from GitHub");
    env.edit_issue(&i1).await;
    env.live.tick(&env.sync, &env.auth).await?;
    a.until(|d, _| d.text() == "# New Body and more, from GitHub").await;
    // It was GitHub's, so the draft is still dirty only by the heading.
    let session = doc_of(&env, &i1).await.spec.session.unwrap();
    assert!(session.dirty_since.is_some());
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_live_leaving_snapshots_and_rejoining_resumes(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let i1 = env.i1.0.clone();
    let mut a = Peer::join(&env, &env.alice, &i1, "Body").await;
    a.edit(4..4, "!");
    a.settle().await;
    let doc = a.doc.doc.clone().unwrap();
    let epoch = a.doc.epoch;
    a.outbox.send(a.doc.leave().unwrap());
    frames_until(&mut a.watch, heartbeat).await;

    // The last one out of a dirty draft compacts it into two rows in a new epoch.
    env.wait_for(async |e| {
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM doc_ops WHERE doc = $1")
            .bind(doc.as_str())
            .fetch_one(&e.pool)
            .await
            .unwrap();
        let s = doc_of(e, &i1).await.spec.session.unwrap();
        s.epoch > epoch && rows == 2 && s.participants.is_empty()
    })
    .await;

    // Joining again shows the draft, and typing before the state arrives is kept.
    let mut b = LiveDoc::new(Target::IssueBody { issue: id(&i1) }, "Body");
    b.edit(&[(0..0, "> ")], 0);
    a.doc = b;
    a.outbox.send(a.doc.join());
    a.until(|d, _| d.joined()).await;
    assert_eq!(a.doc.text(), "> Body!");
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_live_autosave_and_linger(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let (i1, i2) = (env.i1.0.clone(), env.i2.0.clone());
    let mut a = Peer::join(&env, &env.alice, &i1, "Body").await;
    a.edit(4..4, " autosaved");
    a.settle().await;
    a.outbox.send(a.doc.leave().unwrap());
    frames_until(&mut a.watch, heartbeat).await;
    // A clean session too, which only lingers.
    let mut b = Peer::join(&env, &env.alice, &i2, "").await;
    b.outbox.send(b.doc.leave().unwrap());
    frames_until(&mut b.watch, heartbeat).await;
    env.wait_for(async |e| {
        doc_of(e, &i1).await.spec.session.is_some_and(|s| s.participants.is_empty())
            && doc_of(e, &i2).await.spec.session.is_some_and(|s| s.participants.is_empty())
    })
    .await;

    // With no wait, a tick saves the draft as its contributor and ends the clean session.
    let now = Live::new(
        env.pool.clone(),
        LiveConfig {
            autosave_idle_secs: 0,
            linger_secs: 0,
            ..LiveConfig::default()
        },
    );
    now.tick(&env.sync, &env.auth).await?;
    assert!(body(&env, &i1).starts_with("Body autosaved"), "{}", body(&env, &i1));
    let doc = doc_of(&env, &i1).await;
    assert!(doc.spec.saves[0].autosave);
    assert!(!doc.spec.dirty());
    assert!(doc_of(&env, &i2).await.spec.session.is_none());
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM doc_ops WHERE doc = $1")
        .bind(doc_of(&env, &i2).await.id.as_str())
        .fetch_one(&env.pool)
        .await?;
    assert_eq!(rows, 0);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_live_refuses_targets_outside_the_replica(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let mut watch = env.alice.watch(&env.ws, None);
    let outbox = watch.outbox();
    frames_until(&mut watch, caught_up).await;
    outbox.send(ClientFrame::DocJoin {
        target: Target::IssueBody { issue: id("I_elsewhere") },
        since: None,
    });
    // Nothing comes back but heartbeats.
    let frames = frames_until(&mut watch, heartbeat).await;
    assert!(frames.iter().all(|f| !matches!(f, WatchFrame::DocState { .. })), "{frames:?}");
    assert_eq!(env.count("doc").await, 0);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_live_presence_and_readers(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let i1 = env.i1.0.clone();
    // GitHub won't let alice edit, so she joins as a reader.
    env.gh.deny_writes(&env.alice_id);
    let mut a = Peer::join(&env, &env.alice, &i1, "Body").await;
    let mut b = Peer::join(&env, &env.root, &i1, "Body").await;
    let session = doc_of(&env, &i1).await.spec.session.unwrap();
    let writer = |user: &str| session.participants.iter().find(|p| p.user.as_str() == user).map(|p| p.writer);
    assert_eq!(writer(&env.alice_id), Some(false));
    assert_eq!(writer(env.root.me().await?.user.as_str()), Some(true));

    // A reader's edits go nowhere.
    let mut ghost = a.doc.clone();
    ghost.edit(&[(0..0, "ignored ")], 0);
    while let Some(f) = ghost.outgoing() {
        a.outbox.send(f);
    }
    frames_until(&mut a.watch, heartbeat).await;
    b.edit(4..4, "!");
    b.settle().await;
    assert_eq!(b.doc.text(), "Body!");

    // Selections cross, as anchors that follow the text.
    let f = b.doc.presence_frame(true, 0, 4).unwrap();
    b.outbox.send(f);
    frames_until(&mut b.watch, heartbeat).await;
    a.until(|d, _| !d.remote().is_empty()).await;
    let replica = b.doc.replica().unwrap();
    assert_eq!(a.doc.remote(), vec![(replica, 0..4, 4)]);
    // Leaving takes the selection away.
    b.outbox.send(b.doc.leave().unwrap());
    frames_until(&mut b.watch, heartbeat).await;
    a.until(|d, _| d.remote().is_empty()).await;
    Ok(())
}

/// A stream joined to a [`Live`] directly, as the hub joins one.
struct Direct {
    member: circular_server::live::Member,
    rx: tokio::sync::mpsc::Receiver<circular_server::hub::Out>,
}

impl Direct {
    fn new(stream: u64, user: &str) -> Self {
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        let member = circular_server::live::Member { stream, tx, user: id(user), writer: true };
        Self { member, rx }
    }

    /// The next frame `pick` takes.
    async fn until<T>(&mut self, mut pick: impl FnMut(WatchFrame) -> Option<T>) -> T {
        tokio::time::timeout(WAIT, async {
            loop {
                let Some(circular_server::hub::Out::Text(text)) = self.rx.recv().await else {
                    panic!("the stream closed");
                };
                if let Some(t) = pick(serde_json::from_str(&text).unwrap()) {
                    return t;
                }
            }
        })
        .await
        .expect("timed out")
    }
}

#[sqlx::test(migrations = false)]
async fn db_api_live_instances_relay_and_sweep(pool: PgPool) -> R {
    let env = Env::new(pool).await;
    let i1 = env.i1.0.clone();
    let target = Target::IssueBody { issue: id(&i1) };
    let stop = tokio_util::sync::CancellationToken::new();
    let tracker = tokio_util::task::TaskTracker::new();
    let (one, two) = (Live::new(env.pool.clone(), LiveConfig::default()), Live::new(env.pool.clone(), LiveConfig::default()));
    two.spawn(env.sync.clone(), env.auth.clone(), stop.clone(), &tracker);

    let mut a = Direct::new(1, &env.alice_id);
    let mut b = Direct::new(2, &env.alice_id);
    one.join(&a.member, target.clone(), None, env.sync.github()).await?;
    let (doc, epoch, replica) = a
        .until(|f| match f {
            WatchFrame::DocState { doc, epoch, replica, .. } => Some((doc, epoch, replica)),
            _ => None,
        })
        .await;
    two.join(&b.member, target.clone(), None, env.sync.github()).await?;
    b.until(|f| matches!(f, WatchFrame::DocState { .. }).then_some(())).await;
    // Give the listener a moment to be up before the note goes out.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    // Ops stored through one instance reach a stream on the other.
    let mut text = circular_types::text::Doc::new(replica);
    let mut conn = env.pool.acquire().await?;
    let log = circular_server::live::store::ops(&mut conn, &doc, epoch, -1).await?;
    drop(conn);
    text.apply_all(log.into_iter().map(|(_, op)| op));
    let ops = text.edit(&[(4..4, "!")], 0);
    one.ops(1, &doc, epoch, ops).await?;
    let got = b
        .until(|f| match f {
            WatchFrame::DocOps { ops, .. } => Some(ops),
            _ => None,
        })
        .await;
    assert_eq!(got.len(), 1);

    // An instance that stops leaves its participants; the sweep takes them out.
    let three = Live::new(env.pool.clone(), LiveConfig::default());
    let c = Direct::new(3, &env.alice_id);
    three.join(&c.member, target, None, env.sync.github()).await?;
    let count = async || doc_of(&env, &i1).await.spec.session.unwrap().participants.len();
    assert_eq!(count().await, 3);
    drop(three);
    env.wait_for(async |e| {
        two.tick(&e.sync, &e.auth).await.unwrap();
        doc_of(e, &i1).await.spec.session.unwrap().participants.len() == 2
    })
    .await;
    stop.cancel();
    Ok(())
}
