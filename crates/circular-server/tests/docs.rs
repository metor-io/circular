//! Documents (plans 14 and 18): the mirror of pinned files, browsing and reading, live files
//! edited only in pull requests, the document commands, and search. They serve the API and watch
//! streams, so they share the serial `db_api_` group.

mod support;

use circular_client::{LiveDoc, Outbox, Watch, WatchEvent};
use circular_types::api::{
    CreateDocument, DeleteDocument, EntryKind, HitTarget, MoveDocument, OpenDocPull, UpdateWorkspace, WatchFrame,
};
use circular_types::codes::Code;
use circular_types::live::Target;
use circular_types::*;
use sqlx::PgPool;
use support::*;

const A: &str = "# Alpha\n\nAlpha talks about #1 and the [beta](beta.md) page.\n";

/// An env whose repo has `docs/a.md`, `docs/beta.md`, an image and a README, with documents
/// turned on, which pins `docs` (gap-fill 1).
async fn with_docs(pool: PgPool) -> Env {
    let env = Env::new(pool).await;
    env.gh.push_file(&env.repo, "main", "docs/a.md", A);
    env.gh.push_file(&env.repo, "main", "docs/beta.md", "# Beta\n\nThe second page.\n");
    env.gh.push_file(&env.repo, "main", "docs/pic.png", "\u{0}png");
    env.gh.push_file(&env.repo, "main", "README.md", "# Readme\n");
    let u = UpdateWorkspace {
        docs: Some(DocsConfig { enabled: true, repos: Default::default() }),
        ..UpdateWorkspace::default()
    };
    let ws = env.root.update_workspace(&env.ws, &u).await.unwrap();
    let repo = RepoId::from(env.repo.clone());
    assert_eq!(ws.spec.docs.unwrap().repos[&repo], ["docs"]);
    env.sync.drain().await.unwrap();
    env
}

fn repo(env: &Env) -> RepoId {
    RepoId::from(env.repo.clone())
}

async fn titles(env: &Env) -> Vec<(String, String)> {
    let r = env.replica(&env.alice).await;
    let mut v: Vec<_> = r.documents.values().map(|d| (d.spec.path.clone(), d.spec.title.clone())).collect();
    v.sort();
    v
}

