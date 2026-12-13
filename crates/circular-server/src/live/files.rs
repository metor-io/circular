//! Live documents of repo files (plan 14 §4): reading a file to start a session, who may type,
//! saving as a commit on the document's review branch, and moving a session back to the
//! default branch when its review ends.

use circular_github::files::{PullRequestQuery, RepoDefaultQuery};
use circular_github::queries::ById;
use circular_github::{GitHub, Mutation, MutationError, Writer};
use circular_types::codes::Code;
use circular_types::document::{Document, MAX_FILE_BYTES, ReadOnly, TextStyle};
use circular_types::live::{self, CheckState, GithubVersion, Review, ReviewState, Session, Target};
use circular_types::text::Doc as Text;
use circular_types::{DocId, Object, Repo, RepoId, User, UserId};
use sqlx::PgConnection;

use super::{Live, store};
use crate::error::{Result, ServerError};
use crate::sync::store as objects;

/// A repo's name and default branch as GitHub has them now, with the installation that reads
/// it.
#[derive(Clone, Debug)]
pub struct RepoHead {
    pub installation: u64,
    /// `owner/name`.
    pub full_name: String,
    pub default: String,
    pub head: String,
}

/// A file read at a branch's head.
#[derive(Clone, Debug)]
pub struct FileAt {
    pub commit: String,
    /// `None` when the branch has no such file.
    pub blob: Option<String>,
    /// With `\n` endings and no byte-order mark.
    pub text: String,
    pub style: TextStyle,
    pub read_only: Option<ReadOnly>,
}

impl FileAt {
    /// What GitHub holds, as a session records it.
    pub fn version(&self) -> GithubVersion {
        GithubVersion::RepoFile {
            commit: self.commit.clone(),
            blob: self.blob.clone().unwrap_or_default(),
        }
    }

    /// The file's text and style from its bytes, or why it can't be edited.
    pub fn parse(bytes: Option<&[u8]>, size: u64) -> (String, TextStyle, Option<ReadOnly>) {
        let Some(bytes) = bytes.filter(|_| size as usize <= MAX_FILE_BYTES) else {
            return (String::new(), TextStyle::default(), Some(ReadOnly::TooLarge));
        };
        match std::str::from_utf8(bytes) {
            Ok(raw) if !raw.contains('\0') => {
                let (style, text) = TextStyle::split(raw);
                (text, style, None)
            }
            _ => (String::new(), TextStyle::default(), Some(ReadOnly::Binary)),
        }
    }
}

/// The installation a workspace that documents `repo` reads it with.
pub async fn installation_for(conn: &mut PgConnection, repo: &RepoId) -> Result<Option<u64>> {
    Ok(sqlx::query_scalar::<_, i64>(
        "SELECT (payload->>'installation_id')::bigint FROM objects
          WHERE type = 'workspace' AND payload->'docs'->'repos' ? $1 LIMIT 1",
    )
    .bind(repo.as_str())
    .fetch_optional(conn)
    .await?
    .map(|i| i as u64))
}

/// `repo`'s default branch and head.
pub async fn repo_head(github: &GitHub, conn: &mut PgConnection, repo: &RepoId) -> Result<RepoHead> {
    let installation = installation_for(conn, repo).await?.ok_or_else(|| {
        ServerError::api(Code::Forbidden, "no workspace documents this repository")
    })?;
    RepoHead::read(github, installation, repo).await
}

impl RepoHead {
    /// `repo`'s default branch and head, read with `installation`.
    pub async fn read(github: &GitHub, installation: u64, repo: &RepoId) -> Result<Self> {
    let vars = ById {
        id: repo.to_string(),
        after: None,
    };
    let node = github
        .graphql::<RepoDefaultQuery>(installation, &vars)
        .await?
        .into_node("Repository")?
        .ok_or_else(|| ServerError::NotFound {
            what: format!("repo {repo}"),
        })?;
    let branch = node.default_branch_ref.ok_or_else(|| {
        ServerError::api(Code::NotFound, "the repository has no default branch yet")
    })?;
    Ok(RepoHead {
        installation,
        full_name: node.name_with_owner,
        default: branch.name,
        head: branch.target.oid,
    })
    }
}

