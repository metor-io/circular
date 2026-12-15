# Plan 05: Write path

Plan 05 lets clients change GitHub through Circular:

- edits to one issue, written through at once (D15, D88)
- bulk edits and system writes as durable jobs that every member can watch (D45, D92)
- body edits that keep the metadata block and refuse to overwrite concurrent prose (D89)
- relations: sub-issues, native blocked-by, and TOML predecessors (D16, D18, D38)
- creating issues, and auto-adding new issues from chosen repos to the Project (D6)
- comments
- status ↔ open/closed sync (D7, D90) and status reassertion (D43)
- creating unmapped Project fields at setup (D30, D83)

The UI for all of this comes in plans 07, 08 and 11. Auto-schedule pushes come in plan 10, as
jobs of a kind this plan's queue can carry.

## 1. Overview

```text
 client                                         server                          GitHub
 ──────                                         ──────                          ──────
 apply patch to the replica (pending overlay)
 PATCH /workspaces/{ws}/issues/{id} {patch} ─▶  validate, re-read, write  ───▶  mutations (user token)
                                                refetch through sync      ◀───  fresh issue and item
                        ◀─ 200 {issue, item}    store: events, field_events
 drop overlay once the replica reaches the returned versions; on error, drop it (rollback)

 PATCH /workspaces/{ws}/issues {ids, patch} ─▶  202 {job}   worker: batches, retries, progress
                        ◀─ write_job events on the workspace stream
```

- **A write is a signal, as a webhook is (D67).** After writing, the server refetches what it
  wrote through sync's own writers, with provenance `circular` and the acting user. The stored
  state, events and field log are then exactly what GitHub holds, whatever partly failed. The
  webhook that follows refetches again and changes nothing.
- **Tokens (D41):** user edits, creating issues and comments use the acting user's token, so
  GitHub enforces their permissions (D28). System writes use the installation token.
- **The server never writes `objects` speculatively.** Only refetched GitHub state is stored.
  The optimistic state lives in the client (§7).

## 2. `IssuePatch` (`circular-types::write`)

One partial-update type covers every field of an issue and its Project item in this workspace.
`None` leaves a field alone.

```rust
pub struct IssuePatch {
    // On the issue (user token).
    pub title: Option<String>,
    pub body: Option<BodyEdit>,               // { base: String, prose: String } (D89)
    pub state: Option<StateChange>,           // Open | Closed { reason: CloseReason }
    pub assignees: Option<SetEdit<UserId>>,
    pub labels: Option<SetEdit<LabelId>>,
    pub milestone: Option<Option<MilestoneId>>,
    pub parent: Option<Option<IssueId>>,
    pub blocked_by: Option<SetEdit<IssueId>>,
    pub predecessors: Option<Vec<Predecessor>>, // the TOML links, replaced whole
    pub reset_meta: bool,                     // D40: drop an invalid block
    // On the Project item (user token).
    pub status: Option<Option<OptionId>>,
    pub priority: Option<Option<Priority>>,
    pub estimate: Option<Option<f64>>,
    pub start: Option<Option<NaiveDate>>,
    pub target: Option<Option<NaiveDate>>,
    pub cycle: Option<Option<IterationId>>,
    pub position: Option<Move>,               // { after: Option<IssueId> }; None is the top
}

pub enum SetEdit<T> { Set(Vec<T>), Change { add: Vec<T>, remove: Vec<T> } }
```

- `Option<Option<T>>` distinguishes "leave" from "clear", serialized as in plan 04's
  `UpdateWorkspace` (absent, `null`, value).
- `SetEdit::Change` lets a bulk edit add one label to many issues without replacing their
  others.
