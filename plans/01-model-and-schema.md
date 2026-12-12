# Plan 01: Model, metadata block and schema

Builds on [`00-overview.md`](00-overview.md), which wins on conflict. This plan applies D1–D64.

It delivers:
- **Workspace and tooling:** the cargo workspace, nix dev shell, justfile and toolchain, copied
  from metor-ci.
- **`circular-types`:** IDs, the object model for every kind (D58, D59), the TOML metadata block
  and its codec (D27, D38, D40, D60, D61, D64), and the `CIR-NNNN` registry (D62). Builds for
  wasm.
- **`circular-server/src/db`:** the Postgres schema (D53, D56, D57) and the field-level event log
  (D44, D63), with smoke tests.

Later plans fill in the specs of the kinds this plan only reserves: sessions and user tokens in
plan 03, write jobs in 05, views in 07 and 08, charts in 10. Sync (plan 02) is the only writer of
mirror objects.

## 1. Workspace and tooling

Copied from metor-ci and renamed:

- `Cargo.toml`: resolver 3, edition 2024, rust-version 1.98, the same clippy lint, and the
  workspace dependencies plan 01 needs (serde, serde_json, chrono, thiserror, miette, tracing,
  tokio, sqlx, sea-orm, sea-orm-migration, proptest), plus `toml = "0.9"` for the codec.
- `rust-toolchain.toml`: 1.98.0, with the wasm32 target.
- `flake.nix`: metor-ci's flake with Postgres 17 **and pgvector**
  (`postgresql_17.withPackages (p: [ p.pgvector ])`), so plan 06 needs no tooling change. No
  MinIO.
- `justfile`: `db-up` and `db-down` (port **54339** and `.dev/pg`, so Circular can run next to
  metor-ci's 54329), `test`, `check` (clippy plus a wasm32 check of `circular-types`) and
  `gen-errors`.
- `.config/nextest.toml`: metor-ci's limit of 4 concurrent DB tests.
- `rustfmt.toml` and `CLAUDE.md`, the latter adapted from metor-ci's working rules, layout and
  code style.

The crates created here are `circular-types` and `circular-server` (only `db` and the
`circular-migrate` binary). Each later plan creates its own crates (D50).

## 2. IDs

```rust
/// A GitHub GraphQL node ID, such as `I_kwDOAbc123`. Opaque; never parsed beyond non-emptiness.
pub struct NodeId(String);

/// A Circular-owned object ID: a kind prefix and a ULID, such as `ws_01JF…`.
pub struct LocalId(String);
```

Typed wrappers carry the kind through the API without runtime checks:

| Mirror kinds (`NodeId`, D54) | Circular kinds (`LocalId`) |
|---|---|
| `IssueId`, `ProjectItemId`, `CommentId`, `RepoId`, `UserId`, `LabelId`, `MilestoneId` | `WorkspaceId` (`ws_`), `MemberId` (`mem_`), `ViewId` (`view_`), `ChartId` (`chart_`), `SessionId` (`ses_`), `UserTokenId` (`tok_`), `WriteJobId` (`wj_`) |

All IDs are `#[serde(transparent)]` strings. Node IDs are globally unique across GitHub types, and
local IDs carry a prefix, so every ID is unique in the `objects` table without the type.

**Gap-fill:** Circular kinds get ULIDs rather than metor-ci's identity bigints. D54 makes the key
column `text`, and ULIDs keep one key type. They sort by creation time, which views and charts
use as a default order.

## 3. Objects

### 3.1 Envelope

The envelope is metor-ci's, with a string ID and an optional workspace:

```rust
pub enum ObjectType {
    // Mirror (D58)
    Issue, ProjectItem, Comment, Repo, User, Label, Milestone,
    // Circular (D59)
    Workspace, Member, View, Chart, Session, UserToken, WriteJob,
}

pub trait Spec: Serialize + DeserializeOwned + Clone + PartialEq + Debug + Send + Sync + 'static {
    const TYPE: ObjectType;
    type Id: …;
    type Derived: …;            // computed on read, never stored, as in metor-ci
    /// The workspace this object belongs to; `None` for shared mirror objects.
    fn workspace(&self) -> Option<&WorkspaceId>;
    fn derive(&self, ctx: &DeriveCtx) -> Self::Derived;
}

pub struct Object<T: Spec> {
    pub id: T::Id,
    pub version: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)] pub derived: T::Derived,
    #[serde(flatten)] pub spec: T,
}
```

`name` is dropped from metor-ci's envelope: mirror objects have no Circular-chosen name, and
kinds that have one (workspace, view, chart) keep it in their spec.

**Workspace-scoped kinds:** `ProjectItem`, `Member`, `View`, `Chart`, `WriteJob`.
**Shared kinds:** `Issue`, `Comment`, `Repo`, `User`, `Label`, `Milestone`, `Workspace`,
`Session`, `UserToken`. Which shared objects a workspace's members can see (the issues its items
point to, their comments, their repos …) is plan 04's watch-scope problem. This plan only
provides the indexes it needs.