/// The file at `path` on `branch`'s head.
pub async fn read_at(github: &GitHub, repo: &RepoHead, branch: &str, path: &str) -> Result<FileAt> {
    let commit = match branch == repo.default {
        true => repo.head.clone(),
        false => github
            .branch_head(repo.installation, &repo.full_name, branch)
            .await?
            .ok_or_else(|| ServerError::NotFound {
                what: format!("branch {branch}"),
            })?,
    };
    let file = github
        .read_file(repo.installation, &repo.full_name, &commit, path)
        .await?;
    Ok(match file {
        None => FileAt {
            commit,
            blob: None,
            text: String::new(),
            style: TextStyle::default(),
            read_only: None,
        },
        Some(f) => {
            let (text, style, read_only) = FileAt::parse(f.bytes.as_deref(), f.size);
            FileAt {
                commit,
                blob: Some(f.sha),
                text,
                style,
                read_only,
            }
        }
    })
}

/// A commit a document makes on its review branch, and the pull request it opens if it is
/// the first.
#[derive(Clone, Debug)]
pub struct Change {
    pub headline: String,
    pub body: String,
    /// Paths and their new contents, as committed.
    pub additions: Vec<(String, String)>,
    pub deletions: Vec<String>,
    pub pr_title: String,
    pub pr_body: String,
}

/// What [`Live::commit_change`] made.
#[derive(Clone, Debug)]
pub struct Committed {
    pub commit: String,
    pub branch: String,
    /// The document, with its branch and review.
    pub doc: Object<live::Doc>,
}

/// Whether two versions are the same text: equal hashes, or for files equal blobs.
pub fn same_text(a: &GithubVersion, b: &GithubVersion) -> bool {
    match (a, b) {
        (GithubVersion::RepoFile { blob: x, .. }, GithubVersion::RepoFile { blob: y, .. }) => x == y,
        _ => a == b,
    }
}

/// Sends one mutation and returns its result.
async fn one(github: &GitHub, writer: Writer<'_>, m: Mutation) -> Result<std::result::Result<Option<String>, MutationError>> {
    let mut out = github.mutate(writer, &[m]).await?;
    Ok(out.pop().unwrap_or(Ok(None)))
}

fn refused(e: MutationError) -> ServerError {
    match e.is_forbidden() {
        true => ServerError::api(Code::GithubForbidden, e.message),
        false => ServerError::api(Code::GithubGraphql, e.message),
    }
}

/// The trailer naming `user` as a co-author. A user's numeric id, which GitHub's noreply
/// address needs, is in their avatar URL.
fn co_author(user: &User) -> String {
    let id = user
        .avatar_url
        .split("/u/")
        .nth(1)
        .map(|rest| rest.chars().take_while(char::is_ascii_digit).collect::<String>())
        .filter(|id| !id.is_empty());
    let email = match id {
        Some(id) => format!("{id}+{}@users.noreply.github.com", user.login),
        None => format!("{}@users.noreply.github.com", user.login),
    };
    let name = user.name.clone().unwrap_or_else(|| user.login.clone());
    format!("Co-authored-by: {name} <{email}>")
}

/// A review's state from GitHub's pull request.
pub fn review_of(pr: &circular_github::files::GhPullRequest, opened_by: &UserId) -> Review {
    let state = match pr.state.as_str() {
        "MERGED" => ReviewState::Merged,
        "CLOSED" => ReviewState::Closed,
        _ if pr.is_draft => ReviewState::Draft,
        _ => ReviewState::Open,
    };
    let checks = pr.checks().map(|c| match c {
        "SUCCESS" => CheckState::Passing,
        "FAILURE" | "ERROR" => CheckState::Failing,
        _ => CheckState::Pending,
    });
    Review {
        branch: pr.head_ref_name.clone(),
        id: pr.id.clone(),
        number: pr.number,
        url: pr.url.clone(),
        state,
        mergeable: match pr.mergeable.as_str() {
            "MERGEABLE" => Some(true),
            "CONFLICTING" => Some(false),
            _ => None,
        },
        checks,
        approved: pr.review_decision.as_deref() == Some("APPROVED"),
        opened_by: opened_by.clone(),
    }
}