- **Validation** (`patch_invalid`, 422), before anything is written:
  - the status option, priority level, iteration and fields used are mapped in the workspace
  - the estimate is on the workspace's scale (D37)
  - labels and the milestone belong to the issue's repo
  - parent, blocked-by and predecessor issues exist, aren't the issue itself, and wouldn't close
    a cycle (D49)
  - an FS predecessor without lag belongs in `blocked_by`, as the codec already insists (D18)
  - `predecessors` is refused while the block is invalid, unless the same patch sets
    `reset_meta` (D40)
  - `body`, `title` and `position` are refused in bulk patches
- `IssuePatch::apply(&mut IssueHead, &mut ProjectItem)` is pure, in `circular-types`. The client
  uses it for the optimistic overlay, and tests use it as the oracle for what a write should
  produce. `IssuePatch::inverse(&IssueHead, &ProjectItem)` gives the undo patch.

## 3. Routes

All under `/api/v1/workspaces/{ws}`. Authorization uses plan 03's operations: `write` for user
edits, `system_write` for jobs any member may start, `configure` for admins.

| Method and path | Op | What it does |
| --- | --- | --- |
| `PATCH /issues/{id}` | write | Inline edit (§4). `200 {issue, item}`, the stored objects after the refetch. |
| `PATCH /issues` | write | `{ids, patch}`: a bulk job. `202 {job}`. |
| `POST /issues` | write | `CreateIssue {repo, title, prose, patch}`: create, add to the Project, then apply `patch` (§5). `201 {issue, item}`. |
| `POST /issues/{id}/comments` | write | `{body}`. `201` with the comment. |
| `PATCH /issues/{id}/comments/{cid}` | write | `{body}`, last-write-wins. |
| `DELETE /issues/{id}/comments/{cid}` | write | `204`. |
| `GET /jobs/{id}` | read | One job; the stream carries them too (D92). |
| `POST /jobs/{id}/retry` | system_write | Requeues a failed job's failed issues. |
| `DELETE /jobs/{id}` | system_write | Cancels a queued or running job between batches. |
| `POST /fields` | configure | `{roles}`: a job that creates the unmapped fields and maps them (§8). |
| `GET /workflows` | configure | The Project's workflows and whether each is on, read live, for settings (D43). |

`CreateWorkspace` (plan 04) gains `create_fields: Vec<FieldRole>`, which queues the same job
after the workspace is stored.

## 4. Inline edits

`PATCH …/issues/{id}`:
1. Authorize, find the issue's item in this workspace, and validate the patch.
2. Get the user's token (plan 03 §5). A missing or revoked token is `user_token_missing`, and
   the client asks the user to sign in again.
3. If the patch touches the body (`body`, `predecessors`, `reset_meta`), or changes `blocked_by`
   for an FS link, re-read the issue's body from GitHub:
   - `MetaState::split` the fresh body.
   - **Prose (D89):** if the fresh prose isn't the patch's `base`, refuse with `edit_conflict`
     (409), with the current prose and version in `details`. Otherwise use the patch's prose.
   - **Metadata:** apply `predecessors` or `reset_meta` to the fresh block. Predecessor
     references are written as `owner/repo#N`, current names (D60). An empty block is removed
     (D61).
   - `join` the two. Title-only edits skip this step.
4. Build the GraphQL mutations and send them in one request, aliased (`m0: updateIssue …`,
   `m1: updateProjectV2ItemFieldValue …`):
   - `updateIssue` (title, body, assignees, labels, milestone)
   - `closeIssue` with `stateReason`, or `reopenIssue`
   - `addSubIssue` with `replaceParent`, or `removeSubIssue`
   - `addBlockedBy`, `removeBlockedBy`
   - `updateProjectV2ItemFieldValue` or `clearProjectV2ItemFieldValue` per field
   - `updateProjectV2ItemPosition`
   `SetEdit::Change` resolves against the fresh issue when the body was re-read, else against the
   stored one; last-write-wins covers the gap (D15).
5. Refetch the issue and the item through sync with provenance
   `{source: circular, actor: user}`. Their events reach every stream, the caller's included.
