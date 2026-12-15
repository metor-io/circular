//! Live documents of repo files (plan 14 §4, plan 18): reading a file to start a session, who
//! may type, opening the pull request a document is edited in (D179), and saving as a commit
//! on its head branch.

use circular_github::files::RepoDefaultQuery;
use circular_github::queries::ById;
use circular_github::{GitHub, Mutation, MutationError, Writer};
use circular_types::api::DocPull;
use circular_types::codes::Code;
use circular_types::document::{Document, MAX_FILE_BYTES, REVIEW_PREFIX, ReadOnly, TextStyle};
use circular_types::live::{self, GithubVersion, Session, Target};
use circular_types::pull::PullHead;
use circular_types::{Object, PullId, Repo, RepoId, User, UserId};
use sqlx::PgConnection;

use super::{Live, store};
use crate::error::{Result, ServerError};
use crate::sync::store as objects;

/// A repo's name and default branch as GitHub has them now, with the installation that reads
/// it.
#[derive(Clone, Debug)]
pub struct RepoHead {
    pub repo: RepoId,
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
        repo: repo.clone(),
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

/// A commit a document command or save makes.
#[derive(Clone, Debug)]
pub struct Change {
    pub headline: String,
    pub body: String,
    /// Paths and their new contents, as committed.
    pub additions: Vec<(String, String)>,
    pub deletions: Vec<String>,
}

/// The draft pull request a commit on a new branch opens (D137, D179).
#[derive(Clone, Debug)]
pub struct Opening {
    pub title: String,
    pub body: String,
}

/// What [`Live::commit_change`] made.
#[derive(Clone, Debug)]
pub struct Committed {
    pub commit: String,
    pub branch: String,
    /// The node id of the pull request the commit opened, if it opened one.
    pub opened: Option<String>,
}

/// What a document command did: its commit, and the document on the branch it went to.
#[derive(Clone, Debug)]
pub struct DocCommitted {
    pub committed: Committed,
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

fn needs_pull(why: &str) -> ServerError {
    ServerError::api(Code::DocNeedsPull, why)
}

/// The open pull requests of `repo` that change `path` or in which it is being edited (a
/// `doc` on their head branch), oldest first (plan 18). Only stored pull requests count, so
/// a docs repo's pull requests are synced (D180).
pub async fn open_pulls(conn: &mut PgConnection, repo: &RepoId, path: &str) -> Result<Vec<DocPull>> {
    let rows: Vec<(String, i64, String)> = sqlx::query_as(
        "SELECT p.id, (p.payload->>'number')::bigint, p.payload->'head'->>'name' FROM objects p
          WHERE p.type = 'pull_request' AND p.payload->>'repo' = $1 AND p.payload->>'state' = 'open'
            AND (EXISTS (SELECT 1 FROM jsonb_array_elements(COALESCE(p.payload->'docs', '[]'::jsonb)) d
                         WHERE d->>'path' = $2)
              OR EXISTS (SELECT 1 FROM objects d WHERE d.type = 'doc'
                         AND d.payload->>'doc_key' = 'repo_file:' || $1 || ':' || (p.payload->'head'->>'name') || ':' || $2))
          ORDER BY (p.payload->>'number')::bigint",
    )
    .bind(repo.as_str())
    .bind(path)
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, number, branch)| DocPull { pull: PullId::from(id), number: number as u64, branch })
        .collect())
}

/// The open pull request Circular opened for `path` (D137): a document has at most one.
pub async fn circular_pull(conn: &mut PgConnection, repo: &RepoId, path: &str) -> Result<Option<DocPull>> {
    Ok(open_pulls(conn, repo, path).await?.into_iter().find(|p| p.branch.starts_with(REVIEW_PREFIX)))
}

/// The pull request headed at `branch` of `repo`, as the store holds it: the open one, else
/// the latest.
pub async fn pull_at(conn: &mut PgConnection, repo: &RepoId, branch: &str) -> Result<Option<Object<PullHead>>> {
    const SQL: &str = objects::select_objects!(
        "WHERE type = 'pull_request' AND payload->>'repo' = $1 AND payload->'head'->>'name' = $2
           AND payload->'head'->>'repo' = $1
         ORDER BY payload->>'state' = 'open' DESC, (payload->>'number')::bigint DESC"
    );
    let found = sqlx::query_as::<_, crate::db::convert::ObjectRow>(SQL)
        .bind(repo.as_str())
        .bind(branch)
        .fetch_optional(conn)
        .await?;
    Ok(found.map(Object::try_from).transpose()?)
}