impl Live {
    /// GitHub's text of `target`, to start a session from.
    pub(super) async fn file_start(&self, github: &GitHub, target: &Target) -> Result<(String, GithubVersion)> {
        let Target::RepoFile { repo, branch, path } = target else {
            return Err(ServerError::api(Code::Forbidden, "not a file"));
        };
        let head = repo_head(github, &mut *self.pool().acquire().await?, repo).await?;
        let file = read_at(github, &head, branch, path).await?;
        if let Some(why) = file.read_only {
            let what = match why {
                ReadOnly::Binary => "the file isn't text",
                ReadOnly::TooLarge => "the file is too large to edit",
            };
            return Err(ServerError::api(Code::Forbidden, what));
        }
        Ok((file.text.clone(), file.version()))
    }

    /// Commits `text` as `by` on the document's review branch, opening the branch and its
    /// draft pull request first when it has none (D137). GitHub's text having changed since
    /// the session last saw it is merged into the draft and answered with `doc_changed`.
    /// Returns what GitHub holds after the commit.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn write_file(
        &self,
        github: &GitHub,
        doc: &Object<live::Doc>,
        session: &Session,
        text: &str,
        by: &UserId,
        writer: Writer<'_>,
    ) -> Result<GithubVersion> {
        let Target::RepoFile { repo, branch, path } = &doc.spec.target else {
            return Err(ServerError::api(Code::Forbidden, "not a file"));
        };
        let (head, users, title) = {
            let mut conn = self.pool().acquire().await?;
            let head = repo_head(github, &mut conn, repo).await?;
            let mut users = Vec::new();
            for u in &session.contributors {
                if u != by
                    && let Some(user) = objects::find::<User>(&mut conn, u).await?
                {
                    users.push(user.spec);
                }
            }
            (head, users, Document::title_of(text, path))
        };
        let trailers: Vec<String> = users.iter().map(co_author).collect();
        let review = doc.spec.review.as_ref().filter(|r| r.open());
        let target_branch = review.map_or(branch.clone(), |r| r.branch.clone());
        // What GitHub holds where the save goes. Before a review exists, that's the default
        // branch, which the review branch starts from.
        let current = read_at(github, &head, &target_branch, path).await?;
        let known = session
            .saving
            .as_ref()
            .is_some_and(|s| s.sha256 == store::sha256(&current.text));
        if !same_text(&current.version(), &session.synced) && !known {
            self.observed(&doc.id, &current.text, current.version()).await?;
            return Err(ServerError::api(
                Code::DocChanged,
                "the file changed on GitHub and was merged into the draft; check it and save again",
            ));
        }
        let mut pr_body = format!("Edited in Circular. `{path}`.");
        if !users.is_empty() {
            let names: Vec<&str> = users.iter().map(|u| u.login.as_str()).collect();
            pr_body.push_str(&format!("\n\nWith {}.", names.join(", ")));
        }
        let change = Change {
            headline: match current.blob {
                Some(_) => format!("Update {path}"),
                None => format!("Create {path}"),
            },
            body: trailers.join("\n"),
            additions: vec![(path.clone(), current.style.join(text))],
            deletions: Vec::new(),
            pr_title: format!("Docs: {title}"),
            pr_body,
        };
        let base = match review {
            Some(r) => (r.branch.clone(), current.commit.clone()),
            None => (head.default.clone(), head.head.clone()),
        };
        let committed = match self.commit_change(github, &head, doc, by, writer, base, change).await {
            Err(ServerError::Api { code: Code::DocChanged, .. }) => {
                let branch = doc.spec.review.as_ref().filter(|r| r.open()).map_or(target_branch.as_str(), |r| r.branch.as_str());
                let moved = read_at(github, &head, branch, path).await?;
                self.observed(&doc.id, &moved.text, moved.version()).await?;
                return Err(ServerError::api(
                    Code::DocChanged,
                    "the file changed on GitHub and was merged into the draft; check it and save again",
                ));
            }
            other => other?,
        };
        let saved = read_at(github, &head, &committed.branch, path).await?;
        Ok(GithubVersion::RepoFile {
            commit: committed.commit,
            blob: saved.blob.unwrap_or_default(),
        })
    }

    /// Commits `change` on `doc`'s review branch, `base` being the branch it goes on and the
    /// head it expects there. Without an open review the branch is created from the default
    /// branch first, and its draft pull request opened after (D137). A head that moved is
    /// retried when the paths `change` touches didn't change, and is `doc_changed` when they
    /// did.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn commit_change(
        &self,
        github: &GitHub,
        head: &RepoHead,
        doc: &Object<live::Doc>,
        by: &UserId,
        writer: Writer<'_>,
        base: (String, String),
        change: Change,
    ) -> Result<Committed> {
        let Target::RepoFile { repo, path, .. } = &doc.spec.target else {
            return Err(ServerError::api(Code::Forbidden, "not a file"));
        };
        let open = doc.spec.review.as_ref().filter(|r| r.open());
        let (branch, mut expected) = match open {
            Some(_) => base,
            None => {
                let name = self.free_branch(github, head, path).await?;
                let created = one(
                    github,
                    writer,
                    Mutation::CreateBranch {
                        repo: repo.to_string(),
                        name: name.clone(),
                        oid: base.1.clone(),
                    },
                )
                .await?;
                created.map_err(refused)?;
                (name, base.1)
            }
        };
        let touched: Vec<&String> = change.additions.iter().map(|(p, _)| p).chain(&change.deletions).collect();
        let mut commit = None;
        for _ in 0..3 {
            let result = one(
                github,
                writer,
                Mutation::Commit {
                    repo: head.full_name.clone(),
                    branch: branch.clone(),
                    expected_head: expected.clone(),
                    headline: change.headline.clone(),
                    body: change.body.clone(),
                    additions: change.additions.clone(),
                    deletions: change.deletions.clone(),
                },
            )
            .await?;
            match result {
                Ok(oid) => {
                    commit = oid;
                    break;
                }
                // Another commit landed on the branch: retry on it if it left these paths be.
                Err(e) if e.is_stale_head() => {
                    let now = github
                        .branch_head(head.installation, &head.full_name, &branch)
                        .await?
                        .ok_or_else(|| ServerError::NotFound { what: format!("branch {branch}") })?;
                    for p in &touched {
                        let was = github.read_file(head.installation, &head.full_name, &expected, p).await?;
                        let is = github.read_file(head.installation, &head.full_name, &now, p).await?;
                        if was.map(|f| f.sha) != is.map(|f| f.sha) {
                            return Err(ServerError::api(Code::DocChanged, "the file changed on GitHub"));
                        }
                    }
                    expected = now;
                }
                Err(e) => return Err(refused(e)),
            }
        }
        let commit = commit.ok_or_else(|| {
            ServerError::api(Code::GithubGraphql, "the branch kept moving; save again")
        })?;
        let mut review = open.cloned();
        if open.is_none() {
            let pr = one(
                github,
                writer,
                Mutation::CreatePullRequest {
                    repo: repo.to_string(),
                    base: head.default.clone(),
                    head: branch.clone(),
                    title: change.pr_title,
                    body: change.pr_body,
                    draft: true,
                },
            )
            .await?
            .map_err(refused)?
            .ok_or_else(|| ServerError::api(Code::GithubUnexpected, "GitHub named no pull request"))?;
            review = Some(self.fetch_review(github, head.installation, &pr, by).await?);
        }
        let (branch_now, review_now) = (branch.clone(), review.clone());
        let doc = store::update(self.pool(), &doc.id, |spec, _| {
            if let Target::RepoFile { branch, .. } = &mut spec.target {
                branch.clone_from(&branch_now);
            }
            spec.review.clone_from(&review_now);
            Ok(())
        })
        .await?;
        Ok(Committed { commit, branch, doc })
    }

    /// A review branch name for `path` that no branch has yet.
    async fn free_branch(&self, github: &GitHub, head: &RepoHead, path: &str) -> Result<String> {
        let base = Document::review_branch(path);
        for n in 1..50 {
            let name = match n {
                1 => base.clone(),
                n => format!("{base}-{n}"),
            };
            if github.branch_head(head.installation, &head.full_name, &name).await?.is_none() {
                return Ok(name);
            }
        }
        Err(ServerError::api(Code::GithubUnexpected, "no free review branch name"))
    }

    /// A pull request's state as a review.
    pub(crate) async fn fetch_review(&self, github: &GitHub, installation: u64, pr: &str, opened_by: &UserId) -> Result<Review> {
        let vars = ById {
            id: pr.to_owned(),
            after: None,
        };
        let pr = github
            .graphql::<PullRequestQuery>(installation, &vars)
            .await?
            .into_node("PullRequest")?
            .ok_or_else(|| ServerError::NotFound {
                what: format!("pull request {pr}"),
            })?;
        Ok(review_of(&pr, opened_by))
    }

    /// Brings a file document up to GitHub (plan 14 §4.3, §4.4): its review's state, and
    /// its session's branch. A push to the session's branch merges into the draft. A review
    /// that merged or closed moves the session back to the default branch, keeping the draft.
    pub async fn refresh_file(&self, github: &GitHub, head: &RepoHead, doc: &Object<live::Doc>) -> Result<()> {
        let Target::RepoFile { branch, path, .. } = &doc.spec.target else {
            return Ok(());
        };
        let mut ended = false;
        if let Some(review) = doc.spec.review.clone().filter(Review::open) {
            let fresh = self.fetch_review(github, head.installation, &review.id, &review.opened_by).await?;
            ended = !fresh.open();
            if fresh != review {
                let default = head.default.clone();
                store::update(self.pool(), &doc.id, |spec, _| {
                    spec.review = Some(fresh.clone());
                    if ended && let Target::RepoFile { branch, .. } = &mut spec.target {
                        branch.clone_from(&default);
                    }
                    Ok(())
                })
                .await?;
            }
        }
        let Some(session) = &doc.spec.session else {
            return Ok(());
        };
        if ended {
            let file = read_at(github, head, &head.default, path).await?;
            return self.rebase(&doc.id, &file.text, file.version()).await;
        }
        let branch_head = match *branch == head.default {
            true => Some(head.head.clone()),
            false => github.branch_head(head.installation, &head.full_name, branch).await?,
        };
        let moved = match (&session.synced, &branch_head) {
            (GithubVersion::RepoFile { commit, .. }, Some(now)) => commit != now,
            _ => false,
        };
        if moved {
            let file = read_at(github, head, branch, path).await?;
            if file.read_only.is_none() {
                self.observed(&doc.id, &file.text, file.version()).await?;
            }
        }
        Ok(())
    }

    /// Starts a new epoch whose GitHub text is `github` and whose draft is the current one, as
    /// a review ending does (§4.4): anything the draft holds beyond `github` stays as unsaved
    /// changes. Joined streams rejoin.
    pub(crate) async fn rebase(&self, doc: &DocId, github: &str, version: GithubVersion) -> Result<()> {
        let room = self.joined_room(doc);
        let mut guard = match &room {
            Some(r) => Some(r.lock().await),
            None => None,
        };
        let id = doc.clone();
        let old_epoch = crate::db::with_retry(self.pool(), |mut tx| {
            let (id, version) = (&id, &version);
            async move {
                let old = tx.lock::<live::Doc>(id, crate::db::LockMode::NoKeyUpdate, None).await?;
                let Some(session) = old.spec.session.clone() else {
                    tx.commit().await?;
                    return Ok(None);
                };
                let (text, _) = store::load(tx.conn(), id, session.epoch).await?;
                let draft = text.text().to_owned();
                let (ops, synced_at) = Text::snapshot(github, &draft);
                let epoch = old.spec.epochs + 1;
                store::append(tx.conn(), id, epoch, &ops).await?;
                store::drop_epoch(tx.conn(), id, session.epoch).await?;
                let mut spec = old.spec.clone();
                spec.epochs = epoch;
                if let Some(s) = spec.session.as_mut() {
                    s.epoch = epoch;
                    s.synced = version.clone();
                    s.synced_at = synced_at;
                    s.replicas = 0;
                    s.participants.clear();
                    match draft == github {
                        true => {
                            s.dirty_since = None;
                            s.contributors.clear();
                        }
                        false => {
                            s.dirty_since.get_or_insert(tx.now);
                        }
                    }
                }
                tx.update(&old, &spec, &store::provenance()).await?;
                tx.commit().await?;
                Ok(Some(session.epoch))
            }
        })
        .await?;
        let Some(old_epoch) = old_epoch else { return Ok(()) };
        if let Some(room) = guard.as_mut() {
            let closed = super::frame(&circular_types::api::WatchFrame::DocClosed {
                doc: doc.clone(),
                epoch: old_epoch,
                reason: live::DocClose::Snapshot,
            });
            room.broadcast(None, closed).await;
            room.members.clear();
        }
        drop(guard);
        self.forget(doc);
        Ok(())
    }

    /// Whether `user` may push to `repo`, asked with their token (D131).
    pub(crate) async fn can_push(&self, github: &GitHub, auth: &crate::auth::Auth, user: &UserId, repo: &RepoId) -> bool {
        match auth.user_token(user).await {
            Err(_) => false,
            Ok(token) => match github.can_push(&token, repo.as_str()).await {
                Ok(yes) => yes,
                Err(e) => {
                    tracing::warn!(error = %e, %repo, "couldn't ask GitHub who may push; allowing");
                    true
                }
            },
        }
    }
}