#[sqlx::test(migrations = false)]
async fn db_api_docs_mirror_follows_pushes_and_settings(pool: PgPool) -> R {
    let mut env = with_docs(pool).await;
    assert_eq!(
        titles(&env).await,
        [("docs/a.md".into(), "Alpha".into()), ("docs/beta.md".into(), "Beta".into())]
    );

    // A push to the default branch updates the mirror.
    env.gh.push_file(&env.repo, "main", "docs/a.md", "# Alpha Two\n");
    env.gh.remove_file(&env.repo, "main", "docs/beta.md");
    env.gh.push_file(&env.repo, "main", "docs/deep/c.md", "No heading here.\n");
    let push = env.gh.push_payload(&env.repo, "main");
    env.deliver("push", push).await;
    assert_eq!(
        titles(&env).await,
        [("docs/a.md".into(), "Alpha Two".into()), ("docs/deep/c.md".into(), "c".into())]
    );

    // A push elsewhere is ignored.
    env.gh.push_file(&env.repo, "feature", "docs/a.md", "# Elsewhere\n");
    let push = env.gh.push_payload(&env.repo, "feature");
    env.deliver("push", push).await;
    assert_eq!(titles(&env).await[0].1, "Alpha Two");

    // Turning documents off drops the mirror.
    let u = UpdateWorkspace {
        docs: Some(DocsConfig { enabled: false, repos: Default::default() }),
        ..UpdateWorkspace::default()
    };
    env.root.update_workspace(&env.ws, &u).await?;
    env.sync.drain().await?;
    assert_eq!(env.count("document").await, 0);
    assert!(env.replica(&env.alice).await.documents.is_empty());
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_docs_browse_and_read(pool: PgPool) -> R {
    let env = with_docs(pool).await;
    let root = env.alice.repo_tree(&env.ws, &repo(&env), "").await?;
    let names: Vec<(&str, EntryKind)> = root.iter().map(|e| (e.name.as_str(), e.kind)).collect();
    assert_eq!(names, [("docs", EntryKind::Folder), ("README.md", EntryKind::Markdown)]);
    let docs = env.alice.repo_tree(&env.ws, &repo(&env), "docs").await?;
    let kinds: Vec<EntryKind> = docs.iter().map(|e| e.kind).collect();
    assert_eq!(kinds, [EntryKind::Markdown, EntryKind::Markdown, EntryKind::File]);

    // A pinned file comes with its document; any other Markdown file without.
    let a = env.alice.read_file(&env.ws, &repo(&env), "docs/a.md", None).await?;
    assert_eq!((a.text.as_str(), a.branch.as_str()), (A.trim_end(), "main"));
    assert_eq!(a.document.unwrap().spec.title, "Alpha");
    let readme = env.alice.read_file(&env.ws, &repo(&env), "README.md", None).await?;
    assert!(readme.document.is_none());
    let err = env.alice.read_file(&env.ws, &repo(&env), "docs/nope.md", None).await.unwrap_err();
    assert!(err.is(Code::NotFound), "{err}");
    // Outside the workspace's docs repos there is nothing to browse.
    let other = RepoId::from(env.gh.add_repo(ORG, "other"));
    assert!(env.alice.repo_tree(&env.ws, &other, "").await.unwrap_err().is(Code::NotFound));
    Ok(())
}

/// One client's live file: its watch and its document.
struct Peer {
    watch: Watch,
    outbox: Outbox,
    doc: LiveDoc,
}

impl Peer {
    /// Joins `path` as pull request `pr` has it.
    async fn join(env: &Env, client: &circular_client::Client, path: &str, pr: u64) -> Self {
        let read = client.read_file(&env.ws, &repo(env), path, Some(pr)).await.unwrap();
        let mut watch = client.watch(&env.ws, None);
        let outbox = watch.outbox();
        frames_until(&mut watch, caught_up).await;
        let target = Target::RepoFile { repo: repo(env), branch: read.branch, path: path.into() };
        let doc = LiveDoc::new(target, &read.text);
        outbox.send(doc.join());
        let mut peer = Self { watch, outbox, doc };
        peer.until(|d, _| d.joined()).await;
        peer
    }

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
                while let Some(f) = self.doc.outgoing() {
                    self.outbox.send(f);
                }
                if done(&self.doc, &f) {
                    return;
                }
            }
        })
        .await
        .expect("timed out");
    }

    async fn type_at_end(&mut self, text: &str) {
        let end = self.doc.text().len();
        self.doc.edit(&[(end..end, text)], 0);
        self.doc.break_group();
        while let Some(f) = self.doc.outgoing() {
            self.outbox.send(f);
        }
        if !self.doc.settled() {
            self.until(|d, _| d.settled()).await;
        }
    }

    async fn save(&mut self, env: &Env) -> Result<Object<circular_types::live::Doc>, circular_client::Error> {
        let req = self.doc.save_request().unwrap();
        env.alice.save_doc(&env.ws, self.doc.doc.as_ref().unwrap(), &req).await
    }
}

/// Joins `target` on the live server directly, as the watch hub does, for the error it
/// answers.
async fn join_directly(env: &Env, target: Target) -> Result<(), circular_server::error::ServerError> {
    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    let member = circular_server::live::Member { stream: 1, tx, user: UserId::from(env.alice_id.clone()), writer: true };
    env.live.join(&member, target, None, env.sync.github()).await
}