/// The pull request numbered `number` in `repo`, as the store holds it.
pub async fn pull_numbered(conn: &mut PgConnection, repo: &RepoId, number: u64) -> Result<Option<Object<PullHead>>> {
    const SQL: &str = objects::select_objects!(
        "WHERE type = 'pull_request' AND payload->>'repo' = $1 AND (payload->>'number')::bigint = $2"
    );
    let found = sqlx::query_as::<_, crate::db::convert::ObjectRow>(SQL)
        .bind(repo.as_str())
        .bind(number as i64)
        .fetch_optional(conn)
        .await?;
    Ok(found.map(Object::try_from).transpose()?)
}

impl Live {
    /// GitHub's text of `target`, to start a session from. A session runs only on a pull
    /// request's branch, never the default branch (D179).
    pub(super) async fn file_start(&self, github: &GitHub, target: &Target) -> Result<(String, GithubVersion)> {
        let Target::RepoFile { repo, branch, path } = target else {
            return Err(ServerError::api(Code::Forbidden, "not a file"));
        };
        let head = repo_head(github, &mut *self.pool().acquire().await?, repo).await?;
        if *branch == head.default || branch.is_empty() {
            return Err(needs_pull("open a pull request to edit this document"));
        }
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

    /// Commits `text` as `by` on the document's branch, which must be an open pull request's
    /// head (D179). GitHub's text having changed since the session last saw it is merged into
    /// the draft and answered with `doc_changed`. Returns what GitHub holds after the commit.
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
        let (head, users, pull) = {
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
            let pull = pull_at(&mut conn, repo, branch).await?;
            (head, users, pull)
        };
        if *branch == head.default {
            return Err(needs_pull("a document is saved to its pull request; press Edit to open one"));
        }
        if let Some(p) = pull.filter(|p| !p.spec.is_open()) {
            let n = p.spec.number;
            return Err(needs_pull(&format!("#{n} has ended; press Edit to open a new pull request")));
        }
        let noreply = github.noreply_domain();
        let trailers: Vec<String> = users.iter().map(|u| u.co_author(&noreply)).collect();
        let current = read_at(github, &head, branch, path).await?;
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
        let change = Change {
            headline: match current.blob {
                Some(_) => format!("Update {path}"),
                None => format!("Create {path}"),
            },
            body: trailers.join("\n"),
            additions: vec![(path.clone(), current.style.join(text))],
            deletions: Vec::new(),
        };
        let at = Some((branch.clone(), current.commit.clone()));
        let committed = match self.commit_change(github, &head, path, writer, at, change, None).await {
            Err(ServerError::Api { code: Code::DocChanged, .. }) => {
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

    /// Commits `change` as `by`. `at` is the branch it goes on and the head expected there;
    /// with none, a branch for `path` is made from the default branch first, and `opening`'s
    /// draft pull request opened from it after (D137). A head that moved is retried when the
    /// paths `change` touches didn't change, and is `doc_changed` when they did.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn commit_change(
        &self,
        github: &GitHub,
        head: &RepoHead,
        path: &str,
        writer: Writer<'_>,
        at: Option<(String, String)>,
        change: Change,
        opening: Option<Opening>,
    ) -> Result<Committed> {
        let repo = head.repo.to_string();
        let fresh = at.is_none();
        let (branch, mut expected) = match at {
            Some(at) => at,
            None => {
                let name = self.free_branch(github, head, path).await?;
                let created = one(
                    github,
                    writer,
                    Mutation::CreateBranch {
                        repo: repo.clone(),
                        name: name.clone(),
                        oid: head.head.clone(),
                    },
                )
                .await?;
                created.map_err(refused)?;
                (name, head.head.clone())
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
        let mut opened = None;
        if let (true, Some(o)) = (fresh, opening) {
            let pr = one(
                github,
                writer,
                Mutation::CreatePullRequest {
                    repo: repo.clone(),
                    base: head.default.clone(),
                    head: branch.clone(),
                    title: o.title,
                    body: o.body,
                    draft: true,
                },
            )
            .await?
            .map_err(refused)?
            .ok_or_else(|| ServerError::api(Code::GithubUnexpected, "GitHub named no pull request"))?;
            opened = Some(pr);
        }
        Ok(Committed { commit, branch, opened })
    }

    /// A branch name for `path` that no branch has yet: [`Document::review_branch`], then
    /// `-2`, `-3` and on.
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

    /// Brings a file document's session up to GitHub (plan 14 §4.3): a push to its branch
    /// merges into the draft. A pull request that ended leaves the draft where it is, and its
    /// saves are refused (D179).
    pub async fn refresh_file(&self, github: &GitHub, head: &RepoHead, doc: &Object<live::Doc>) -> Result<()> {
        let Target::RepoFile { branch, path, .. } = &doc.spec.target else {
            return Ok(());
        };
        let Some(session) = &doc.spec.session else {
            return Ok(());
        };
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
    /// The document of `path` on `branch` of `repo`, created resting if there is none.
    pub async fn file_doc(&self, repo: &RepoId, branch: &str, path: &str) -> Result<Object<live::Doc>> {
        let target = Target::RepoFile {
            repo: repo.clone(),
            branch: branch.to_owned(),
            path: path.to_owned(),
        };
        store::find_or_create(self.pool(), &target).await
    }

    /// Whether `path` is taken in `repo`: on the default branch, or by an open pull request.
    async fn taken(&self, github: &GitHub, head: &RepoHead, path: &str) -> Result<bool> {
        if github.read_file(head.installation, &head.full_name, &head.head, path).await?.is_some() {
            return Ok(true);
        }
        let pulls = open_pulls(&mut *self.pool().acquire().await?, &head.repo, path).await?;
        Ok(!pulls.is_empty())
    }

    /// Opens the draft pull request `path` of `repo` is edited in, titled `title`, as `by`
    /// (D179): a branch from the default branch's head, an empty commit, since GitHub opens
    /// no pull request without one, and the pull request. A document Circular already has an
    /// open pull request for gets that one instead. Returns the pull request's node id, its
    /// branch, and whether it was opened now.
    pub async fn open_pull(
        &self,
        github: &GitHub,
        repo: &RepoId,
        path: &str,
        title: &str,
        writer: Writer<'_>,
    ) -> Result<(String, String, bool)> {
        let mut conn = self.pool().acquire().await?;
        if let Some(open) = circular_pull(&mut conn, repo, path).await? {
            self.file_doc(repo, &open.branch, path).await?;
            return Ok((open.pull.to_string(), open.branch, false));
        }
        let head = repo_head(github, &mut conn, repo).await?;
        drop(conn);
        let change = Change {
            headline: format!("Start editing {path}"),
            body: String::new(),
            additions: Vec::new(),
            deletions: Vec::new(),
        };
        let opening = Opening {
            title: title.trim().to_owned(),
            body: format!("Edited in Circular. `{path}`."),
        };
        let committed = self.commit_change(github, &head, path, writer, None, change, Some(opening)).await?;
        self.file_doc(repo, &committed.branch, path).await?;
        let pull = committed.opened.ok_or_else(|| ServerError::api(Code::GithubUnexpected, "GitHub named no pull request"))?;
        Ok((pull, committed.branch, true))
    }

    /// Creates a document titled `title` in `folder` as `by`: `<slug>.md`, or `<slug>-2.md`
    /// and on when that is taken, committed on a new branch with its pull request (D140).
    pub async fn create_document(
        &self,
        github: &GitHub,
        repo: &RepoId,
        folder: &str,
        title: &str,
        writer: Writer<'_>,
    ) -> Result<DocCommitted> {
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
            if !self.taken(github, &head, &candidate).await? {
                path = Some(candidate);
                break;
            }
        }
        let path = path.ok_or_else(|| ServerError::api(Code::DocPathTaken, "every name for that title is taken"))?;
        let title = title.trim();
        let change = Change {
            headline: format!("Create {path}"),
            body: String::new(),
            additions: vec![(path.clone(), format!("# {title}\n"))],
            deletions: Vec::new(),
        };
        let opening = Opening { title: format!("Docs: {title}"), body: format!("Created in Circular. `{path}`.") };
        let committed = self.commit_change(github, &head, &path, writer, None, change, Some(opening)).await?;
        let doc = self.file_doc(repo, &committed.branch, &path).await?;
        Ok(DocCommitted { committed, doc })
    }

    /// Moves or renames the document at `from` to `to` as `by`, on its pull request's branch,
    /// opening one if it has none.
    pub async fn move_document(
        &self,
        github: &GitHub,
        repo: &RepoId,
        from: &str,
        to: &str,
        writer: Writer<'_>,
    ) -> Result<DocCommitted> {
        let to = to.trim_matches('/');
        if !Document::is_markdown(to) {
            return Err(ServerError::api(Code::DocNotMarkdown, "a document's name must end in .md"));
        }
        let head = repo_head(github, &mut *self.pool().acquire().await?, repo).await?;
        if self.taken(github, &head, to).await? {
            return Err(ServerError::api(Code::DocPathTaken, format!("`{to}` already exists")));
        }
        let (at, file, held) = self.current(github, &head, from).await?;
        if held.as_ref().is_some_and(has_draft) {
            return Err(ServerError::api(Code::DocHasDraft, "save or discard the draft before moving it"));
        }
        let raw = file.style.join(&file.text);
        let change = Change {
            headline: format!("Move {from} to {to}"),
            body: String::new(),
            additions: vec![(to.to_owned(), raw)],
            deletions: vec![from.to_owned()],
        };
        let opening = Opening {
            title: format!("Docs: move {}", Document::title_of(&file.text, from)),
            body: format!("Moved in Circular, from `{from}` to `{to}`."),
        };
        let committed = self.commit_change(github, &head, from, writer, at, change, Some(opening)).await?;
        let doc = match held {
            Some(old) => {
                let to_owned = to.to_owned();
                store::update(self.pool(), &old.id, |spec, _| {
                    if let Target::RepoFile { path, .. } = &mut spec.target {
                        path.clone_from(&to_owned);
                    }
                    spec.doc_key = spec.target.key();
                    Ok(())
                })
                .await?
            }
            None => self.file_doc(repo, &committed.branch, to).await?,
        };
        Ok(DocCommitted { committed, doc })
    }

    /// Deletes the document at `path` as `by`, on its pull request's branch, opening one if
    /// it has none.
    pub async fn delete_document(
        &self,
        github: &GitHub,
        repo: &RepoId,
        path: &str,
        writer: Writer<'_>,
    ) -> Result<DocCommitted> {
        let head = repo_head(github, &mut *self.pool().acquire().await?, repo).await?;
        let (at, file, held) = self.current(github, &head, path).await?;
        if held.as_ref().is_some_and(has_draft) {
            return Err(ServerError::api(Code::DocHasDraft, "save or discard the draft before deleting it"));
        }
        let change = Change {
            headline: format!("Delete {path}"),
            body: String::new(),
            additions: Vec::new(),
            deletions: vec![path.to_owned()],
        };
        let opening = Opening {
            title: format!("Docs: delete {}", Document::title_of(&file.text, path)),
            body: format!("Deleted in Circular. `{path}`."),
        };
        let committed = self.commit_change(github, &head, path, writer, at, change, Some(opening)).await?;
        let doc = match held {
            Some(doc) => doc,
            None => self.file_doc(repo, &committed.branch, path).await?,
        };
        Ok(DocCommitted { committed, doc })
    }

    /// Where a command on `path` commits: its pull request's branch and head, or `None` for
    /// a new one from the default branch; the file there, which must exist; and the document
    /// on that branch, if one exists.
    async fn current(&self, github: &GitHub, head: &RepoHead, path: &str) -> Result<(Option<(String, String)>, FileAt, Option<Object<live::Doc>>)> {
        let mut conn = self.pool().acquire().await?;
        let open = circular_pull(&mut conn, &head.repo, path).await?;
        let branch = open.as_ref().map_or(head.default.clone(), |p| p.branch.clone());
        let held = match &open {
            Some(p) => {
                let target = Target::RepoFile { repo: head.repo.clone(), branch: p.branch.clone(), path: path.to_owned() };
                store::find_by_target(&mut conn, &target).await?
            }
            None => None,
        };
        drop(conn);
        let file = read_at(github, head, &branch, path).await?;
        if file.blob.is_none() {
            return Err(ServerError::NotFound { what: format!("file {path}") });
        }
        let at = open.map(|p| (p.branch, file.commit.clone()));
        Ok((at, file, held))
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
            reviewer: circular_types::pull::ReviewerKind::Human,
        };
        assert_eq!(
            user.co_author("users.noreply.github.com"),
            "Co-authored-by: Ana <4242+ana@users.noreply.github.com>"
        );
        let fake = User {
            avatar_url: "https://avatars.example/ana".into(),
            name: None,
            ..user
        };
        assert_eq!(
            fake.co_author("users.noreply.ghe.example"),
            "Co-authored-by: ana <ana@users.noreply.ghe.example>"
        );
    }

    #[test]
    fn binary_and_large_files_are_read_only() {
        assert_eq!(FileAt::parse(Some(b"# A\r\n"), 5).0, "# A");
        assert_eq!(FileAt::parse(Some(&[0, 159, 146]), 3).2, Some(ReadOnly::Binary));
        assert_eq!(FileAt::parse(None, 5_000_000).2, Some(ReadOnly::TooLarge));
    }
}