/// Whether a draft has edits not yet saved, which a move or delete would lose.
fn has_draft(doc: &Object<live::Doc>) -> bool {
    doc.spec.session.as_ref().is_some_and(|s| s.dirty_since.is_some())
}

impl Live {
    /// The file document at `path` of `repo`, created resting if there is none.
    pub async fn file_doc(&self, repo: &RepoId, default: &str, path: &str) -> Result<Object<live::Doc>> {
        let target = Target::RepoFile {
            repo: repo.clone(),
            branch: default.to_owned(),
            path: path.to_owned(),
        };
        store::find_or_create(self.pool(), &target).await
    }

    /// Whether `path` is taken in `repo`: on the default branch, or by another document's
    /// open review.
    async fn taken(&self, github: &GitHub, head: &RepoHead, repo: &RepoId, path: &str) -> Result<bool> {
        if github.read_file(head.installation, &head.full_name, &head.head, path).await?.is_some() {
            return Ok(true);
        }
        let target = Target::RepoFile { repo: repo.clone(), branch: String::new(), path: path.to_owned() };
        let doc = store::find_by_target(&mut *self.pool().acquire().await?, &target).await?;
        Ok(doc.is_some_and(|d| d.spec.review.as_ref().is_some_and(Review::open)))
    }

    /// Creates a document titled `title` in `folder` as `by`: `<slug>.md`, or `<slug>-2.md`
    /// and on when that is taken, committed on a new review branch (D140).
    pub async fn create_document(
        &self,
        github: &GitHub,
        repo: &RepoId,
        folder: &str,
        title: &str,
        by: &UserId,
        writer: Writer<'_>,
    ) -> Result<Committed> {
        let head = repo_head(github, &mut *self.pool().acquire().await?, repo).await?;
        let name = Document::file_name(title);
        let stem = name.trim_end_matches(".md");
        let folder = folder.trim_matches('/');
        let mut path = None;
        for n in 1..100 {
            let file = match n {
                1 => name.clone(),
                n => format!("{stem}-{n}.md"),
            };
            let candidate = match folder.is_empty() {
                true => file,
                false => format!("{folder}/{file}"),
            };
            if !self.taken(github, &head, repo, &candidate).await? {
                path = Some(candidate);
                break;
            }
        }
        let path = path.ok_or_else(|| ServerError::api(Code::DocPathTaken, "every name for that title is taken"))?;
        let doc = self.file_doc(repo, &head.default, &path).await?;
        let title = title.trim();
        let change = Change {
            headline: format!("Create {path}"),
            body: String::new(),
            additions: vec![(path.clone(), format!("# {title}\n"))],
            deletions: Vec::new(),
            pr_title: format!("Docs: {title}"),
            pr_body: format!("Created in Circular. `{path}`."),
        };
        let base = (head.default.clone(), head.head.clone());
        self.commit_change(github, &head, &doc, by, writer, base, change).await
    }