**Private kinds:** `Session` and `UserToken` hold secrets. They are versioned like everything
else, but their `events` rows store no payload (§5.2), and plan 04 never serves them.

### 3.2 Mirror specs

```rust
pub struct Repo {
    pub owner: String, pub name: String,
    /// Names this repo was known by, newest first, from `repository.renamed` (D60).
    pub former_names: Vec<String>,
    pub private: bool, pub archived: bool,
}

pub struct User { pub login: String, pub name: Option<String>, pub avatar_url: String, pub bot: bool }

pub struct Label { pub repo: RepoId, pub name: String, pub color: String, pub description: Option<String> }

pub struct Milestone { pub repo: RepoId, pub number: u64, pub title: String, pub due_on: Option<NaiveDate>, pub open: bool }

pub struct Issue {
    pub repo: RepoId,
    pub number: u64,
    /// References this issue had before a transfer, for healing TOML references (D60).
    pub former_refs: Vec<IssueRef>,
    pub title: String,
    /// The body without the metadata block (§4.3). Byte-exact elsewhere.
    pub prose: String,
    pub meta: MetaState,
    pub state: IssueState,
    pub author: Option<UserId>,
    pub assignees: Vec<UserId>,
    pub labels: Vec<LabelId>,
    pub milestone: Option<MilestoneId>,
    pub issue_type: Option<String>,
    /// Native sub-issue parent (D8).
    pub parent: Option<IssueId>,
    /// Native sub-issues, in GitHub's order.
    pub sub_issues: Vec<IssueId>,
    /// Native "blocked by" dependencies: finish-to-start, no lag (D18).
    pub blocked_by: Vec<IssueId>,
    pub comment_count: u32,
    pub github_created_at: DateTime<Utc>,
    pub github_updated_at: DateTime<Utc>,
    pub closed_at: Option<DateTime<Utc>>,
}

pub enum IssueState { Open, Closed { reason: CloseReason } }
pub enum CloseReason { Completed, NotPlanned, Duplicate }

pub struct Comment {
    pub issue: IssueId, pub author: Option<UserId>, pub body: String,
    pub github_created_at: DateTime<Utc>, pub github_updated_at: DateTime<Utc>,
}

pub struct ProjectItem {
    pub workspace: WorkspaceId,
    pub issue: IssueId,
    /// Values for the fields Circular maps (D30), resolved by sync through the workspace's mapping.
    pub status: Option<StatusOptionId>,
    pub priority: Option<Priority>,
    pub estimate: Option<f64>,
    pub start: Option<NaiveDate>,
    pub target: Option<NaiveDate>,
    pub cycle: Option<IterationId>,
    /// The board order key (D11), see §3.4.
    pub position: String,
    /// Every field value as GitHub reports it, mapped or not, by field ID.
    pub fields: BTreeMap<FieldId, FieldValue>,
    pub archived: bool,
}

pub enum Priority { Urgent, High, Medium, Low }   // None = No priority (D36)
```

