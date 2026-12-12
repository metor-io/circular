# Plan 02: GitHub client and sync

Builds on [`00-overview.md`](00-overview.md), which wins on conflict, and on plan 01. This plan
applies D3, D5–D8, D11, D44, D46, D58, D60, D65–D72.

It delivers:
- **`circular-github`** (new crate, D66): App authentication, a GraphQL and REST client with
  rate-limit handling, the queries sync needs, and webhook verification and parsing.
- **`circular-server/src/sync`:** the webhook inbox (D68), a deduplicating queue of things to
  refetch (D67), the writers that turn GitHub data into plan 01's objects, reconciliation (D70)
  and the polling dev mode (D46).
- **Changes to `circular-types`:** a fractional-index `position` module, `Workspace` adjusted for
  D65, and 4xxx error codes.

Sync is read-only toward GitHub. Every write to GitHub, including D7's "closed on GitHub → default
Done" and D43's status reassertion, belongs to plan 05. Creating workspaces and mounting the
webhook route on a server belong to plan 04. This plan exposes the functions they call.

## 1. What sync maintains

For each workspace, sync keeps these up to date:

- the Project definition (status options, iterations, field ids) inside the `Workspace` object
- one `project_item` per Project item whose content is an **issue** (D69: pull requests and
  drafts are skipped and logged once at debug level)
- the `issue` behind each item, and its `comment`s
- the `repo`, `user`, `label` and `milestone` objects those issues reference (D71)

**Mirror objects outlive workspaces.** An issue that leaves every workspace's Project is kept,
because it may be a predecessor that a TOML block references. The daily sweep deletes mirror
objects that nothing references any more (§6.2).

## 2. Configuration

```toml
[server.github]
app_id = 123456
private_key_path = "/etc/circular/github-app.pem"
# token_path = "/etc/circular/github-token"  # token mode (D112), instead of app_id and private_key_path
webhook_secret_path = "/etc/circular/webhook-secret"
api_url = "https://api.github.com"        # GraphQL is {api_url}/graphql; tests point this at the fake
mode = "webhooks"                          # or "polling" (D46)
poll_interval_secs = 60                    # polling mode only
reconcile_interval_mins = 60               # D70, incremental
full_sweep_hours = 24                      # D70
inbox_retention_days = 7
```

`SyncConfig` is a serde struct in `circular-server::sync`. Plan 04 embeds it in the server's
config file. Secrets are read from files, as in metor-ci.

## 3. `circular-github`

### 3.1 Authentication

```rust
pub struct AppCredentials { pub app_id: u64, key: jsonwebtoken::EncodingKey }
impl AppCredentials {
    pub fn from_pem(app_id: u64, pem: &[u8]) -> Result<Self, GitHubError>;
    /// An RS256 app JWT, valid for 9 minutes and backdated 60 s against clock skew.
    fn jwt(&self, now: DateTime<Utc>) -> Result<String, GitHubError>;
}

pub struct InstallationTokens { /* per-installation cache behind a tokio Mutex */ }
impl InstallationTokens {
    /// A cached token for `installation`, refreshed when it has under 5 minutes left.
    pub async fn get(&self, installation: u64) -> Result<Secret, GitHubError>;
}
```

`POST /app/installations/{id}/access_tokens` mints tokens. `Secret` wraps the string and redacts
it in `Debug`. Plan 03 adds user tokens (D41) next to these.

### 3.2 The client

```rust
pub struct GitHub { http: reqwest::Client, api_url: Url, tokens: InstallationTokens, budget: RateBudget }

impl GitHub {
    /// Runs a named GraphQL operation as `installation`. GraphQL `errors` become
    /// `GitHubError::GraphQl`, except NOT_FOUND on a `node(id:)` lookup, which returns `Ok(None)`.
    pub async fn graphql<Q: Query>(&self, installation: u64, vars: &Q::Vars) -> Result<Q::Data, GitHubError>;
    /// A REST call, for the few things GraphQL lacks.
    pub async fn rest<T: DeserializeOwned>(&self, installation: u64, method: Method, path: &str, body: Option<&Value>) -> Result<T, GitHubError>;
}

/// A hand-written GraphQL operation: its text, variables and response shape (D66).
pub trait Query { const NAME: &'static str; const TEXT: &'static str; type Vars: Serialize; type Data: DeserializeOwned; }
```

`Query` has many implementations, one per operation, so it isn't a single-impl trait. Requests
send `operationName`, which the fake GitHub matches on (§8).