    /// Moves or renames the document at `from` to `to` as `by`, on its review branch.
    pub async fn move_document(
        &self,
        github: &GitHub,
        repo: &RepoId,
        from: &str,
        to: &str,
        by: &UserId,
        writer: Writer<'_>,
    ) -> Result<Committed> {
        let to = to.trim_matches('/');
        if !Document::is_markdown(to) {
            return Err(ServerError::api(Code::DocNotMarkdown, "a document's name must end in .md"));
        }
        let head = repo_head(github, &mut *self.pool().acquire().await?, repo).await?;
        if self.taken(github, &head, repo, to).await? {
            return Err(ServerError::api(Code::DocPathTaken, format!("`{to}` already exists")));
        }
        let doc = self.file_doc(repo, &head.default, from).await?;
        if has_draft(&doc) {
            return Err(ServerError::api(Code::DocHasDraft, "save or discard the draft before moving it"));
        }
        let (branch, file) = self.current(github, &head, &doc, from).await?;
        let raw = file.style.join(&file.text);
        let change = Change {
            headline: format!("Move {from} to {to}"),
            body: String::new(),
            additions: vec![(to.to_owned(), raw)],
            deletions: vec![from.to_owned()],
            pr_title: format!("Docs: move {}", Document::title_of(&file.text, from)),
            pr_body: format!("Moved in Circular, from `{from}` to `{to}`."),
        };
        let committed = self.commit_change(github, &head, &doc, by, writer, (branch, file.commit), change).await?;
        let to_owned = to.to_owned();
        let doc = store::update(self.pool(), &doc.id, |spec, _| {
            if let Target::RepoFile { path, .. } = &mut spec.target {
                path.clone_from(&to_owned);
            }
            spec.doc_key = spec.target.key();
            Ok(())
        })
        .await?;
        Ok(Committed { doc, ..committed })
    }