**Gap-fill: mapped values are stored typed, alongside the raw `fields`.** Filters and sorts on
status, priority and dates become plain expression indexes. When an admin changes the mapping,
a write job (plan 05) recomputes the typed values from `fields`. Deriving them on every read
was rejected because SQL filters can't see `derived`.

**`Issue` stores no repo name or URL.** Both come from the `Repo` object, so a rename changes one
row.

### 3.3 Circular specs owned by this plan

```rust
pub struct Workspace {
    pub name: String,
    pub project: ProjectRef,               // node ID, owner login, owner kind, number, title
    pub installation_id: Option<u64>,      // None for user Projects (D31, D41)
    pub mapping: FieldMapping,             // D30: field IDs per role, and Priority ↔ option ID
    pub statuses: Vec<StatusOption>,       // id, name, color, category (D7)
    pub default_done: StatusOptionId,
    pub iterations: Vec<Iteration>,        // id, title, start, duration_days (cycles)
    pub estimate_scale: EstimateScale,     // D37
    pub auto_add_repos: Vec<RepoId>,       // D6
}

pub enum StatusCategory { Backlog, Unstarted, Started, Done, Canceled }

pub struct Member { pub workspace: WorkspaceId, pub user: UserId, pub role: Role }
pub enum Role { Admin, Member }
```

The Project's definition (field options and iterations) lives in `Workspace`, refreshed by sync
from `projects_v2` webhooks or polling. D58 didn't make it a separate kind, and only the
workspace that owns a Project needs it.