**Rate limits.** `RateBudget` tracks `x-ratelimit-remaining` and `x-ratelimit-reset` for each
installation and resource (`core`, `graphql`):
- When `remaining` falls below a floor (100), calls wait until the reset.
- A secondary limit (403 or 429 with `retry-after`, or the "secondary rate limit" message) waits
  and retries, up to 3 times.
- A 5xx response retries with jittered backoff, up to 3 times.

Waiting and retrying live in the client, so sync code never sees a transient error. It sees only
`GitHubError::RateLimited` once every retry has failed.

### 3.3 Queries

All issue-shaped queries share one fragment:

```graphql
fragment IssueFull on Issue {
  id number title body state stateReason createdAt updatedAt closedAt
  repository { id name owner { login } isPrivate isArchived }
  author { login avatarUrl ... on Node { id } ... on Bot { __typename } }
  assignees(first: 20) { totalCount nodes { id login name avatarUrl } }
  labels(first: 50) { totalCount nodes { id name color description } }
  milestone { id number title dueOn state }
  issueType { name }
  parent { id }
  subIssues(first: 50) { totalCount nodes { id } }
  blockedBy(first: 50) { totalCount nodes { id } }
  comments { totalCount }
  projectItems(first: 20, includeArchived: true) { nodes { id project { id } } }
}
```

| Operation | Purpose |
|---|---|
| `ProjectDefinition($project)` | fields (id, name, data type), single-select options, iterations (including completed ones), and `workflows { name enabled }` for plan 05's warning |
| `ProjectItems($project, $after)` | 100 items per page, `orderBy: {field: POSITION, direction: ASC}`: id, `type`, `isArchived`, `updatedAt`, content id, and up to 50 field values (text, number, date, single-select option id, iteration id, each with its field id) |
| `ProjectItemIds($project, $after)` | the same pages with only id, `type`, `updatedAt` and content id, for the incremental pass and reordering (§5.4) |
| `ProjectItem($id)` | one item with its field values. Null means deleted |
| `Issue($id)` | `IssueFull` for one node. Null means deleted, or transferred out of reach |
| `IssueComments($issue, $after)` | 100 comments per page: id, body, author, timestamps |
| `IssueConnectionsPage($issue, $kind, $after)` | the rest of `assignees`, `labels`, `subIssues` or `blockedBy` when `totalCount` exceeds the first page |
| `RepoIssuesSince($owner, $name, $since, $after)` | ids of issues updated since a time (`filterBy: {since}`), for the incremental pass |
| `Repo($id)` | id, owner, name, private and archived flags, for renames and transfers |

Each query gets a test that checks it against a recorded response shape. The opt-in live suite
(§8.2) checks the texts against the real schema.

### 3.4 Webhooks

```rust
pub struct WebhookSecret(Secret);
impl WebhookSecret {
    /// Checks `X-Hub-Signature-256` (HMAC-SHA256, constant time) over the raw body.
    pub fn verify(&self, signature_header: &str, body: &[u8]) -> Result<(), GitHubError>;
}

/// The parts of a delivery sync uses.
pub struct Delivery { pub id: String, pub event: String, pub action: Option<String>,
                      pub installation: Option<u64>, pub sender: Option<NodeRef>, pub payload: Value }
```

`Delivery::signals()` turns a delivery into what to refetch (§5.2). The mapping is pure and
unit-tested per event.

## 4. Mapping GitHub data to objects

The mapping functions are pure (`sync/map.rs`) and covered by tests built from fixtures.

- **Issue.** `body` goes through `MetaState::split(body, Some(&own_ref))` (plan 01 §4.3).
  `state` and `stateReason` become `IssueState`; a missing reason on a closed issue reads as
  `Completed`. Connections longer than their first page are completed with
  `IssueConnectionsPage` before the write. `former_refs` carries over from the stored object.
- **User.** It is a bot when `author.__typename == "Bot"`. A deleted account ("ghost", null
  author) becomes `author: None`.
- **Project item.** `fields` keeps every value by field id. The typed fields are resolved through
  `Workspace::mapping` (plan 01 gap-fill 4): status option, priority option to `Priority` through
  `PriorityField::level`, estimate number, start and target dates, cycle iteration. A value of
  the wrong type for its role is kept in `fields` and leaves the typed field `None`.