    /// Deletes the document at `path` as `by`, on its review branch.
    pub async fn delete_document(
        &self,
        github: &GitHub,
        repo: &RepoId,
        path: &str,
        by: &UserId,
        writer: Writer<'_>,
    ) -> Result<Committed> {
        let head = repo_head(github, &mut *self.pool().acquire().await?, repo).await?;
        let doc = self.file_doc(repo, &head.default, path).await?;
        if has_draft(&doc) {
            return Err(ServerError::api(Code::DocHasDraft, "save or discard the draft before deleting it"));
        }
        let (branch, file) = self.current(github, &head, &doc, path).await?;
        let change = Change {
            headline: format!("Delete {path}"),
            body: String::new(),
            additions: Vec::new(),
            deletions: vec![path.to_owned()],
            pr_title: format!("Docs: delete {}", Document::title_of(&file.text, path)),
            pr_body: format!("Deleted in Circular. `{path}`."),
        };
        self.commit_change(github, &head, &doc, by, writer, (branch, file.commit), change).await
    }

    /// The branch `doc` is at, and the file there, which must exist.
    async fn current(&self, github: &GitHub, head: &RepoHead, doc: &Object<live::Doc>, path: &str) -> Result<(String, FileAt)> {
        let branch = doc
            .spec
            .review
            .as_ref()
            .filter(|r| r.open())
            .map_or(head.default.clone(), |r| r.branch.clone());
        let file = read_at(github, head, &branch, path).await?;
        if file.blob.is_none() {
            return Err(ServerError::NotFound { what: format!("file {path}") });
        }
        Ok((branch, file))
    }
}

/// The repo's `owner/name`, from the store.
pub async fn full_name(conn: &mut PgConnection, repo: &RepoId) -> Result<Option<String>> {
    Ok(objects::find::<Repo>(conn, repo).await?.map(|r| r.spec.full_name()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn co_authors_use_the_noreply_address() {
        let user = User {
            login: "ana".into(),
            name: Some("Ana".into()),
            avatar_url: "https://avatars.githubusercontent.com/u/4242?v=4".into(),
            bot: false,
        };
        assert_eq!(co_author(&user), "Co-authored-by: Ana <4242+ana@users.noreply.github.com>");
        let fake = User {
            avatar_url: "https://avatars.example/ana".into(),
            name: None,
            ..user
        };
        assert_eq!(co_author(&fake), "Co-authored-by: ana <ana@users.noreply.github.com>");
    }

    #[test]
    fn binary_and_large_files_are_read_only() {
        assert_eq!(FileAt::parse(Some(b"# A\r\n"), 5).0, "# A");
        assert_eq!(FileAt::parse(Some(&[0, 159, 146]), 3).2, Some(ReadOnly::Binary));
        assert_eq!(FileAt::parse(None, 5_000_000).2, Some(ReadOnly::TooLarge));
    }
}
