//! [`Client`]: one typed method per HTTP route (plan 04 §4).

use std::sync::Arc;

use circular_types::api::{
    BlobAt, BlobText, BlobsRequest,
    CreateWorkspace, Exchange, FindProject, Invite, LoginParams, Me, ProjectCandidate,
    FoundIssue, FoundLabel, FoundMilestone, FoundRepo, FoundUser, SearchResults, SessionInfo,
    ProjectField, SetTeams, SnapshotLine, TokenResponse, UpdateWorkspace,
};
use circular_types::review::{
    ApplySuggestions, EnableAutoMerge, Enqueue, MarkViewed, MergePull, NewReply, NewThread,
    ReviewersEdit, SubmitReview,
};
use circular_types::{
    BulkPatch, Chart, ChartId, CreateChart, ScheduleRequest, UpdateChart, Comment, CommentBody, CommentId, CreateFields, CreateIssue, FieldEvent, Issue,
    IssueId, IssuePatch, Object, RepoId, SessionId, UserId, Workflow, Workspace, WorkspaceId,
    WriteJob,
    WriteJobId, WriteResult,
};
use circular_types::{PullId, PullPatch, PullWriteResult, ReviewCommentId, ThreadId};
use futures_util::StreamExt;
use reqwest::{Method, RequestBuilder, Response};
use serde::Serialize;
use serde::de::DeserializeOwned;
use url::Url;

use crate::watch::Watch;
use crate::{Error, Result};

/// A client for one Circular server. Cheap to clone.
#[derive(Clone)]
pub struct Client {
    pub(crate) inner: Arc<Inner>,
}

pub(crate) struct Inner {
    http: reqwest::Client,
    base: Url,
    token: Option<String>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("base", &self.inner.base.as_str())
            .field("token", &self.inner.token.as_ref().map(|_| "[redacted]"))
            .finish()
    }
}

impl Client {
    /// A client for the server at `base`, such as `https://circular.example.com/`.
    pub fn new(base: Url) -> Self {
        Self {
            inner: Arc::new(Inner {
                http: reqwest::Client::new(),
                base,
                token: None,
            }),
        }
    }

    /// The same client, authenticating as `token`.
    #[must_use]
    pub fn with_token(&self, token: impl Into<String>) -> Self {
        Self {
            inner: Arc::new(Inner {
                http: self.inner.http.clone(),
                base: self.inner.base.clone(),
                token: Some(token.into()),
            }),
        }
    }

    pub fn base(&self) -> &Url {
        &self.inner.base
    }

    /// The bearer token this client sends, if it has one.
    pub fn token(&self) -> Option<&str> {
        self.inner.token.as_deref()
    }

    pub(crate) fn url(&self, path: &str) -> Result<Url> {
        Ok(self.inner.base.join(path)?)
    }

    fn request(&self, method: Method, path: &str) -> Result<RequestBuilder> {
        Ok(self.request_url(method, self.url(path)?))
    }

    fn request_url(&self, method: Method, url: Url) -> RequestBuilder {
        let req = self.inner.http.request(method, url);
        match &self.inner.token {
            Some(t) => req.bearer_auth(t),
            None => req,
        }
    }