- **Project definition.** It refreshes `Workspace::statuses` and `iterations`.
  - Existing options keep their category.
  - A new option gets a category from its name (gap-fill 3): `backlog` → Backlog; `todo`,
    `to do`, `planned` or `ready` → Unstarted; `done`, `complete` or `completed` → Done;
    `cancel*`, `won't do` or `duplicate` → Canceled; anything else → Started.
  - Removed options drop out.
  - `default_done` is cleared if its option vanished.
  - A mapped field that was deleted on GitHub is unmapped, and a warning is logged.

## 5. Sync engine

### 5.1 Inbox (D68)

```sql
CREATE TABLE webhook_deliveries (
  id            text PRIMARY KEY,                -- X-GitHub-Delivery: duplicates are dropped
  event         text NOT NULL,
  action        text,
  installation  bigint,
  payload       jsonb NOT NULL,
  received_at   timestamptz NOT NULL DEFAULT now(),
  attempts      integer NOT NULL DEFAULT 0,
  next_attempt  timestamptz NOT NULL DEFAULT now(),
  processed_at  timestamptz,
  error         text);
CREATE INDEX webhook_deliveries_pending ON webhook_deliveries (next_attempt) WHERE processed_at IS NULL;
```

`sync::receive(&state, headers, body) -> StatusCode` verifies the signature (401 if it fails),
inserts the delivery with `ON CONFLICT DO NOTHING`, and returns 202. Plan 04 mounts it at
`POST /github/webhook`.

The **inbox worker** claims pending rows with `FOR UPDATE SKIP LOCKED`. It turns each into
signals, enqueues them as sync targets (§5.2) and marks the delivery processed, all in one
transaction. A failure backs off exponentially; after 10 attempts the row stays with its error
for an admin to see (plan 04). Processed rows older than `inbox_retention_days` are pruned.

### 5.2 Targets: what to refetch (D67)

```sql
CREATE TABLE sync_targets (
  kind         text NOT NULL CHECK (kind IN ('issue','item','comment','comments','project','repo','order')),
  node_id      text NOT NULL,          -- issue, item, comment, repo or project node id
  workspace    text,                   -- for 'item', 'project' and 'order'
  source       text NOT NULL,          -- FieldSource of the newest signal
  actor        text,                   -- sender node id of the newest signal
  github_at    timestamptz,
  not_before   timestamptz NOT NULL DEFAULT now(),
  attempts     integer NOT NULL DEFAULT 0,
  PRIMARY KEY (kind, node_id));
```

Enqueueing upserts. A target that's already pending keeps its slot and takes the newest
provenance, so a burst of deliveries about one issue becomes one refetch. A new signal waits
**2 seconds** (`not_before`) before it can run, which gives a burst time to coalesce.

| Delivery | Targets |
|---|---|
| `issues.*` (except below) | `issue` |
| `issues.deleted` | `issue`; the refetch returns null, so the issue and its items are deleted |
| `issues.transferred` | `issue` for the old node and the new one (§5.5) |
| `issue_comment.*` | `comment` and its `issue` (comment count) |
| `sub_issues.*` | `issue` for parent and child |
| `issue_dependencies.*` | `issue` for both ends |
| `projects_v2_item.created/edited/archived/restored/converted/deleted` | `item`, in the workspace whose Project it is |
| `projects_v2_item.reordered` | `order` for that workspace (§5.4) |
| `projects_v2.*` | `project` |
| `label.*`, `milestone.*` | each referenced `issue` carrying it (found by index), so their objects refresh |
| `repository.renamed/transferred/privatized/publicized/archived` | `repo` |
| `installation.*`, `installation_repositories.*` | none. Logged; plan 04 shows installations |
| anything else, or one for a Project no workspace uses | none. The row is still recorded and pruned |

The **target worker** claims due targets with `SKIP LOCKED`, refetches each, and writes the
result through `Tx` with the target's provenance. A refetch first checks that the target is
still relevant: an item in a workspace's Project, or an issue that some item, predecessor or
comment references. Plan 01's unique indexes prevent duplicate rows when two workers race.

### 5.3 Writers

Each writer fetches the current GitHub state and, in one `Tx`:
- upserts the object, writing only if the payload differs, so the version doesn't churn
- upserts the referenced `repo`, `user`, `label` and `milestone` objects when they're new or
  changed (D71)
- deletes what GitHub reports gone: an item whose refetch is null, or an issue that's null and
  not transferred, together with its items and comments

A **new item** enqueues its issue. A **new issue** enqueues its comments (`comments` target,
paged).