6. Record a status intent if the patch set a status (§6.2).
7. Answer `200 {issue, item}`. If GitHub refused any mutation, answer with that error instead:
   `github_forbidden` (403) when the user lacks access, otherwise `github_graphql`, with the
   aliases that failed in `details`. The refetch still ran, so the replica shows what did land.

The response's versions let the client know when its replica has caught up (§7).

## 5. Creating issues

`POST …/issues` with `{repo, title, prose, patch}`:
1. `createIssue` with the user's token. Assignees, labels and milestone from `patch` go in the
   same call; so does `parentIssueId`.
2. `addProjectV2ItemById` with the **installation** token, since adding to the Project is a
   system write (D41). The issue then exists in GitHub even if this fails; the error says so and
   the next reconciliation adds it if its repo is auto-added.
3. The item fields from `patch` (status, priority…) are written with the user's token. A
   missing status gets the first `unstarted` option. A missing position puts the item at the
   top of its column.
4. Refetch both and answer `201 {issue, item}`.

**Auto-add (D6):** when sync stores a newly opened issue whose repo is in a workspace's
`auto_add_repos` and the Project lacks it, it queues an `auto_add` job.

## 6. Jobs (D45, D88, D92)

### 6.1 The queue

`WriteJob` replaces plan 01's placeholder. It's a workspace-scoped object, so it streams like
any other kind and joins the snapshot while it exists.

```rust
pub struct WriteJob {
    pub workspace: WorkspaceId,
    pub kind: JobKind,
    pub requested_by: Option<UserId>,         // None for system jobs
    pub state: JobState,                      // Queued | Running | Done | Failed | Canceled
    pub total: u32,
    pub done: u32,
    pub failures: Vec<JobFailure>,            // { issue, error: ApiError }
    pub attempts: u32,
    pub finished_at: Option<DateTime<Utc>>,
}

pub enum JobKind {
    Patch { issues: Vec<IssueId>, patch: IssuePatch },    // bulk, user token
    StatusSync { issue: IssueId, change: StatusSync },    // §6.3
    Reassert { item: ProjectItemId, option: OptionId },   // §6.2
    AutoAdd { issue: IssueId },
    CreateFields { roles: Vec<FieldRole> },
}
```

- **Claiming.** Workers lease jobs from a small `write_job_leases` table (job id, leased until,
  not before), as sync leases its targets, so `objects` holds only what clients see. A lease
  past its time returns the job to the queue; `done` counts finished issues, so a resumed job
  skips them.
- **Batching.** Bulk jobs send up to 20 aliased mutations per request and pause between
  requests to stay under GitHub's secondary limits on mutations. The progress object is updated
  once per batch, not once per issue.
- **Tokens.** `Patch` uses the requester's token; the job fails at once with
  `user_token_missing` if it's gone. Every other kind uses the installation token.
- **Failures.** Transient errors (5xx, rate limits, timeouts) retry with backoff, up to 5
  attempts per batch. A permanent error for one issue lands in `failures` and the job goes on.
  A job ends `Done` with no failures, else `Failed`. `retry` requeues only the failed issues.
- **Ordering.** Jobs for the same issue run in creation order. Jobs for different issues run in
  parallel across workers (2 by default).
- **Pruning.** Finished jobs are deleted after 7 days, with the hourly event prune.

### 6.2 Status reassertion (D43)

When Circular writes a status, inline or in a job, it stores an **intent**: item, option and
time, in a `status_intents` table. When sync then stores that item with a different status
**within 2 minutes**, and the change didn't come from Circular, it queues one `Reassert` job
and marks the intent used. A reassertion writes its own intent, already used, so a workflow
that keeps fighting wins after one round: Circular never loops. The settings page lists the
Project's enabled workflows (`GET …/workflows`), since GitHub has no mutation to turn them off.

### 6.3 Status ↔ open/closed sync (D7, D90)

Sync checks two rules each time it stores an item or an issue:

| Observed | Job |
| --- | --- |
| The status moved into `done` while the issue is open | close as completed |
| The status moved into `canceled` while the issue is open | close as not planned |
| The status moved out of `done`/`canceled` while the issue is closed | reopen |
| The issue closed as completed while its status isn't `done` | set the workspace's `default_done` |
| The issue closed as not planned while its status isn't `canceled` | set the first `canceled` option, else `default_done` |
| The issue reopened while its status is `done`/`canceled` | set the previous status (D90) |

- The job re-checks the rule against fresh GitHub state before writing, so two quick toggles
  don't fight.
- Each rule converges: after the job, both sides agree and neither rule fires again.
- A shared issue (D55) in two workspaces is closed or reopened once; the status side runs per
  workspace.

## 7. Client (`circular-client`)

- **Typed methods** for every route in §3.
- **`Pending`**, an overlay beside the `Replica`:
  - `apply(issue, patch) -> PendingId` patches the view at once and keeps the inverse for undo.
  - `resolve(id, Ok(versions))` keeps the overlay until the replica reaches those versions, so
    the view doesn't flicker back to the old value.
  - `resolve(id, Err(e))` drops it, which is the rollback.
  - `view(&Replica, &IssueId)` gives the issue and item with every pending patch applied in
    order.
- **Undo** sends the inverse patch as a new edit. A body undo carries the edited prose as its
  `base`, so a later edit on GitHub turns undo into a conflict, not a silent overwrite.
- `WriteJob`s arrive in the replica like any other kind; `Replica::jobs()` lists the active
  ones.

## 8. Creating fields (D30)

A `CreateFields` job, with the installation token, for each requested role:

| Role | Field |
| --- | --- |
| priority | single select "Priority": Urgent, High, Medium, Low (D36) |
| estimate | number "Estimate" |
| start | date "Start date" |
| target | date "Target date" |
| cycle | iteration "Cycle", 2-week iterations starting next Monday, if the API can create iteration fields; otherwise the job fails that role with a message to add it on GitHub |

It reads the Project definition again, writes the new field ids into the workspace mapping
(with `Configure` provenance), and queues the workspace sweep so item values are read.

## 9. Codes

| Code | Name | HTTP | When |
| --- | --- | --- | --- |
| 1016 | `patch_invalid` | 422 | A patch fails validation (§2). |
| 3013 | `edit_conflict` | 409 | The prose changed on GitHub since the edit's base (D89). |
| 4013 | `github_forbidden` | 403 | GitHub refused the user's write for lack of access. |
| 4014 | `job_failed` | – | Inside `JobFailure`, when no more specific code fits. |

## 10. Tests

**Unit:**
- `IssuePatch` wire goldens, `apply` and `inverse` round trips, and validation cases
- body splicing: prose replaced with the block kept, predecessors rewritten, an empty block
  removed, an invalid block refused, then reset
- the status-sync rules as a table
- `Pending`: overlay, resolve, rollback, ordering of several pending patches

**Server (`db_write_*`), against `FakeGitHub`, which gains mutations:**
- inline edit of each field group, checking GitHub's state, the stored object, the field log's
  actor and source, and the event on another member's stream
- `edit_conflict` when the fake's prose changed after the base
- `github_forbidden` from a user without repo access, with the refetch still applied
- create, with and without Project fields; auto-add from a webhook
- comments: create, edit, delete
- a bulk job across 45 issues: batching, progress on the stream, one permanent failure, retry,
  restart mid-job (lease expiry), cancel
- status sync: each rule, and a shared issue in two workspaces
- reassertion: a workflow overwrite within 2 minutes is reverted once, a second is left
- field creation at setup and via `POST /fields`, then mapped values read

**Live (`live_`), opt-in:** one inline edit, one create and one comment against the test org.

## 11. Implementation steps