    async fn send(req: RequestBuilder) -> Result<Response> {
        let resp = req.send().await?;
        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }
        let body = resp.bytes().await?;
        Err(Error::from_body(status.as_u16(), &body))
    }

    async fn json<T: DeserializeOwned>(req: RequestBuilder) -> Result<T> {
        let body = Self::send(req).await?.bytes().await?;
        serde_json::from_slice(&body).map_err(|e| Error::Decode(e.to_string()))
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        Self::json(self.request(Method::GET, path)?).await
    }

    async fn call<B: Serialize, T: DeserializeOwned>(&self, method: Method, path: &str, body: &B) -> Result<T> {
        Self::json(self.request(method, path)?.json(body)).await
    }

    async fn empty(&self, method: Method, path: &str, body: Option<&impl Serialize>) -> Result<()> {
        let req = self.request(method, path)?;
        let req = match body {
            Some(b) => req.json(b),
            None => req,
        };
        Self::send(req).await.map(drop)
    }

    // Sign-in.

    /// The URL that starts a sign-in: open it in a browser (plan 03 §3).
    pub fn login_url(&self, params: &LoginParams) -> Result<Url> {
        let mut url = self.url("auth/github/login")?;
        url.query_pairs_mut()
            .append_pair("return_to", &params.return_to)
            .append_pair("challenge", &params.challenge);
        Ok(url)
    }

    /// Trades a one-time code and its PKCE verifier for a session token.
    pub async fn exchange(&self, x: &Exchange) -> Result<TokenResponse> {
        self.call(Method::POST, "auth/exchange", x).await
    }

    // The caller.

    pub async fn me(&self) -> Result<Me> {
        self.get("api/v1/me").await
    }

    pub async fn sessions(&self) -> Result<Vec<SessionInfo>> {
        self.get("api/v1/me/sessions").await
    }

    pub async fn end_session(&self, id: &SessionId) -> Result<()> {
        self.empty(Method::DELETE, &format!("api/v1/me/sessions/{id}"), None::<&()>)
            .await
    }

    pub async fn sign_out(&self) -> Result<()> {
        self.empty(Method::POST, "api/v1/me/sign-out", None::<&()>).await
    }

    // Setup and administration.

    /// Reads an org Project and suggests a mapping of its fields (server admins).
    pub async fn find_project(&self, f: &FindProject) -> Result<ProjectCandidate> {
        self.call(Method::POST, "api/v1/setup/projects", f).await
    }

    /// Creates a workspace; its first sync runs in the background (server admins).
    pub async fn create_workspace(&self, c: &CreateWorkspace) -> Result<Object<Workspace>> {
        self.call(Method::POST, "api/v1/workspaces", c).await
    }

    pub async fn update_workspace(&self, ws: &WorkspaceId, u: &UpdateWorkspace) -> Result<Object<Workspace>> {
        self.call(Method::PATCH, &format!("api/v1/workspaces/{ws}"), u)
            .await
    }

    pub async fn delete_workspace(&self, ws: &WorkspaceId) -> Result<()> {
        self.empty(Method::DELETE, &format!("api/v1/workspaces/{ws}"), None::<&()>)
            .await
    }

    pub async fn set_teams(&self, ws: &WorkspaceId, t: &SetTeams) -> Result<()> {
        self.empty(Method::PUT, &format!("api/v1/workspaces/{ws}/teams"), Some(t))
            .await
    }

    /// Invites a GitHub user; answers with their user id.
    pub async fn invite(&self, ws: &WorkspaceId, i: &Invite) -> Result<UserId> {
        #[derive(serde::Deserialize)]
        struct Invited {
            user: UserId,
        }
        let r: Invited = self
            .call(Method::POST, &format!("api/v1/workspaces/{ws}/invites"), i)
            .await?;
        Ok(r.user)
    }

    pub async fn uninvite(&self, ws: &WorkspaceId, user: &UserId) -> Result<()> {
        self.empty(
            Method::DELETE,
            &format!("api/v1/workspaces/{ws}/invites/{user}"),
            None::<&()>,
        )
        .await
    }

    // Workspace reads.

    pub async fn workspace(&self, ws: &WorkspaceId) -> Result<Object<Workspace>> {
        self.get(&format!("api/v1/workspaces/{ws}")).await
    }

    /// The workspace's snapshot as lines, from `header` to `end`. Fails with `client_decode` if
    /// the stream ends without `end` or its count doesn't match.
    pub async fn snapshot(&self, ws: &WorkspaceId) -> Result<Vec<SnapshotLine>> {
        let resp = Self::send(self.request(Method::GET, &format!("api/v1/workspaces/{ws}/snapshot"))?).await?;
        let mut body = resp.bytes_stream();
        let mut buf = Vec::new();
        let mut lines = Vec::new();
        let push = |raw: &[u8], lines: &mut Vec<SnapshotLine>| -> Result<()> {
            if raw.iter().all(u8::is_ascii_whitespace) {
                return Ok(());
            }
            lines.push(serde_json::from_slice(raw).map_err(|e| Error::Decode(e.to_string()))?);
            Ok(())
        };
        while let Some(chunk) = body.next().await {
            buf.extend_from_slice(&chunk?);
            while let Some(n) = buf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = buf.drain(..=n).collect();
                push(&line, &mut lines)?;
            }
        }
        push(&buf, &mut lines)?;
        let objects = lines.len().saturating_sub(2) as u64;
        match (lines.first(), lines.last()) {
            (Some(SnapshotLine::Header { .. }), Some(SnapshotLine::End { count })) if *count == objects => Ok(lines),
            _ => Err(Error::Decode("the snapshot ended early".into())),
        }
    }

    /// The full issue, body included.
    pub async fn issue(&self, ws: &WorkspaceId, id: &IssueId) -> Result<Object<Issue>> {
        self.get(&format!("api/v1/workspaces/{ws}/issues/{id}")).await
    }

    /// The issue's comments, oldest first.
    pub async fn comments(&self, ws: &WorkspaceId, id: &IssueId) -> Result<Vec<Object<Comment>>> {
        self.get(&format!("api/v1/workspaces/{ws}/issues/{id}/comments"))
            .await
    }

    /// Field changes to the issue and its item, newest first; page with `before`.
    pub async fn history(
        &self,
        ws: &WorkspaceId,
        id: &IssueId,
        before: Option<i64>,
        limit: Option<i64>,
    ) -> Result<Vec<FieldEvent>> {
        let mut path = format!("api/v1/workspaces/{ws}/issues/{id}/history?");
        if let Some(b) = before {
            path.push_str(&format!("before={b}&"));
        }
        if let Some(l) = limit {
            path.push_str(&format!("limit={l}"));
        }
        self.get(&path).await
    }

    // Writes (plan 05 §3).

    /// Writes `patch` to an issue and returns the stored issue and item, which may be ahead of
    /// the replica.
    pub async fn edit_issue(
        &self,
        ws: &WorkspaceId,
        id: &IssueId,
        patch: &IssuePatch,
    ) -> Result<WriteResult> {
        self.call(Method::PATCH, &format!("api/v1/workspaces/{ws}/issues/{id}"), patch)
            .await
    }

    /// Saves a live draft to GitHub (plan 13 §3.2): the text at `req.through`. Fails with
    /// `doc_changed` when GitHub's text changed meanwhile and was merged into the draft.
    pub async fn save_doc(
        &self,
        ws: &WorkspaceId,
        doc: &circular_types::DocId,
        req: &circular_types::live::SaveRequest,
    ) -> Result<Object<circular_types::live::Doc>> {
        self.call(Method::POST, &format!("api/v1/workspaces/{ws}/docs/{doc}/save"), req)
            .await
    }

    /// Queues a bulk edit; its progress arrives on the stream.
    pub async fn bulk_edit(&self, ws: &WorkspaceId, b: &BulkPatch) -> Result<Object<WriteJob>> {
        self.call(Method::PATCH, &format!("api/v1/workspaces/{ws}/issues"), b)
            .await
    }

    /// Queues an auto-scheduled change with the moves the client's push found (D116). A
    /// `schedule_stale` refusal carries the server's outcome: see
    /// [`Error::schedule_outcome`].
    pub async fn schedule(&self, ws: &WorkspaceId, r: &ScheduleRequest) -> Result<Object<WriteJob>> {
        self.call(Method::POST, &format!("api/v1/workspaces/{ws}/schedule"), r)
            .await
    }

    // Charts (plan 10 §3).

    /// Creates a chart.
    pub async fn create_chart(&self, ws: &WorkspaceId, c: &CreateChart) -> Result<Object<Chart>> {
        self.call(Method::POST, &format!("api/v1/workspaces/{ws}/charts"), c)
            .await
    }

    /// Replaces a chart's name and rows. A `chart_stale` refusal carries the current chart:
    /// see [`Error::stale_chart`].
    pub async fn update_chart(
        &self,
        ws: &WorkspaceId,
        id: &ChartId,
        u: &UpdateChart,
    ) -> Result<Object<Chart>> {
        self.call(Method::PUT, &format!("api/v1/workspaces/{ws}/charts/{id}"), u)
            .await
    }

    /// Deletes a chart.
    pub async fn delete_chart(&self, ws: &WorkspaceId, id: &ChartId) -> Result<()> {
        self.empty(Method::DELETE, &format!("api/v1/workspaces/{ws}/charts/{id}"), None::<&()>)
            .await
    }

    /// Creates an issue, adds it to the Project and applies the rest of its patch.
    pub async fn create_issue(&self, ws: &WorkspaceId, c: &CreateIssue) -> Result<WriteResult> {
        self.call(Method::POST, &format!("api/v1/workspaces/{ws}/issues"), c)
            .await
    }

    /// Comments on an issue as the signed-in user.
    pub async fn add_comment(
        &self,
        ws: &WorkspaceId,
        id: &IssueId,
        body: &str,
    ) -> Result<Object<Comment>> {
        let body = CommentBody { body: body.to_owned() };
        self.call(
            Method::POST,
            &format!("api/v1/workspaces/{ws}/issues/{id}/comments"),
            &body,
        )
        .await
    }

    /// Replaces a comment's text; the last write wins.
    pub async fn edit_comment(
        &self,
        ws: &WorkspaceId,
        id: &IssueId,
        comment: &CommentId,
        body: &str,
    ) -> Result<Object<Comment>> {
        let body = CommentBody { body: body.to_owned() };
        self.call(
            Method::PATCH,
            &format!("api/v1/workspaces/{ws}/issues/{id}/comments/{comment}"),
            &body,
        )
        .await
    }

    /// Deletes a comment.
    pub async fn delete_comment(
        &self,
        ws: &WorkspaceId,
        id: &IssueId,
        comment: &CommentId,
    ) -> Result<()> {
        self.empty(
            Method::DELETE,
            &format!("api/v1/workspaces/{ws}/issues/{id}/comments/{comment}"),
            None::<&()>,
        )
        .await
    }

    /// A pull request with its body (plan 16 §6.3).
    pub async fn pull(
        &self,
        ws: &WorkspaceId,
        id: &circular_types::PullId,
    ) -> Result<Object<circular_types::PullRequest>> {
        self.get(&format!("api/v1/workspaces/{ws}/pulls/{id}")).await
    }

    /// Everything a pull request's page loads: the pull request, its reviews, threads, review
    /// comments, revisions and conversation.
    pub async fn pull_detail(
        &self,
        ws: &WorkspaceId,
        id: &circular_types::PullId,
    ) -> Result<circular_types::api::PullDetail> {
        self.get(&format!("api/v1/workspaces/{ws}/pulls/{id}/detail"))
            .await
    }

    /// The pull request's head commit's checks and statuses, read through from GitHub.
    pub async fn pull_checks(
        &self,
        ws: &WorkspaceId,
        id: &circular_types::PullId,
    ) -> Result<circular_types::api::PullChecks> {
        self.get(&format!("api/v1/workspaces/{ws}/pulls/{id}/checks"))
            .await
    }

    /// The pull request's conversation comments, oldest first.
    pub async fn pull_comments(
        &self,
        ws: &WorkspaceId,
        id: &circular_types::PullId,
    ) -> Result<Vec<Object<Comment>>> {
        self.get(&format!("api/v1/workspaces/{ws}/pulls/{id}/comments"))
            .await
    }

    // Blobs, for diffs (plan 16 §6.3). Diffs run in the client (D152): a pull request's
    // revisions name blob ids, and these read them.

    /// One blob's bytes, through `repo`, a repo the workspace covers. Fails with
    /// `blob_too_large` over 10 MiB and `not_found` for a blob the repo doesn't have.
    pub async fn blob(&self, ws: &WorkspaceId, repo: &RepoId, oid: &str) -> Result<Vec<u8>> {
        let path = format!("api/v1/workspaces/{ws}/repos/{repo}/blobs/{oid}");
        let resp = Self::send(self.request(Method::GET, &path)?).await?;
        Ok(resp.bytes().await?.to_vec())
    }

    /// Many blobs' text at once, calling `each` as each arrives, cached ones first, so the
    /// first files paint before the last are read. At most [`BlobsRequest::MAX`] oids. A blob
    /// the repo doesn't have comes back `missing`; one GitHub failed to read doesn't come back.
    pub async fn blobs_each(
        &self,
        ws: &WorkspaceId,
        repo: &RepoId,
        oids: &[String],
        mut each: impl FnMut(BlobText),
    ) -> Result<()> {
        let body = BlobsRequest { oids: oids.to_vec() };
        let path = format!("api/v1/workspaces/{ws}/repos/{repo}/blobs");
        let resp = Self::send(self.request(Method::POST, &path)?.json(&body)).await?;
        let mut stream = resp.bytes_stream();
        let mut buf = Vec::new();
        let mut take = |raw: &[u8]| -> Result<()> {
            if raw.iter().all(u8::is_ascii_whitespace) {
                return Ok(());
            }
            each(serde_json::from_slice(raw).map_err(|e| Error::Decode(e.to_string()))?);
            Ok(())
        };
        while let Some(chunk) = stream.next().await {
            buf.extend_from_slice(&chunk?);
            while let Some(n) = buf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = buf.drain(..=n).collect();
                take(&line)?;
            }
        }
        take(&buf)
    }

    /// Many blobs' text at once, as [`Self::blobs_each`], collected.
    pub async fn blobs(&self, ws: &WorkspaceId, repo: &RepoId, oids: &[String]) -> Result<Vec<BlobText>> {
        let mut out = Vec::with_capacity(oids.len());
        self.blobs_each(ws, repo, oids, |b| out.push(b)).await?;
        Ok(out)
    }

    /// The blob `path` had at `commit`, for an outdated thread's original file.
    pub async fn blob_at(&self, ws: &WorkspaceId, repo: &RepoId, commit: &str, path: &str) -> Result<BlobAt> {
        let mut url = self.url(&format!("api/v1/workspaces/{ws}/repos/{repo}/blob"))?;
        url.query_pairs_mut()
            .append_pair("commit", commit)
            .append_pair("path", path);
        Self::json(self.request_url(Method::GET, url)).await
    }

    /// Comments on a pull request's conversation (D163).
    pub async fn add_pull_comment(
        &self,
        ws: &WorkspaceId,
        id: &circular_types::PullId,
        body: &str,
    ) -> Result<Object<Comment>> {
        let body = CommentBody { body: body.to_owned() };
        self.call(
            Method::POST,
            &format!("api/v1/workspaces/{ws}/pulls/{id}/comments"),
            &body,
        )
        .await
    }

    /// Replaces a pull request conversation comment's text.
    pub async fn edit_pull_comment(
        &self,
        ws: &WorkspaceId,
        id: &circular_types::PullId,
        comment: &CommentId,
        body: &str,
    ) -> Result<Object<Comment>> {
        let body = CommentBody { body: body.to_owned() };
        self.call(
            Method::PATCH,
            &format!("api/v1/workspaces/{ws}/pulls/{id}/comments/{comment}"),
            &body,
        )
        .await
    }

    /// Deletes a pull request conversation comment.
    pub async fn delete_pull_comment(
        &self,
        ws: &WorkspaceId,
        id: &circular_types::PullId,
        comment: &CommentId,
    ) -> Result<()> {
        self.empty(
            Method::DELETE,
            &format!("api/v1/workspaces/{ws}/pulls/{id}/comments/{comment}"),
            None::<&()>,
        )
        .await
    }

    // Review state and review writes (plan 16 §8, §9). Each write runs with the caller's own
    // token and answers what it refetched, for the replica and the `Pending` overlay.

    /// The caller's own state on a pull request: viewed marks, their pending review, and what
    /// GitHub lets them do. Fails with `user_token_missing` when they must sign in again.
    pub async fn pull_viewer(
        &self,
        ws: &WorkspaceId,
        id: &PullId,
    ) -> Result<Object<circular_types::pull::PullViewer>> {
        self.get(&format!("api/v1/workspaces/{ws}/pulls/{id}/viewer"))
            .await
    }

    /// Edits a pull request's title, description, assignees, labels, milestone, draft state or
    /// open state. A description whose base GitHub no longer holds fails with `edit_conflict`.
    pub async fn edit_pull(&self, ws: &WorkspaceId, id: &PullId, patch: &PullPatch) -> Result<PullWriteResult> {
        self.call(Method::PATCH, &format!("api/v1/workspaces/{ws}/pulls/{id}"), patch)
            .await
    }

    /// Marks files viewed or not viewed, several in one call.
    pub async fn mark_viewed(&self, ws: &WorkspaceId, id: &PullId, m: &MarkViewed) -> Result<PullWriteResult> {
        self.call(Method::PUT, &format!("api/v1/workspaces/{ws}/pulls/{id}/viewed"), m)
            .await
    }

    /// Adds a draft thread to the caller's pending review, starting one if needed. Lines GitHub
    /// won't take a comment on fail with `line_not_commentable`.
    pub async fn add_review_thread(&self, ws: &WorkspaceId, id: &PullId, t: &NewThread) -> Result<PullWriteResult> {
        self.call(Method::POST, &format!("api/v1/workspaces/{ws}/pulls/{id}/review/threads"), t)
            .await
    }

    /// Replies in a thread, as a draft in the pending review or at once.
    pub async fn reply_to_thread(
        &self,
        ws: &WorkspaceId,
        id: &PullId,
        thread: &ThreadId,
        r: &NewReply,
    ) -> Result<PullWriteResult> {
        self.call(
            Method::POST,
            &format!("api/v1/workspaces/{ws}/pulls/{id}/threads/{thread}/replies"),
            r,
        )
        .await
    }

    /// Resolves a review thread, or with `resolved` false, unresolves it.
    pub async fn resolve_thread(
        &self,
        ws: &WorkspaceId,
        id: &PullId,
        thread: &ThreadId,
        resolved: bool,
    ) -> Result<PullWriteResult> {
        let verb = if resolved { "resolve" } else { "unresolve" };
        Self::json(self.request(Method::POST, &format!("api/v1/workspaces/{ws}/pulls/{id}/threads/{thread}/{verb}"))?)
            .await
    }

    /// Replaces a review comment's text, a draft's or a submitted one's.
    pub async fn edit_review_comment(
        &self,
        ws: &WorkspaceId,
        id: &PullId,
        comment: &ReviewCommentId,
        body: &str,
    ) -> Result<PullWriteResult> {
        let body = CommentBody { body: body.to_owned() };
        self.call(
            Method::PATCH,
            &format!("api/v1/workspaces/{ws}/pulls/{id}/review/comments/{comment}"),
            &body,
        )
        .await
    }

    /// Deletes a review comment, a draft or a submitted one.
    pub async fn delete_review_comment(
        &self,
        ws: &WorkspaceId,
        id: &PullId,
        comment: &ReviewCommentId,
    ) -> Result<PullWriteResult> {
        Self::json(self.request(
            Method::DELETE,
            &format!("api/v1/workspaces/{ws}/pulls/{id}/review/comments/{comment}"),
        )?)
        .await
    }

    /// Submits the caller's pending review, or with none, a review of only a body.
    pub async fn submit_review(&self, ws: &WorkspaceId, id: &PullId, s: &SubmitReview) -> Result<PullWriteResult> {
        self.call(Method::POST, &format!("api/v1/workspaces/{ws}/pulls/{id}/review/submit"), s)
            .await
    }

    /// Discards the caller's pending review with its drafts.
    pub async fn discard_review(&self, ws: &WorkspaceId, id: &PullId) -> Result<PullWriteResult> {
        Self::json(self.request(Method::DELETE, &format!("api/v1/workspaces/{ws}/pulls/{id}/review"))?)
            .await
    }

    /// Asks reviewers for a review, or stops asking them.
    pub async fn edit_reviewers(&self, ws: &WorkspaceId, id: &PullId, e: &ReviewersEdit) -> Result<PullWriteResult> {
        self.call(Method::POST, &format!("api/v1/workspaces/{ws}/pulls/{id}/reviewers"), e)
            .await
    }

    /// Merges a pull request now. A head that moved past `m.expected_head` fails with
    /// `pull_head_moved`, whose details name the new head; GitHub's refusal fails with
    /// `merge_refused`, whose details hold its message.
    pub async fn merge_pull(
        &self,
        ws: &WorkspaceId,
        id: &PullId,
        m: &MergePull,
    ) -> Result<PullWriteResult> {
        self.call(
            Method::POST,
            &format!("api/v1/workspaces/{ws}/pulls/{id}/merge"),
            m,
        )
        .await
    }

    /// Adds a pull request to its base branch's merge queue.
    pub async fn enqueue_pull(
        &self,
        ws: &WorkspaceId,
        id: &PullId,
        e: &Enqueue,
    ) -> Result<PullWriteResult> {
        self.call(
            Method::POST,
            &format!("api/v1/workspaces/{ws}/pulls/{id}/enqueue"),
            e,
        )
        .await
    }

    /// Takes a pull request out of its merge queue.
    pub async fn dequeue_pull(&self, ws: &WorkspaceId, id: &PullId) -> Result<PullWriteResult> {
        Self::json(self.request(
            Method::DELETE,
            &format!("api/v1/workspaces/{ws}/pulls/{id}/enqueue"),
        )?)
        .await
    }

    /// Enables auto-merge.
    pub async fn enable_auto_merge(
        &self,
        ws: &WorkspaceId,
        id: &PullId,
        e: &EnableAutoMerge,
    ) -> Result<PullWriteResult> {
        self.call(
            Method::PUT,
            &format!("api/v1/workspaces/{ws}/pulls/{id}/auto-merge"),
            e,
        )
        .await
    }

    /// Disables auto-merge.
    pub async fn disable_auto_merge(
        &self,
        ws: &WorkspaceId,
        id: &PullId,
    ) -> Result<PullWriteResult> {
        Self::json(self.request(
            Method::DELETE,
            &format!("api/v1/workspaces/{ws}/pulls/{id}/auto-merge"),
        )?)
        .await
    }

    /// Commits suggestions to the head branch as the caller and resolves their threads. Fails
    /// with `pull_head_moved`, `thread_outdated`, `head_not_writable` or one of the
    /// `suggestion_*` codes, whose details name the comment.
    pub async fn apply_suggestions(
        &self,
        ws: &WorkspaceId,
        id: &PullId,
        a: &ApplySuggestions,
    ) -> Result<PullWriteResult> {
        self.call(
            Method::POST,
            &format!("api/v1/workspaces/{ws}/pulls/{id}/suggestions/apply"),
            a,
        )
        .await
    }

    /// Sends one [`PullEdit`](crate::PullEdit), as the overlay shows it, to its route.
    pub async fn pull_edit(&self, ws: &WorkspaceId, id: &PullId, edit: &crate::PullEdit) -> Result<PullWriteResult> {
        use crate::PullEdit as E;
        match edit {
            E::Patch(p) => self.edit_pull(ws, id, p).await,
            E::Viewed(m) => self.mark_viewed(ws, id, m).await,
            E::DraftThread(t) => self.add_review_thread(ws, id, t).await,
            E::Reply { thread, reply } => self.reply_to_thread(ws, id, thread, reply).await,
            E::Resolve { thread, resolved } => self.resolve_thread(ws, id, thread, *resolved).await,
            E::Reviewers(e) => self.edit_reviewers(ws, id, e).await,
            E::Submit(s) => self.submit_review(ws, id, s).await,
            E::Discard => self.discard_review(ws, id).await,
            E::Merge(m) => self.merge_pull(ws, id, m).await,
            E::Enqueue(e) => self.enqueue_pull(ws, id, e).await,
            E::Dequeue => self.dequeue_pull(ws, id).await,
            E::EnableAutoMerge(e) => self.enable_auto_merge(ws, id, e).await,
            E::DisableAutoMerge => self.disable_auto_merge(ws, id).await,
            E::ApplySuggestions(a) => self.apply_suggestions(ws, id, a).await,
        }
    }

    /// One write job; the stream carries them too (D92).
    pub async fn job(&self, ws: &WorkspaceId, id: &WriteJobId) -> Result<Object<WriteJob>> {
        self.get(&format!("api/v1/workspaces/{ws}/jobs/{id}")).await
    }

    /// Requeues a failed job's failed units.
    pub async fn retry_job(&self, ws: &WorkspaceId, id: &WriteJobId) -> Result<Object<WriteJob>> {
        self.call(Method::POST, &format!("api/v1/workspaces/{ws}/jobs/{id}/retry"), &())
            .await
    }

    /// Cancels a queued or running job; a running one stops before its next batch.
    pub async fn cancel_job(&self, ws: &WorkspaceId, id: &WriteJobId) -> Result<Object<WriteJob>> {
        Self::json(self.request(Method::DELETE, &format!("api/v1/workspaces/{ws}/jobs/{id}"))?)
            .await
    }

    /// Queues a job that creates Project fields for these roles and maps them.
    pub async fn create_fields(&self, ws: &WorkspaceId, c: &CreateFields) -> Result<Object<WriteJob>> {
        self.call(Method::POST, &format!("api/v1/workspaces/{ws}/fields"), c)
            .await
    }

    /// The Project's workflows, for settings (D43).
    /// The Project's fields with their options, read live, for remapping them in settings.
    pub async fn project_fields(&self, ws: &WorkspaceId) -> Result<Vec<ProjectField>> {
        self.get(&format!("api/v1/workspaces/{ws}/fields")).await
    }

    pub async fn workflows(&self, ws: &WorkspaceId) -> Result<Vec<Workflow>> {
        self.get(&format!("api/v1/workspaces/{ws}/workflows")).await
    }

    /// Searches `ws` (plan 06 §4). A query with no text returns its filters' matches in board
    /// order; `after` continues such a list from a position.
    pub async fn search(
        &self,
        ws: &WorkspaceId,
        q: &str,
        limit: Option<usize>,
        after: Option<&str>,
    ) -> Result<SearchResults> {
        let mut req = self
            .request(Method::GET, &format!("api/v1/workspaces/{ws}/search"))?
            .query(&[("q", q)]);
        if let Some(l) = limit {
            req = req.query(&[("limit", l)]);
        }
        if let Some(a) = after {
            req = req.query(&[("after", a)]);
        }
        Self::json(req).await
    }

    /// One folder of a docs repo, at its default branch with open reviews' new files
    /// (plan 14 §2.4).
    pub async fn repo_tree(&self, ws: &WorkspaceId, repo: &RepoId, path: &str) -> Result<Vec<circular_types::api::TreeEntry>> {
        let req = self
            .request(Method::GET, &format!("api/v1/workspaces/{ws}/repos/{repo}/tree"))?
            .query(&[("path", path)]);
        Self::json(req).await
    }

    /// A file's text as the default branch holds it, or as pull request `pr`'s head does
    /// (D181).
    pub async fn read_file(
        &self,
        ws: &WorkspaceId,
        repo: &RepoId,
        path: &str,
        pr: Option<u64>,
    ) -> Result<circular_types::api::FileRead> {
        let mut req = self
            .request(Method::GET, &format!("api/v1/workspaces/{ws}/repos/{repo}/files"))?
            .query(&[("path", path)]);
        if let Some(n) = pr {
            req = req.query(&[("pr", n)]);
        }
        Self::json(req).await
    }

    /// Opens the pull request a document is edited in, or answers the one Circular already
    /// opened for it (D179).
    pub async fn open_doc_pull(
        &self,
        ws: &WorkspaceId,
        req: &circular_types::api::OpenDocPull,
    ) -> Result<circular_types::api::DocPull> {
        self.call(Method::POST, &format!("api/v1/workspaces/{ws}/docs/pull"), req).await
    }

    /// Creates a document on a new review branch (D140).
    pub async fn create_document(
        &self,
        ws: &WorkspaceId,
        req: &circular_types::api::CreateDocument,
    ) -> Result<circular_types::api::DocumentChanged> {
        self.call(Method::POST, &format!("api/v1/workspaces/{ws}/docs"), req).await
    }

    /// Moves or renames a document on its review branch.
    pub async fn move_document(
        &self,
        ws: &WorkspaceId,
        req: &circular_types::api::MoveDocument,
    ) -> Result<circular_types::api::DocumentChanged> {
        self.call(Method::POST, &format!("api/v1/workspaces/{ws}/docs/move"), req).await
    }

    /// Deletes a document on its review branch.
    pub async fn delete_document(
        &self,
        ws: &WorkspaceId,
        req: &circular_types::api::DeleteDocument,
    ) -> Result<circular_types::api::DocumentChanged> {
        self.call(Method::POST, &format!("api/v1/workspaces/{ws}/docs/delete"), req).await
    }

    /// The documents whose text mentions `issue` (plan 14 §6.3).
    pub async fn mentions(&self, ws: &WorkspaceId, issue: &IssueId) -> Result<Vec<circular_types::DocumentId>> {
        self.get(&format!("api/v1/workspaces/{ws}/issues/{issue}/mentions")).await
    }

    /// Repos the workspace's installation reaches, for pickers (plan 07 §3.1).
    pub async fn lookup_repos(&self, ws: &WorkspaceId, q: &str) -> Result<Vec<FoundRepo>> {
        self.lookup(&format!("api/v1/workspaces/{ws}/lookup/repos"), q).await
    }

    /// Labels in `repo`, read from GitHub with the caller's token.
    pub async fn lookup_labels(&self, ws: &WorkspaceId, repo: &RepoId, q: &str) -> Result<Vec<FoundLabel>> {
        self.lookup(&format!("api/v1/workspaces/{ws}/lookup/repos/{repo}/labels"), q)
            .await
    }

    /// Open milestones in `repo`.
    pub async fn lookup_milestones(
        &self,
        ws: &WorkspaceId,
        repo: &RepoId,
        q: &str,
    ) -> Result<Vec<FoundMilestone>> {
        self.lookup(&format!("api/v1/workspaces/{ws}/lookup/repos/{repo}/milestones"), q)
            .await
    }

    /// Users who can be assigned in `repo`.
    pub async fn lookup_assignees(&self, ws: &WorkspaceId, repo: &RepoId, q: &str) -> Result<Vec<FoundUser>> {
        self.lookup(&format!("api/v1/workspaces/{ws}/lookup/repos/{repo}/assignees"), q)
            .await
    }

    /// Issues in the Project's organization whose titles match `q`.
    pub async fn lookup_issues(&self, ws: &WorkspaceId, q: &str) -> Result<Vec<FoundIssue>> {
        self.lookup(&format!("api/v1/workspaces/{ws}/lookup/issues"), q).await
    }

    async fn lookup<T: DeserializeOwned>(&self, path: &str, q: &str) -> Result<T> {
        Self::json(self.request(Method::GET, path)?.query(&[("q", q)])).await
    }

    /// Watches `ws`, resuming after `since` (a snapshot's version), or live from now.
    pub fn watch(&self, ws: &WorkspaceId, since: Option<i64>) -> Watch {
        Watch::new(self.clone(), ws.clone(), since)
    }
}