**Provenance.** Webhook-driven writes record `webhook` with the sender as actor and the delivery
time. The incremental and full passes record `reconcile`, and polling mode records `poll`
(plan 01's `Provenance`).

### 5.4 Board order (D11)

`position` is a fractional-index key (plan 01 §3.4). The new `circular_types::position` module
provides:

```rust
/// A key strictly between `a` and `b` (either may be open), base-62, never ending in '0'.
pub fn between(a: Option<&str>, b: Option<&str>) -> String;
/// `n` evenly spaced keys for a fresh ordering, as short as possible.
pub fn spread(n: usize) -> Vec<String>;
/// New keys for `items` (in GitHub's order, with their current keys) that rewrite as few as
/// possible: keys on a longest increasing subsequence are kept, the rest get `between` keys.
pub fn rekey(items: &[Option<&str>]) -> Vec<Option<String>>;
```

An **`order` target** pages `ProjectItemIds` in `POSITION` order and calls `rekey`. Only items
whose key changes are written, so a single drag on GitHub writes one row. The first full sync
uses `spread`. New items get a key from their neighbours in the next `order` pass, and until then
they are placed last with `between(last, None)`.

**To verify (gap-fill 7):** that `items(orderBy: {field: POSITION})` returns the board's manual
order. The live suite has a test for it. If it doesn't hold, order comes only from Circular's own
moves, and `reordered` deliveries are ignored.

### 5.5 Renames and transfers (D60)

- **Repo renamed or transferred:** the refetched `Repo` differs in owner or name. The old full name
  is pushed onto `former_names` (newest first, deduplicated).
- **Issue transferred:** GitHub creates a new issue node.
  - In one `Tx`, the old issue object is deleted first, which frees `objects_issue_ref` (plan 01's
    note for this plan).
  - The new one is written with the old reference added to `former_refs`, and its items are
    enqueued.
  - TOML references to the old `owner/repo#N` still resolve through `former_refs`.
- **Resolving a reference** (`sync::resolve(&IssueRef) -> Option<IssueId>`) checks, in order:
  - the repo by current name, then the issue by number
  - the repo by `former_names`
  - issues by `former_refs`, via a new GIN index:
    `objects_issue_former_refs ON objects USING gin ((payload->'former_refs')) WHERE type = 'issue'`

### 5.6 Concurrency and shutdown

Both workers run as tokio tasks with a configurable parallelism (default 4) and stop on a
`CancellationToken`. `Sync::spawn(pool, github, config) -> SyncHandle` starts them along with the
reconciliation scheduler. `Sync::bootstrap(workspace)` runs a workspace's first full sync
inline; plan 04 calls it after creating a workspace, and tests call it directly.

## 6. Reconciliation (D70)

### 6.1 Incremental (hourly)

For each workspace:
1. Page `ProjectItemIds`. An item that's new, or whose `updatedAt` is later than the stored
   `item_updated_at`, gets an `item` target. A stored item missing from the pages gets an `item`
   target too; its refetch decides between archived and deleted. The page order also feeds one
   `order` target.
2. For each repo with issues in the workspace, query `RepoIssuesSince(watermark)`. Each issue id
   that's in the workspace gets an `issue` target. The repo's watermark advances to the newest
   `updatedAt` seen, minus 5 minutes of overlap.

Item `updatedAt` isn't part of the spec. It lives in a sync table, so it never shows in the watch
feed:

```sql
CREATE TABLE sync_state (
  workspace        text PRIMARY KEY,
  last_incremental timestamptz,
  last_full        timestamptz,
  repo_watermarks  jsonb NOT NULL DEFAULT '{}',   -- repo node id → timestamp
  item_updated_at  jsonb NOT NULL DEFAULT '{}');  -- item node id → GitHub updatedAt
```

### 6.2 Full sweep (daily)

The sweep runs a `project` target, then every item, issue and comment page directly, and
writes whatever differs. It then deletes mirror objects nothing references: issues not in any
workspace and not named by any predecessor, comments of deleted issues, and repos, users, labels
and milestones no remaining object points to.

### 6.3 Polling mode (D46)

With `mode = "polling"`, `receive` isn't mounted, and the incremental pass runs every
`poll_interval_secs` with source `poll`. The full sweep keeps its schedule.

## 7. Changes to `circular-types`

- **`position`** module (§5.4), with proptests for:
  - `between` always lands strictly between its bounds
  - `spread` keys are sorted and short
  - `rekey` produces a sorted key list and leaves a maximal subsequence unchanged
- **`Workspace`** (D65): `installation_id: u64` becomes required, and `ProjectRef::owner_kind`
  and `OwnerKind` are removed, since every Project is an organization's. This is a wire change,
  and the golden test is updated.
- **Codes**, 4xxx:

| Code | Name | HTTP |
|---|---|---|
| CIR-4001 | `github_http` | 502 |
| CIR-4002 | `github_graphql` | 502 |
| CIR-4003 | `github_rate_limited` | 503 |
| CIR-4004 | `github_auth` | 502 |
| CIR-4005 | `github_private_key` | – |
| CIR-4006 | `webhook_signature_invalid` | 401 |
| CIR-4007 | `github_unexpected` | 502 |

## 8. Tests

### 8.1 Fake GitHub (D72, CI)

`circular-github` gets a `testing` feature with `FakeGitHub`, a wiremock server that serves:
- `POST /app/installations/{id}/access_tokens`
- GraphQL responses matched by `operationName` and variables, built from small builders
  (`fake::issue(..)`, `fake::item(..)`) rather than large recorded files
- REST endpoints on demand

It also signs deliveries with a test secret.

**Unit tests:**
- the JWT's claims and signature
- token caching and refresh
- each rate-limit path, under a paused tokio clock
- signature verification, including a tampered body and a wrong secret
- `Delivery::signals()` for each row of §5.2
- the mapping functions (§4)

**DB tests (`db_` prefix):**
- `bootstrap` mirrors a Project of 3 issues, 1 PR and 1 draft into the expected objects and
  field events
- a delivery burst for one issue coalesces into one refetch
- a duplicate delivery id is ignored
- item edited, archived, restored and deleted
- issue transferred: references resolve and there's no unique-index collision
- repo renamed
- comment created and deleted
- reorder rewrites exactly the moved item's key
- the incremental pass finds drift that a dropped webhook left
- the full sweep removes orphaned mirror objects
- a new status option gets the category its name suggests
- a no-op refetch doesn't bump the version

### 8.2 Live (opt-in)

Tests named `live_*` return early unless these are set: `CIRCULAR_LIVE_APP_ID`,
`CIRCULAR_LIVE_KEY_PATH`, `CIRCULAR_LIVE_INSTALLATION_ID`, `CIRCULAR_LIVE_PROJECT_ID`. They
run every query in §3.3 against the real test Project and assert only on shape. One test checks
that the `POSITION` order matches the board (§5.4). They never write.

## 9. Implementation steps

Each step ends with `just check` and `just test` passing.

1. `circular-types`: `position`, the `Workspace` change, codes.
2. `circular-github`: credentials, tokens, client, rate budget, fake GitHub.
3. Queries and webhook parsing, with their tests.
4. Migration 2 (`webhook_deliveries`, `sync_targets`, `sync_state`, the `former_refs` index), the
   mapping functions, the writers.
5. Workers, `receive`, `bootstrap`, ordering.
6. Reconciliation and polling mode, then the DB tests of §8.1.
7. The live suite.

## 10. Acceptance criteria

- `just check` and `just test` pass with no network access.
- With the live variables set, `cargo nextest run -E 'test(/^live_/)'` passes against a test
  org's Project.

## Gap-fills (flag any you disagree with)

1. **`sync_targets` as a second table** between the inbox and the writers, keyed by
   (kind, node id), so bursts and reconciliation share one deduplicated queue (§5.2).
2. **A 2-second coalescing delay** before a signal is refetched (§5.2).
3. **Category guesses for new status options**, by name (§4).
4. **Mirror objects outlive workspaces**, and the daily sweep garbage-collects unreferenced ones
   (§1, §6.2).
5. **Item `updatedAt` and repo watermarks in `sync_state`**, not in objects, so they stay out of
   the watch feed (§6.1).
6. **`installation_id` required and `OwnerKind` removed** from `Workspace` (§7).
7. **Order from `items(orderBy: POSITION)`** with longest-increasing-subsequence rekeying. If
   the live test shows it doesn't match the board, `reordered` deliveries are ignored (§5.4).
8. **Inbox retry limit of 10 attempts**, and failed rows kept for admins (§5.1).
9. **First-page sizes** (20 assignees, 50 labels, 50 sub-issues, 50 blocked-by, 20 project
   items), completed with follow-up pages (§3.3).
10. **A missing close reason reads as `Completed`** (§4).
11. **`label.*` and `milestone.*` events** refetch the issues carrying them, rather than updating
    the label or milestone objects directly (§5.2).

## Implementation notes

Built as planned, with these deviations and small choices:

- **`SyncEngine`, not `Sync`.** A type named `Sync` shadows the standard marker trait wherever
  it's imported, and the tests hit exactly that. The API is `SyncEngine::new(pool, github,
  secret, config)` (or `from_config`, which reads the key and secret files), then `spawn() ->
  SyncHandle` with `shutdown()`, plus `bootstrap(ws)`, `receive(headers, body)`, `resolve(ref)`,
  `incremental(ws, source)`, `full_sweep()` and `collect_garbage()`. `drain()` processes the
  inbox and queue inline, ignoring the coalescing delay; `bootstrap` and the tests use it.
- **`receive` returns 400** for a delivery missing its headers or not JSON (new code CIR-4008
  `webhook_bad_payload`), and 503 if the insert fails. **CIR-4009 `github_config`** covers
  unreadable key or secret files.
- **`sync_targets` has more columns than §5.2 lists.**
  - `installation`: every refetch needs a token, and an issue isn't tied to a workspace.
  - `previous`: carries a transfer's old node to the new issue's writer.
  - `generation` and `leased_until`: a worker leases a row instead of holding a transaction
    across the GitHub call. A signal that arrives mid-refetch bumps the generation, so the row
    runs again rather than being lost.
  - `error`: shows why a target failed.
  
  Failed targets back off exponentially, capped at an hour, and never give up; reconciliation
  covers anything stuck.
- **A `ref` target kind.** A predecessor that resolves to nothing is fetched by `owner/repo#N`
  (`IssueByRef`), so issues outside the board that a TOML block names get mirrored (D71). This is
  what lets the sweep keep them (§6.2).