**Estimate scales** (the overview's open question 1, proposed here):

| Scale | Values |
|---|---|
| Exponential | 0, 1, 2, 4, 8, 16 |
| Fibonacci | 0, 1, 2, 3, 5, 8 |
| Linear | 0, 1, 2, 3, 4, 5 |
| T-shirt | XS = 1, S = 2, M = 3, L = 5, XL = 8 (stored as the number) |

A value read from GitHub that isn't on the scale is kept, shown as-is and flagged. It's never
rounded.

`View`, `Chart`, `Session`, `UserToken` and `WriteJob` are declared as unit-like placeholder
structs, so the `ObjectType` enum and the DB type are complete from the first migration. Their
plans replace them.

### 3.4 Board position

GitHub's ordering API is relative (`updateProjectV2ItemPosition(afterId)`), and whether reads
expose the order is still to be verified (overview open question 2). Circular keeps its own
**fractional index** string (`position`), the same scheme Linear and Figma use: sync assigns keys
in the order GitHub returns, and a local move takes a key between its neighbours. Only the
moved item is rewritten. Plan 02 confirms how sync learns the order.

## 4. The metadata block

### 4.1 Schema (D38)

```toml
version = 1

[[predecessors]]
issue = "metor-io/ci#42"
kind = "ss"          # fs | ss | ff | sf
lag_days = 2         # may be negative (lead)
```

```rust
pub struct Meta { pub predecessors: Vec<Predecessor> }
pub struct Predecessor { pub issue: IssueRef, pub kind: LinkKind, pub lag_days: i32 }
pub enum LinkKind { Fs, Ss, Ff, Sf }
pub struct IssueRef { pub owner: String, pub repo: String, pub number: u64 }   // "owner/repo#N"

pub enum MetaState {
    /// No block in the body (D61).
    Absent,
    Valid(Meta),
    /// Kept untouched and shown with its error (D40).
    Invalid { raw: String, error: MetaError },
    /// A `version` this build doesn't know. Treated like `Invalid`: read-only.
    Unsupported { raw: String, version: i64 },
}
```

**Validation** (each a `CIR-1xxx` code):
- `version` is required.
- Unknown keys are rejected (`deny_unknown_fields`). A typo becomes a visible warning rather than
  silently lost data. A newer schema bumps `version`.
- `issue` matches `owner/repo#N`, with GitHub's own name rules.
- No predecessor appears twice with the same `(issue, kind)`, and an issue can't be its own
  predecessor.
- An **FS entry with `lag_days = 0` is invalid**, because it belongs in the native link (D18).

### 4.2 Normalization (gap-fill)

An FS link with a lag is a native link plus a TOML entry (D18). Without the native link the
entry is still honored, as FS with that lag. Sync flags it, and plan 05's write path creates the
native link on the next save. Each predecessor is resolved through `IssueRef` and the cache,
including `Repo::former_names` and `Issue::former_refs` (D60). A reference that resolves to
nothing is kept and shown as an unresolved stub.

### 4.3 Codec

```rust
impl MetaBlock {
    /// Splits a GitHub body into prose and block state.
    pub fn split(body: &str) -> (String, MetaState);
    /// Rebuilds a body from prose and metadata; `None` or an empty `Meta` writes no block (D61).
    pub fn join(prose: &str, meta: Option<&Meta>) -> Result<String, MetaError>;
}
```

- **Recognition.** A block is a line that is exactly `<!-- circular` (trailing whitespace
  allowed), followed by the TOML, up to the first line that is exactly `-->`. CRLF bodies are
  handled. Anything else that looks like a comment is prose.
- **Location.** `join` always writes the block at the end, as `\n\n<!-- circular\n…-->\n`.
  `split` accepts a block anywhere, in case it was moved by hand. The prose is the body with the
  block's lines and the blank lines Circular added around it removed. Everything else is
  byte-exact.
- **More than one block** is `Invalid`, with the raw text of all of them.
- **Encoding** uses the `toml` crate's serializer with a fixed key order, so the same `Meta`
  always produces the same bytes. A body edit that only reorders keys never happens.
- **D64:** `join` fails with `MetaTerminatorInBlock` if the encoded TOML contains `-->`. Nothing
  in v1 can produce it, but the check stays so a future field can't break the block silently.
- **Round trips.** For any prose and `Meta`, `split(join(p, m)) == (p, Valid(m))`.
  `join(split(b))` reproduces `b` up to the block's whitespace when `b`'s block is valid.

## 5. Postgres schema

### 5.1 Migration `m20261212_000001_init`

The migration is raw SQL through `execute_unprepared`, as in metor-ci.

```sql
CREATE SEQUENCE circular_version_seq AS bigint CACHE 1;   -- metor-ci's horizon invariant (D56)
CREATE TYPE object_type AS ENUM ('issue','project_item','comment','repo','user','label','milestone',
  'workspace','member','view','chart','session','user_token','write_job');

CREATE TABLE objects (
  id         text PRIMARY KEY,                 -- node ID or local ID (D54)
  type       object_type NOT NULL,
  workspace  text,                             -- set for workspace-scoped kinds only
  version    bigint NOT NULL,                  -- no default: only Tx assigns it
  payload    jsonb NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CHECK ((workspace IS NOT NULL) = (type IN ('project_item','member','view','chart','write_job')))
);
CREATE INDEX objects_type_version ON objects (type, version);
CREATE INDEX objects_workspace    ON objects (workspace, type) WHERE workspace IS NOT NULL;

-- issue lookups: by repo and number (references, webhooks), by parent (sub-issue trees)
CREATE UNIQUE INDEX objects_issue_ref ON objects ((payload->>'repo'), ((payload->>'number')::bigint)) WHERE type = 'issue';
CREATE INDEX objects_issue_parent     ON objects ((payload->>'parent')) WHERE type = 'issue';
CREATE INDEX objects_issue_blocked_by ON objects USING gin ((payload->'blocked_by') jsonb_path_ops) WHERE type = 'issue';
-- project items: by issue (which workspaces hold an issue), board order, mapped fields
CREATE UNIQUE INDEX objects_item_issue ON objects (workspace, (payload->>'issue')) WHERE type = 'project_item';
CREATE INDEX objects_item_status       ON objects (workspace, (payload->>'status'), (payload->>'position')) WHERE type = 'project_item';
CREATE INDEX objects_item_dates        ON objects (workspace, (payload->>'start'), (payload->>'target')) WHERE type = 'project_item';
-- the rest
CREATE INDEX objects_comment_issue     ON objects ((payload->>'issue'), created_at) WHERE type = 'comment';
CREATE UNIQUE INDEX objects_repo_name  ON objects (lower(payload->>'owner'), lower(payload->>'name')) WHERE type = 'repo';
CREATE UNIQUE INDEX objects_member     ON objects (workspace, (payload->>'user')) WHERE type = 'member';

CREATE TABLE events (                          -- the object-level watch feed, as in metor-ci
  seq         bigint PRIMARY KEY,              -- = the object's new version
  xid         xid8 NOT NULL DEFAULT pg_current_xact_id(),
  object_type object_type NOT NULL,
  object_id   text NOT NULL,
  workspace   text,
  op          text NOT NULL CHECK (op IN ('create','update','delete')),
  payload     jsonb,                           -- NULL on delete, and always for private kinds
  created_at  timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX events_object     ON events (object_id, seq);
CREATE INDEX events_created_at ON events (created_at);
CREATE TABLE event_watermark (id boolean PRIMARY KEY DEFAULT true CHECK (id), pruned_through bigint NOT NULL DEFAULT 0);
INSERT INTO event_watermark DEFAULT VALUES;

CREATE TABLE field_events (                    -- D44, D63: kept forever
  id          bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  seq         bigint NOT NULL,                 -- the object version this change produced
  object_type object_type NOT NULL,
  object_id   text NOT NULL,
  workspace   text,                            -- set for project_item changes
  field       text NOT NULL,                   -- 'status', 'priority', 'start', 'state', 'assignees', …
  old         jsonb,
  new         jsonb,
  actor       text,                            -- user node ID, when GitHub or Circular reports one
  source      text NOT NULL CHECK (source IN ('webhook','poll','circular','reconcile')),
  observed_at timestamptz NOT NULL DEFAULT now(),
  github_at   timestamptz                      -- when GitHub says it happened, if it says
);
CREATE INDEX field_events_object    ON field_events (object_id, id);
CREATE INDEX field_events_workspace ON field_events (workspace, field, observed_at) WHERE workspace IS NOT NULL;
```

**Indexes on `payload->>'x'` compare text.** Dates are ISO strings, so their text order is the
date order. `position` is a fractional-index string, built to sort as text.

**No foreign keys between objects.** A project item can arrive before its issue during sync. The
references are node IDs that plan 02 reconciles.

### 5.2 Writes: `Tx`, copied from metor-ci

`Tx` (plan 04 owns the full version) is the only caller of `nextval` and the only writer of
`objects`, `events` and `field_events`. The rules are metor-ci's: take the xid before the first
`nextval`, `pg_notify` the max seq at commit, CAS on the expected version. Two additions:

- **Private kinds** (`session`, `user_token`) insert their `events` row with `payload = NULL`.
  Plan 04's hub drops them.
- **Field diffs.** `Tx::update` takes a `Source` and an optional actor. It diffs the old and new
  payloads by the kind's **logged field list** and inserts one `field_events` row per changed
  field, all with the write's seq.

**Logged fields** (gap-fill: D44 named Project fields and status, so these are the trackable
attributes of the two planning kinds):

| Kind | Fields |
|---|---|
| `project_item` | `status`, `priority`, `estimate`, `start`, `target`, `cycle`, `archived` |
| `issue` | `state`, `title`, `assignees`, `labels`, `milestone`, `parent`, `blocked_by`, `meta` (the predecessors only, as JSON; `Invalid` is logged as `null`) |

The body text and comments are not logged. A `body` row with `old` and `new` NULL marks that the
prose changed.

### 5.3 Entities

The entities are classic `DeriveEntityModel` for `objects`, `events`, `event_watermark` and
`field_events`. `DbObjectType` is a `DeriveActiveEnum`. `convert.rs` copies metor-ci's
`to_object` and `event_from_row` and adds `field_event_from_row`.

## 6. Error codes (D62)

The registry is copied from metor-ci (`codes!`, `coded_diagnostic!`, `codes.lock`, generated
`docs/errors.md`), with the prefix `CIR-`.

| Range | Area |
|---|---|
| 1xxx | validation (metadata block, IDs, specs) |
| 2xxx | auth |
| 3xxx | server and API (including DB) |
| 4xxx | GitHub and sync (metor-ci's runner range, which Circular doesn't need) |
| 50xx | client |
| 51xx–52xx | CLI and config |

Codes allocated by this plan:

| Code | Name |
|---|---|
| CIR-1001 | `meta_toml_syntax` |
| CIR-1002 | `meta_version_missing` |
| CIR-1003 | `meta_version_unsupported` |
| CIR-1004 | `meta_unknown_key` |
| CIR-1005 | `meta_bad_issue_ref` |
| CIR-1006 | `meta_duplicate_predecessor` |
| CIR-1007 | `meta_self_predecessor` |
| CIR-1008 | `meta_fs_without_lag` |
| CIR-1009 | `meta_multiple_blocks` |
| CIR-1010 | `meta_terminator_in_block` |
| CIR-1011 | `bad_local_id` |
| CIR-1012 | `empty_node_id` |
| CIR-3001 | `db_wrong_object_type` |
| CIR-3002 | `db_corrupt_payload` |
| CIR-3003 | `db_bad_event_op` |
| CIR-3004 | `db_version_conflict` |

## 7. Tests

**Unit tests (`circular-types`):**

| Module | Cases |
|---|---|
| ids | local ID prefix per kind, a ULID round trip, rejecting a wrong prefix |
| wire | golden JSON fixtures for every implemented spec and the envelope; `derived` ignored on input; spec fields don't collide with envelope names |
| meta (validation) | one case per §4.1 rule; unknown key; negative lag; FS with zero lag |
| meta (codec) | block at the end, in the middle and at the start; CRLF; two blocks; unterminated block; `--> ` inside a TOML string made by hand → `Invalid`; empty `Meta` writes nothing; removing the last predecessor removes the block; deterministic bytes |
| meta (proptest) | `split(join(p, m)) == (p, Valid(m))` for arbitrary prose (including prose with HTML comments and `<!-- circular` mid-line) and arbitrary valid `Meta` |
| codes | `codes.lock` is append-only; names are unique |

**DB tests (`circular-server`, `#[sqlx::test]`):**
- the migration runs up and down
- the workspace CHECK rejects a scoped kind without a workspace, and the reverse
- the unique indexes hold: issue ref, item per workspace and issue, member, repo name ignoring
  case
- inserting into `objects` without a version fails
- a private-kind event stores no payload
- a field diff writes one row per changed logged field, none for unlogged fields, and none for a
  no-op update

## 8. Implementation steps

Each step ends with `just check` and `just test` passing.

1. Workspace, flake (with pgvector), justfile, toolchain, CLAUDE.md, an empty `circular-types`.
2. IDs, the codes registry and the error plumbing.
3. The envelope and every spec in §3, with placeholders, and wire fixtures.
4. The metadata block: schema, validation, codec, proptests.
5. `circular-server/src/db`: migration, entities, conversion, the minimal `Tx` (§5.2) needed to
   test field diffs, and DB tests.

## 9. Acceptance criteria

- `nix develop -c just check` passes, including the wasm32 check of `circular-types`.
- `just db-up && just test` passes.
- The codec round-trip proptest runs at least 10,000 cases cleanly.
- `docs/errors.md` lists every code in §6.

## Gap-fills (flag any you disagree with)

1. **ULIDs with kind prefixes** for Circular-owned IDs (§2).
2. **The envelope drops `name`**. Kinds that have a name keep it in their spec (§3.1).
3. **`Session` and `UserToken` are private kinds**: versioned, but their events carry no payload
   and they're never served (§3.1, §5.2).
4. **Mapped field values stored typed** next to the raw `fields`, recomputed by a write job when
   the mapping changes (§3.2).
5. **The Project definition lives in `Workspace`**, not in its own kind (§3.3).
6. **Estimate scale values** (§3.3).
7. **A fractional-index `position`** owned by Circular, pending the API check (§3.4).
8. **Unknown TOML keys are invalid** rather than preserved (§4.1).
9. **An FS entry with zero lag is invalid**, and FS-with-lag without a native link is honored and
   repaired on the next save (§4.1, §4.2).
10. **The block is written at the end but recognized anywhere** (§4.3).
11. **The logged field list** (§5.2).
12. **Port 54339** for the dev DB, so Circular runs next to metor-ci (§1).
13. **No foreign keys between objects** (§5.1).

## Implementation notes


Built as planned. `just check` and `just test` pass: 73 tests, including the 10,000-case codec
round trip. Where the build deviates from the sections above:

1. **No SeaORM entities.** As in metor-ci's current code, rows are sqlx `FromRow` structs
   (`ObjectRow`, `EventRow`, `FieldEventRow` in `db/convert.rs`). SeaORM is used only for
   migrations.
2. **One option id type.** Status options use `OptionId`, like every single-select option. There
   is no separate `StatusOptionId`.
3. **Setup-time optionals.** `FieldMapping::status` and `Workspace::default_done` are `Option`,
   because a workspace exists before setup maps its fields and categorizes its statuses. Plan 02
   or 03 decides when a workspace counts as ready.
4. **`MetaError` is tagged `reason`, not `kind`**, because `DuplicatePredecessor` has a `kind`
   field.
5. **Codes differ from §6:**
   - added `CIR-1013 meta_unterminated_block`: an unclosed `<!-- circular` hides the rest of
     the body on GitHub, so it gets its own message
   - `CIR-3004` is `version_conflict`, not `db_version_conflict`
   - added `3005 not_found`, `3006 unavailable`, `3007 migration_failed`, `3008 database`, which
     `Tx` and `ServerError` need
   - added `5010 client_unknown_code`, which `Code::Unknown` borrows its help text from
6. **The self-link check needs the issue's own reference.** `MetaState::split` takes
   `own: Option<&IssueRef>`; sync passes it. `join` can't know it, so the write path (plan 05)
   calls `Meta::validate(Some(own))` first.
7. **`join` refuses prose that contains a block-start line** (`meta_multiple_blocks`). Such
   prose would split back as two blocks.
8. **Invalid blocks move to the end on save.** An invalid or unsupported block is put back byte
   for byte, but always at the end, wherever it was. Its contents are untouched (D40).
9. **`lag_days` may be omitted** and then reads as 0, but it is always written.
10. **Separator stripping.** When the block ends the body, `split` removes the `\n\n` that `join`
    writes, or else up to two line endings (`\r\n` or `\n`), so CRLF bodies from GitHub's
    editor work.
11. **Field-log edge cases** (`circular_types::history`):
    - a create logs every set field, with `old` null
    - a delete logs every set field as cleared
    - empty arrays and an empty valid `meta` count as null, so an absent block and an empty one
      don't log a change
    - a no-op update bumps the version but logs nothing
12. **Schema CHECKs enforce two invariants:** `events.payload` is null for deletes and for
    private kinds. `Event::<Session>::try_from` refuses to read one.
13. **`Tx` is minimal:** `lock` (with the version CAS), `insert`, `update`, `delete`, `commit` and
    `with_retry`. There is no `lock_many` and no debug lock-order check yet; plan 04 adds what the
    API needs.
14. **`toml` 1.x** is the codec's crate, with `default-features = false` plus `parse`, `serde`,
    `display` and `std`. `ulid` has no default features in `circular-types`, which never
    generates ids; the server enables `std`.

For plan 02: `objects_issue_ref` is unique on (repo, number). When an issue is transferred, the
old row's reference must change before another issue can take it, and the new one sync writes
must not collide with a stale row.