#[sqlx::test(migrations = false)]
async fn db_api_docs_edit_opens_a_pull_request_first(pool: PgPool) -> R {
    let mut env = with_docs(pool).await;
    env.sync.attach_live(env.live.clone());

    // The published text is never a live document (D179).
    let published = Target::RepoFile { repo: repo(&env), branch: "main".into(), path: "docs/a.md".into() };
    let err = join_directly(&env, published).await.unwrap_err();
    assert!(matches!(err, circular_server::error::ServerError::Api { code: Code::DocNeedsPull, .. }), "{err}");

    // Edit, with a title, opens a branch and a draft pull request as the user, and nothing
    // reaches the default branch.
    let open = OpenDocPull { repo: repo(&env), path: "docs/a.md".into(), title: "Docs: Alpha".into() };
    let pull = env.alice.open_doc_pull(&env.ws, &open).await?;
    assert_eq!(pull.branch, "circular/docs/docs/a");
    let pulls = env.gh.pulls(&env.repo);
    assert_eq!(pulls.len(), 1);
    assert!(pulls[0].draft && pulls[0].author == env.alice_id && pulls[0].title == "Docs: Alpha");
    assert_eq!(env.gh.file(&env.repo, &pull.branch, "docs/a.md").as_deref(), Some(A));
    let r = env.replica(&env.alice).await;
    let listed: Vec<u64> = r.doc_pulls(&repo(&env), "docs/a.md").iter().map(|p| p.spec.number).collect();
    assert_eq!(listed, [pull.number]);

    // Edit again goes into the same pull request: one per document.
    let again = env.alice.open_doc_pull(&env.ws, &open).await?;
    assert_eq!((again.number, again.branch.as_str()), (pull.number, pull.branch.as_str()));
    assert_eq!(env.gh.pulls(&env.repo).len(), 1);

    // Saves commit on its branch.
    let mut a = Peer::join(&env, &env.alice, "docs/a.md", pull.number).await;
    assert_eq!(a.doc.text(), A.trim_end());
    a.type_at_end("\nMore.").await;
    let saved = a.save(&env).await?;
    assert!(saved.spec.session.unwrap().dirty_since.is_none());
    let want = format!("{A}More.\n");
    assert_eq!(env.gh.file(&env.repo, &pull.branch, "docs/a.md").as_deref(), Some(want.as_str()));
    assert_eq!(env.gh.file(&env.repo, "main", "docs/a.md").as_deref(), Some(A));
    assert_eq!(env.gh.pulls(&env.repo).len(), 1);

    // A push to the branch from GitHub merges into the draft.
    let on_branch = env.gh.file(&env.repo, &pull.branch, "docs/a.md").unwrap();
    env.gh.push_file(&env.repo, &pull.branch, "docs/a.md", &format!("Top.\n{on_branch}"));
    let push = env.gh.push_payload(&env.repo, &pull.branch);
    env.deliver("push", push).await;
    a.until(|d, _| d.text().starts_with("Top.\n")).await;

    // Once it merges, the mirror has the merged text and the draft takes no more saves.
    env.gh.merge_pull(pull.pull.as_str());
    let merged = env.gh.pr_payload(pull.pull.as_str(), "closed");
    env.deliver("pull_request", merged).await;
    let r = env.replica(&env.alice).await;
    assert!(r.doc_pulls(&repo(&env), "docs/a.md").is_empty());
    let mirrored = r.documents.values().find(|d| d.spec.path == "docs/a.md").unwrap();
    assert_ne!(mirrored.spec.blob, "");
    assert!(env.gh.file(&env.repo, "main", "docs/a.md").unwrap().starts_with("Top.\n"));
    a.type_at_end("\nLater.").await;
    assert!(a.save(&env).await.unwrap_err().is(Code::DocNeedsPull));

    // The next Edit opens a new pull request.
    let next = env.alice.open_doc_pull(&env.ws, &open).await?;
    assert_ne!(next.number, pull.number);
    assert_eq!(env.gh.pulls(&env.repo).len(), 2);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_docs_from_any_pull_request(pool: PgPool) -> R {
    let mut env = with_docs(pool).await;
    // The docs repo isn't a review repo: its pull requests sync for the Docs section (D180).
    let guide = env.gh.add_pr(&env.repo, 12, "Add a guide", "main", "guide");
    env.gh.push_pr(&guide, &[("docs/guide.md", Some("# Guide\n"))]);
    let edit = env.gh.add_pr(&env.repo, 13, "Fix alpha", "main", "alpha-fix");
    env.gh.push_pr(&edit, &[("docs/a.md", Some("# Alpha\n\nFixed.\n"))]);
    let code = env.gh.add_pr(&env.repo, 14, "Code only", "main", "code");
    for pr in [&guide, &edit, &code] {
        let opened = env.gh.pr_payload(pr, "opened");
        env.deliver("pull_request", opened).await;
    }
    env.sync.drain().await?;

    // The replica holds the ones that touch documents, and lists the file only #12 has.
    let r = env.replica(&env.alice).await;
    let mut numbers: Vec<u64> = r.pulls.values().map(|p| p.spec.number).collect();
    numbers.sort_unstable();
    assert_eq!(numbers, [12, 13]);
    let docs = r.workspace.as_ref().and_then(|w| w.spec.docs.clone()).expect("docs settings");
    let added = r.pull_documents(&docs);
    assert_eq!(added, [circular_client::PullDocument { repo: repo(&env), path: "docs/guide.md".into(), pulls: vec![12] }]);
    let on_a: Vec<u64> = r.doc_pulls(&repo(&env), "docs/a.md").iter().map(|p| p.spec.number).collect();
    assert_eq!(on_a, [13]);
    // The browser lists it too.
    let tree = env.alice.repo_tree(&env.ws, &repo(&env), "docs").await?;
    assert!(tree.iter().any(|e| e.path == "docs/guide.md"));

    // Each pull request's text, for the switcher (D181).
    let published = env.alice.read_file(&env.ws, &repo(&env), "docs/a.md", None).await?;
    assert_eq!((published.text.as_str(), published.pull), (A.trim_end(), None));
    let in_13 = env.alice.read_file(&env.ws, &repo(&env), "docs/a.md", Some(13)).await?;
    assert_eq!((in_13.text.as_str(), in_13.branch.as_str(), in_13.pull), ("# Alpha\n\nFixed.", "alpha-fix", Some(13)));
    let new = env.alice.read_file(&env.ws, &repo(&env), "docs/guide.md", Some(12)).await?;
    assert_eq!(new.text, "# Guide");
    assert!(env.alice.read_file(&env.ws, &repo(&env), "docs/guide.md", None).await.unwrap_err().is(Code::NotFound));
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_docs_create_move_and_delete(pool: PgPool) -> R {
    let env = with_docs(pool).await;
    let create = CreateDocument { repo: repo(&env), folder: "docs".into(), title: "Design Notes".into() };
    let made = env.alice.create_document(&env.ws, &create).await?;
    assert_eq!(made.path, "docs/design-notes.md");
    let branch = made.pull.branch.clone();
    assert_eq!(env.gh.file(&env.repo, &branch, &made.path).as_deref(), Some("# Design Notes\n"));
    assert!(matches!(&made.doc.spec.target, Target::RepoFile { branch: b, .. } if *b == branch));
    // The browser shows it before it merges; a second one with the title gets `-2`.
    let docs = env.alice.repo_tree(&env.ws, &repo(&env), "docs").await?;
    assert!(docs.iter().any(|e| e.path == "docs/design-notes.md"));
    let again = env.alice.create_document(&env.ws, &create).await?;
    assert_eq!(again.path, "docs/design-notes-2.md");
    assert_ne!(again.pull.branch, branch);

    // A move is a commit in the document's pull request.
    let mv = MoveDocument { repo: repo(&env), from: "docs/a.md".into(), to: "docs/alpha.md".into() };
    let moved = env.alice.move_document(&env.ws, &mv).await?;
    assert_eq!(moved.path, "docs/alpha.md");
    let branch = moved.pull.branch.clone();
    assert_eq!(env.gh.file(&env.repo, &branch, "docs/alpha.md").as_deref(), Some(A));
    assert_eq!(env.gh.file(&env.repo, &branch, "docs/a.md"), None);
    assert_eq!(env.gh.file(&env.repo, "main", "docs/a.md").as_deref(), Some(A));

    let taken = MoveDocument { repo: repo(&env), from: "docs/beta.md".into(), to: "README.md".into() };
    assert!(env.alice.move_document(&env.ws, &taken).await.unwrap_err().is(Code::DocPathTaken));
    let not_md = MoveDocument { repo: repo(&env), from: "docs/beta.md".into(), to: "docs/beta.txt".into() };
    assert!(env.alice.move_document(&env.ws, &not_md).await.unwrap_err().is(Code::DocNotMarkdown));

    let del = DeleteDocument { repo: repo(&env), path: "docs/beta.md".into() };
    let deleted = env.alice.delete_document(&env.ws, &del).await?;
    assert_eq!(env.gh.file(&env.repo, &deleted.pull.branch, "docs/beta.md"), None);
    assert_eq!(env.gh.pulls(&env.repo).len(), 4);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_api_search_docs_sections_and_mentions(pool: PgPool) -> R {
    let env = with_docs(pool).await;
    env.search.index_now().await?;
    let today = chrono::Utc::now().date_naive();
    let found = env.search.search(&env.ws, "alpha", None, today, 20, None).await?;
    let doc_hit = found.hits.iter().find_map(|h| match &h.target {
        HitTarget::Document { document, section } => Some((document.clone(), section.clone())),
        HitTarget::Issue { .. } | HitTarget::Pull { .. } => None,
    });
    let (document, section) = doc_hit.expect("a document hit");
    assert_eq!(section.headings, ["Alpha"]);
    let r = env.replica(&env.alice).await;
    assert_eq!(r.documents[&document].spec.path, "docs/a.md");

    // `is:issue` drops documents; `is:doc` keeps only them; issue filters exclude them.
    let issues = env.search.search(&env.ws, "is:issue alpha", None, today, 20, None).await?;
    assert!(issues.hits.iter().all(|h| h.target.issue().is_some()));
    let docs = env.search.search(&env.ws, "is:doc", None, today, 20, None).await?;
    assert_eq!(docs.hits.len(), 2);
    assert!(docs.hits.iter().all(|h| h.target.issue().is_none()));
    let filtered = env.search.search(&env.ws, "is:open alpha", None, today, 20, None).await?;
    assert!(filtered.hits.iter().all(|h| h.target.issue().is_some()));

    // `#1` in the text links the document to the first issue.
    let mentions = env.alice.mentions(&env.ws, &IssueId::from(env.i1.0.clone())).await?;
    assert_eq!(mentions, [document]);
    assert!(env.alice.mentions(&env.ws, &IssueId::from(env.i2.0.clone())).await?.is_empty());
    Ok(())
}