1. Types: `IssuePatch` with `apply`, `inverse` and validation, `WriteJob`, codes, goldens.
2. `circular-github`: the mutations, aliased batching, and the fake's mutation handlers.
3. Inline edits and body splicing; refetch with `circular` provenance.
4. Create, auto-add and comments.
5. The job queue and worker; bulk patches.
6. Status sync and reassertion.
7. Field creation and workflows.
8. Client: methods, `Pending`, undo.
9. Tests, then docs.

## 12. Acceptance criteria

- Every write in §3 works against the fake, and the inline ones against the live org.
- A member's edit reaches another member's stream through the normal event path, with the field
  log naming the member and `circular`.
- No write ever loses prose silently: a stale base is a conflict.
- Jobs survive a restart and show progress and failures on the stream.
- Status and open/closed never disagree for longer than one job, and reassertion never loops.
- `just check` and `just test` pass.

## Gap-fills (flag any you disagree with)

1. **Writes refetch through sync (§1).** The response and the stream carry only what GitHub
   holds; nothing speculative is stored.
2. **Project field edits use the user's token** (D3, D28). A member without write access to the
   Project gets `github_forbidden`. Only D41's system writes use the installation token.
3. **Adding to the Project on create uses the installation token**, as auto-add does, so a
   user who can create issues in a repo can always get them onto the board.
4. **Board moves are part of `IssuePatch`** (`position`), so dragging a card to another column
   is one request that sets status and position together.
5. **Not planned maps to the first `canceled` option** (§6.3), since D7 names only `done` for
   closing on GitHub.
6. **The reassertion window is 2 minutes,** and one reassertion per intent.
7. **Job leases live in their own table**, so `write_job` objects stay what clients see.
8. **Two job workers, 20 mutations per request.** Both are config keys under `[server]`
   (`write_workers`, `write_batch`).