- **Signals are richer than "issue" or "item".**
  - `issues.transferred` becomes one `Transferred { old, new }` signal. Only the new node is
    refetched, carrying `previous`; refetching the old node first could delete it before its
    reference moved over.
  - Item signals carry their Project, so the inbox finds the workspace without a GitHub call.
  - `issue_comment.deleted` also refetches the issue, for its comment count.
- **Transfers and stale rows.** The issue writer deletes any other stored issue with the same
  `(repo, number)` before writing, because GitHub numbers are unique per repo. The item writer
  likewise deletes another item for the same issue in the workspace. Both prevent the
  unique-index collisions plan 01 warned about, even when a delivery was missed.
- **Queries.**
  - Every `node(id:)` lookup selects `__typename`. `NodeData::into_node(typename)` reads a node
    of another type, such as a PR id passed to an issue query, as `None`.
  - `IssueConnectionsPage` became four page queries, one per connection.
  - `Issues(ids:)` batches 25 issues per call for the sweep.
- **Rate limits.** `GitHub::with_max_wait` caps every wait. Tests use it, because tokio's paused
  clock trips reqwest's timeout while it waits on wiremock, so the rate-limit tests count
  requests instead of measuring time.
- **Board order.**
  - Keys compare bytewise, so `max(position)` uses `COLLATE "C"`. Plan 04's board queries need
    the same collation; the `objects_item_status` index uses the database default.
  - The incremental pass applies the order it pages anyway, instead of queuing an `order`
    target.
  - New items go last with `between(last, None)`.
- **Extra indexes:** issues by label (GIN) and by milestone, for the label and milestone
  signals; repos by former name; workspaces by Project id.
- **Mapping.**
  - Status categories are guessed from the name after dropping emoji and punctuation, by exact
    match (so "Ready for review" is Started).
  - An author carries no display name, so writing one keeps a stored name.
  - The `ghost` login and authors without a node read as no author.
- **GC holds every candidate object in memory** for the daily sweep. That's fine for tens of
  thousands of objects, and can move to SQL if it ever matters. Users referenced by members are
  kept.
- **Not built yet:**
  - The polling-mode timer is the scheduler's tick: `min(interval, 60 s)`.
  - `sync_state` is not cleaned up when a workspace is deleted (plan 04).
  - The sweep doesn't refetch repos on its own. Renames arrive through issue refetches, which
    carry the repository.
- **The live suite** is `crates/circular-github/tests/live.rs`. Gap-fill 7 is still
  unverified: `live_position_order_matches_board` prints the `POSITION` order, and it asserts
  only when `CIRCULAR_LIVE_BOARD_ORDER` gives the expected issue numbers.