9. **Comment edits are last-write-wins**, unlike issue prose (D89 covers issue bodies only).
10. **Finished jobs are pruned after 7 days**, alongside events (D86).
11. **A bulk edit names at most `max_bulk_issues` issues** (`[server]`, 200 by default, the
    user's choice on 2026-12-14). A larger one is refused with `bulk_too_large` before a job
    is queued, so a select-all on a large view writes nothing.
12. **A status remap queues no status sync** (the user's choice on 2026-12-14). §6.3's item
    rules compare the item's old and new value of the field mapped as Status now, read from
    `ProjectItem.fields`. Mapping another field moves no item, so it closes and reopens
    nothing; a later move in the new field syncs as usual.

## Implementation notes

1. **Writes live in `sync`.** Every write ends in sync's writers, so the write path is part of
   `SyncEngine`: `sync/edit.rs` (inline edits, create, comments), `sync/jobs.rs` (the queue and
   worker), `sync/status.rs` (the §6.3 rules, reassertion, auto-add) and `sync/fields.rs` (§8).
   Job workers take `&Auth` for bulk edits' user tokens. `AppState::run` starts them next to
   sync's workers.
2. **One aliased document per request.** `circular_github::mutation` has a closed `Mutation`
   enum and `GitHub::mutate(Writer, &[Mutation])`, which sends `mutation Batch(...)` with
   `m{i}: field(input: $v{i})` and returns one result per mutation, matched by `path[0]`. An
   error with no path applies to every mutation that has no data. `RATE_LIMITED` fails the
   whole request. The fake parses the same aliases and applies each mutation to its state; it
   records `(field, actor)` for every write and refuses writes from users given to
   `deny_writes`.
3. **When the issue is read fresh first.** Before body edits, any `blocked_by` edit (for the
   cycle check, D49), and relative set edits (`SetEdit::Change`), the issue is refetched with
   source `reconcile`. Other edits resolve against the stored issue (D15 covers the gap).
4. **`write_patch` is `prepare` then `settle`.** A bulk job prepares issues until the batch
   holds `write_batch` mutations, sends them in one request, then settles each issue. Title,
   description and position can't be bulk-edited, so one issue's mutations never depend on
   another's.
5. **`WriteJob.kind` is `task`.** Snapshot lines are tagged `kind`, and a `WriteJob` is a
   newtype variant, so a field named `kind` collided. `job_wire` checks the snapshot line round
   trips. `JobKind::Patch` boxes its patch (clippy's `large_enum_variant`).
6. **Queue details.** A lease lasts 120 s and is renewed before each batch. A job is skipped
   while an earlier lease row overlaps its `issues` (`&&`), so a job in backoff holds back
   later jobs for the same issue; a reassertion is keyed by its item. Transient errors (5xx,
   rate limits, transport, retryable database errors) back off `2^attempts` seconds; the fifth
   fails what is left. Retrying a job that isn't `failed` is `bad_request`. A failure with no
   issue (the token was gone) means nothing ran, so retry keeps every issue not yet done. The
   1-second pause between a bulk job's requests is `JobConfig::pause`, not a config key; tests
   set it to zero. Finished jobs are pruned with events, after `event_retention_days`.
7. **Status rules fire on changes only.** The hooks run after sync stores an item or issue
   that it already had, so the first sweep never queues jobs for old closed issues. A cleared
   status doesn't reopen an issue. `duplicate` counts as not planned. A job re-checks with
   `agrees(ws, state, status)` after refetching both sides, then writes with the installation
   token. If neither a canceled option nor `default_done` exists, no rule sets a status.
8. **Reassertion comes first.** A status change whose source isn't `circular` is checked
   against an unused intent from the last 2 minutes. If it is reasserted, the status rules
   don't also run for that change. Status-sync writes record an intent like any other.
9. **Auto-add takes issues that are new to the store, open, and created in the last 24 hours,**
   so refetching an old issue through a reference never adds it to the board.
10. **Created issues** get the first `unstarted` status and the top of the board unless the
    patch says otherwise, written with the user's token after the installation token adds the
    item.
11. **Field creation** gives a created Status field Todo, In Progress and Done, and Cycle 14-day
    iterations from next Monday. New fields are mapped by id, and Priority's options are matched
    by name. The workspace is then swept. `Workflow` has no `number`: the Project query reads
    only `name` and `enabled`.
12. **Test harness.** `tests/support` holds the served API over the fake, shared by `api.rs`
    and `writes.rs`. The write tests are `db_api_write_*`, in the serial group, since they serve
    the API and watch streams. They run jobs with `SyncEngine::drain_jobs`.
13. **Live writes** (`circular-github/tests/live_writes.rs`) run at the client level, not through
    the server: they check the real schema's input names and that one bad mutation fails under
    its own alias. They also need `CIRCULAR_LIVE_USER_TOKEN` and `CIRCULAR_LIVE_REPO_ID`, and
    each run leaves two closed issues behind. Creating fields isn't covered live, since the
    test Project would keep them; whether GitHub accepts `ITERATION` in
    `createProjectV2Field` is still unconfirmed (§8 allows for it failing).

### Issue-backed Project fields (2026-12-12)

GitHub lets a Project field be backed by one of the org's issue fields. Values of such a field
live on the issue: `updateProjectV2ItemFieldValue` refuses them, and items report them as
`ProjectV2ItemIssueFieldValue`. The user chose to keep the link in the workspace:

- **Stored link.** `Workspace.issue_fields` maps each backed Project field to its issue field's
  id. For a single select, it also maps each Project option to the issue field's option of the
  same name. `map::definition` rebuilds it whenever the Project's definition is read. It is
  omitted when empty, so older workspaces read unchanged.
- **Reads.** The item query asks for `ProjectV2ItemIssueFieldValue`, and `map::field_value`
  turns it into the ordinary `FieldValue`. An issue option becomes its Project option.
- **Writes.** `edit::field_mutation` is the one place a field write is built. For a backed field
  it sends `setIssueFieldValue` on the issue, translating the option. A clear sends
  `delete: true`.
