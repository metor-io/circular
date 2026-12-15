# Plan 04: API server, watch stream and typed client

Plan 04 turns the database, sync and auth from plans 01–03 into a running server that clients
can use:

- an axum HTTP server, and the `circular` binary to run it
- the workspace snapshot and its live event stream (D80, D84, D85)
- per-issue reads: bodies and comments
- workspace setup for server admins (D83): connect a Project, map its fields, statuses, teams
  and invites
- the sign-in routes over plan 03's `Auth`
- `circular-client`: a typed client that builds natively and for wasm, plus the pure replica
  reducer the GUI will use

Writes to GitHub (issue edits, comments, positions, creating fields) belong to plan 05. Search
belongs to plan 06.

## 1. Overview

```text
 client                                   server
 ──────                                   ──────
 GET  /api/v1/workspaces/{ws}/snapshot ─▶ NDJSON: header {version}, then objects by kind
 WS   /api/v1/workspaces/{ws}/watch?since=<version>
      ◀─ caught_up, event, heartbeat, resync_required, error
      ─▶ open {issue} / close {issue}           (bodies and comments for open issues)
 GET  /api/v1/workspaces/{ws}/issues/{id}     ─▶ the full issue, body included
 GET  /api/v1/workspaces/{ws}/issues/{id}/comments
```

- **The replica.** The snapshot holds every object a workspace view needs except issue bodies
  and comments. The stream keeps it current. Bodies and comments are fetched when an issue is
  opened, and the client asks its stream to carry their changes while it stays open (§5.4).
- **Copied from metor-ci (D32):**
  - the `LISTEN` listener and the xid horizon (its D25, D52, D61), which `Tx` already
    supports, since it assigns the xid before `nextval`
  - the WebSocket plumbing and subprotocol bearer auth (its D67)
  - the wasm-capable client with a transport chosen by cfg (its D68)
  - the `ApiError` wire form
  - frame names and close codes

## 2. Binary and configuration

A new `circular` binary crate (D50) gets three subcommands: `serve`, `migrate` and `auth init`.
The rest of the CLI comes in plan 12. `circular-migrate` folds into `circular migrate`.

```toml
# circular.toml
[server]
listen = "127.0.0.1:8080"
database_url = "postgres://…"            # or DATABASE_URL
event_retention_days = 7                 # D86
max_body_bytes = 1048576
max_bulk_issues = 200                    # the most issues one bulk edit may name

[server.github]   # plan 02 §2
[server.auth]     # plan 03 §2
```

`serve` does the following, in order:
1. runs migrations
2. builds `SyncEngine` and `Auth`, sharing one `GitHub` client
3. starts the sync workers and the watch hub
4. serves HTTP

A shutdown signal stops accepting connections, closes watch sockets with 1001, and waits for
sync workers to finish. `Config` lives in `circular-server` (`ServerConfig`, with
`deny_unknown_fields`), so tests build it without a file.

## 3. Wire types (`circular-types::api`)

Everything here is JSON (D82), pinned in `tests/wire.rs`. The module builds for wasm.

- **`ApiError { code: "CIR-NNNN", name, message, details }`**, copied from metor-ci. Every
  non-2xx response carries one. Its HTTP status comes from the code's registered status.
- **`IssueHead`**: an `Issue` without `prose`, plus `body_version`. Snapshot and stream lines use
  it; `GET …/issues/{id}` returns the full `Object<Issue>`. `meta` (the parsed predecessors)
  stays in the head, because the Gantt and the board need it without bodies.
- **`SnapshotLine`**: one NDJSON line, tagged by `kind`:
  - `header {version, workspace, kinds}`
  - one line per object: `workspace`, `member`, `project_item`, `issue` (as `IssueHead`), `repo`,
    `user`, `label`, `milestone`
  - `end {count}`

  A response missing `end` is truncated, and the client discards it.
- **`WatchFrame`**, copied from metor-ci:
  - `caught_up {seq}`
  - `event {event}`
  - `heartbeat {seq}`
  - `resync_required {oldest_seq}`, followed by close code 4410
  - `error {error}`, fatal

  `event` carries an `AnyEvent`: an `Event<T>` for any replica kind, tagged by `type`. Issue
  events carry `IssueHead` unless the issue is open on that stream (§5.4), in which case they
  carry the full issue.
- **`ClientFrame`**: `open {issue}` and `close {issue}`.
- **Request bodies:** `CreateWorkspace`, `UpdateWorkspace`, `SetTeams`, `Invite`, as listed in
  §6.
- **Response bodies:**
  - `Me {user, login, server_admin, workspaces: [{id, name, role}]}`
  - `SessionInfo`, which is a `Session` minus nothing private, plus `current: bool`
  - `ProjectCandidate`, used for setup

## 4. Routes

| Method and path | Who | What |
|---|---|---|
| `GET /auth/github/login?return_to&challenge` | anyone | 302 to GitHub (`Auth::begin`) |
| `GET /auth/github/callback?state&code\|error` | anyone | 302 to `return_to` (`Auth::callback`); an expired state is a plain error page |
| `POST /auth/exchange {code, verifier}` | anyone | `{token}` |
| `POST /github/webhook` | GitHub | `SyncEngine::receive` |
| `GET /healthz` | anyone | database, sync lag and hub horizon status (metor-ci's D50) |
| `GET /api/v1/me` | signed in | `Me` |
| `GET /api/v1/me/sessions`, `DELETE /api/v1/me/sessions/{id}`, `POST /api/v1/me/sign-out` | self | list and end sessions |
| `GET /api/v1/workspaces/{ws}` | member | the workspace object |
| `GET /api/v1/workspaces/{ws}/snapshot` | member | NDJSON (§5.1) |
| `GET /api/v1/workspaces/{ws}/watch?since` | member | WebSocket (§5.2) |
| `GET /api/v1/workspaces/{ws}/issues/{id}` | member | full issue; 404 unless it has an item in `ws` |
| `GET /api/v1/workspaces/{ws}/issues/{id}/comments` | member | comments, oldest first |
| `GET /api/v1/workspaces/{ws}/issues/{id}/history` | member | field events for the issue and its item, newest first, paged |
| `POST /api/v1/setup/projects` `{owner, number}` | server admin | `ProjectCandidate` (§6) |
| `POST /api/v1/workspaces` `CreateWorkspace` | server admin | creates the workspace and bootstraps sync; 201 |
| `PATCH /api/v1/workspaces/{ws}` `UpdateWorkspace` | admin | name, mapping, statuses, default done, estimate scale, auto-add repos |
| `PUT /api/v1/workspaces/{ws}/teams` `SetTeams` | server admin | `Auth::set_teams` |
| `POST /api/v1/workspaces/{ws}/invites` `Invite`, `DELETE …/invites/{user}` | admin | `Auth::invite` and `uninvite` |
| `DELETE /api/v1/workspaces/{ws}` | server admin | deletes the workspace and its scoped objects; shared objects are left to plan 02's garbage collection |

**Authentication and authorization:**
- Every `/api/v1` route takes `Authorization: Bearer`. WebSockets may instead send
  `Sec-WebSocket-Protocol: circular.v1, bearer.<token>`; the server echoes `circular.v1`.
- An extractor runs `Auth::authenticate`. Each handler then calls `Auth::authorize` with the
  operation and resource in the table: `read`/`watch` for reads, `configure` for admin routes,
  and `Resource::Server` for server-admin routes.

**Other plumbing:**
- tower-http provides compression (zstd and gzip), request ids, tracing, body limits and
  sensitive-header redaction for `Authorization` and `Cookie`.
- CORS is off. The web GUI is served same-origin by plan 07.

## 5. Snapshot and watch

### 5.1 Snapshot

The replica of workspace `ws` is the following set of objects:
- the workspace and its members
- its Project items, including archived ones, flagged
- the issues those items hold
- every repo, user, label and milestone those issues, items and members reference
  (author, assignees, labels, milestone, repo, member users)

Its version is the hub's **safe horizon** `H`, read before the query starts. The objects
themselves are read in one `REPEATABLE READ` transaction, so they may include changes newer than
`H`. The stream resumes after `H`, so such changes can arrive twice. The client applies an event
only if its `seq` is greater than the stored object's version (§7), which makes the overlap
harmless.

The rows stream from a server-side cursor straight into the compressed response, grouped by kind
in the order above.

### 5.2 Watch stream

`GET …/watch?since=V` upgrades after authorizing `watch` on `ws`, and then:
- sends a backlog of events with `V < seq ≤ head` that belong to the replica (§5.3)
- sends `caught_up`, then live events
- sends a `heartbeat` every 15 s when idle; clients reconnect after 45 s of silence

**A resume older than the retained events:** if `V` is older than `event_watermark.pruned_through`,
the server sends `resync_required` and closes with 4410. The client reloads the snapshot.

**The hub, copied from metor-ci:**
- One `LISTEN circular_events` connection for the process.
- It advances the horizon and reads new events in seq order, up to the horizon.
- It fans events out to the streams in memory. Postgres sees one listener per process, not one
  per socket.

### 5.3 Routing events to workspaces

An event joins a stream's replica in one of three ways:
- **Scoped kinds** (`project_item`, `member`) match on the event's `workspace` column. So does
  the `workspace` object itself, by id.
- **Issues** are in a workspace while it has an item for them. The hub keeps a
  `project → issue` index per active workspace, built at stream start from the same query as the
  snapshot and kept current from item events. An item create or delete adds or removes its
  issue.
- **Shared kinds** (`repo`, `user`, `label`, `milestone`) are delivered to streams whose
  replica references them.

Each stream keeps the set of shared ids it has sent. When an issue, item or member event refers
to a shared id the stream hasn't seen, the hub loads that object and sends it first, as a
`create` at the object's current version (the **reference closure**). The client never holds
a reference it can't resolve.

**Leaving the replica:**
- When an item is deleted, its issue's event isn't sent; the client drops the issue with the
  item.
- Shared objects that are no longer referenced stay in the replica until the next snapshot. This
  is harmless, and it saves reference counting.

**Losing access:** a `member` event that removes the stream's own user, or lowers them to no
role, makes the hub re-authorize. If that fails, it sends `error` with CIR-2003 and closes. A
`delete` of the workspace sends `error` with `not_found`.

**Private kinds** (`session`, `user_token`) are never routed.

### 5.4 Open issues

A client sends `open {issue}` when it shows an issue's body (the peek or the full page), and
`close {issue}` when it stops. While an issue is open on a stream:
- issue events carry the full issue, body included
- comment events for that issue are delivered

A client can have up to 20 issues open per stream, which covers peeks plus history navigation.
On reconnect, it re-sends its open set before `caught_up` matters. The initial body and comments
come from the two GET routes.

### 5.5 Retention

The inbox worker's hourly prune (plans 02 and 03) also deletes `events` rows older than
`event_retention_days`, and advances `event_watermark.pruned_through` in the same transaction.

## 6. Workspace setup (D83)

1. **`POST /api/v1/setup/projects {owner, number}`** resolves an org Project with the
   installation for `owner`, which requires the App to be installed there. It returns a
   `ProjectCandidate`:
   - the Project's id, title and fields
   - suggested mappings (status: the field named Status; priority, estimate, start, target and
     cycle by name and data type, as plan 02's `map::guess_category` does for statuses)
   - suggested status categories
   - which roles have no candidate field, to be created in plan 05
2. **`POST /api/v1/workspaces {name, project, mapping, statuses, default_done, estimate_scale,
   auto_add_repos}`** does the following:
   - checks the mapping against the Project's fields: types and that the ids exist
   - stores the workspace
   - runs `SyncEngine::bootstrap` in the background
   - returns 201 at once

   The creator isn't made a member. Server admins act as admin of every workspace (plan 03
   gap-fill 9). Bootstrap progress shows as the replica filling in, and `GET /healthz` reports
   per-workspace sync state.
3. **`PATCH`** accepts the same fields as create, except `project`. Changing the mapping queues
   a full sweep so the items' field values are re-read.

The installation id is looked up with `GET /orgs/{owner}/installation` using the App JWT. That's
a new `GitHub::installation_for_org` method. The fake grows the matching route.

## 7. `circular-client`

The crate builds for wasm (D50). It has three parts.

**`Client`**
- Built with `Client::new(base_url)` and `with_token`.
- Typed methods for every route in §4.
- reqwest on both targets, as in metor-ci.
- Errors decode to `ApiError` with a typed `Code`; an unknown code is `client_unknown_code`.

**`Watch`**
- Connects, resumes from the last seen seq, and reconnects with backoff and jitter.
- Re-sends the open set after reconnecting.
- Surfaces `resync_required` as `WatchEvent::Resync`.
- The transport is chosen by cfg: tokio-tungstenite natively, the browser WebSocket on wasm
  (copied from metor-ci's `ws/`).

**`Replica`**
- A pure reducer the GUI wraps in a gpui entity (plan 07). `Replica::load(lines)` builds it from
  a snapshot; `apply(&WatchFrame)` keeps it current.
- It tracks the seq and drops events whose seq is at or below an object's stored version.
- It holds typed maps per kind, plus secondary indexes the views need:
  - items by status and position, ordered bytewise (D11)
  - issues by parent
  - issues by blocker
- It runs natively in tests and has no async.

## 8. Codes

| Code | Name | HTTP |
|---|---|---|
| CIR-1014 | `bad_request` | 400 |
| CIR-1015 | `mapping_invalid` | 422 |
| CIR-3009 | `resync_required` | 410 |
| CIR-3010 | `payload_too_large` | 413 |
| CIR-4011 | `app_not_installed` | 422 |
| CIR-4012 | `project_not_found` | 404 |
| CIR-5011 | `client_transport` | – |
| CIR-5012 | `client_decode` | – |

## 9. Tests

**Unit tests:**
- wire goldens for every type in §3
- `Replica`:
  - loading a snapshot
  - applying each event kind
  - dropping stale and duplicate events
  - the indexes
  - an item delete removing its issue
- frame (de)serialization
- the mapping validator
- the candidate guesser

**Server tests (`db_api_*`):** they run the real router on an ephemeral port against
`FakeGitHub`, driven by `circular-client`, so client and server are tested together.
- **Snapshot:** it holds exactly the replica set (§5.1). Another workspace's items and private
  kinds are absent. A shared issue appears in both workspaces' snapshots.
- **Watch:**
  - backlog then live
  - a resume after a snapshot gets no gaps, and duplicates are dropped by `Replica`
  - the reference closure sends a new label before the issue that uses it
  - an item delete
  - an event in another workspace isn't delivered
  - an open issue gets its body and comments; a closed one doesn't
- **Horizon:** a writer transaction held open with a lower seq delays later events until it
  commits, then they arrive in order (metor-ci's test).
- **Access:**
  - every route without a token is 401
  - a non-member is 403 on every workspace route
  - removing the member through a team webhook closes their stream with CIR-2003
  - only admins can PATCH; only server admins can create workspaces and set teams
- **Retention:** pruning past a client's seq gets `resync_required` and close code 4410.
- **Setup:** candidate, create, bootstrap. After a mapping change, item values are re-read.
- **Sign-in over HTTP:** login 302, callback 302 with a code, exchange, then `me` and sign-out.
- **Errors:** every error response is an `ApiError` whose status matches its code.

**Wasm:** `just check` adds `cargo check -p circular-client --target wasm32-unknown-unknown`.

## 10. Implementation steps

1. Wire types, codes, goldens.
2. The `ServerConfig`, the axum app skeleton, errors, and the auth extractor and routes.
3. The hub: listener, horizon, routing, reference closure, open issues; then retention.
4. The snapshot and the per-issue reads.
5. Workspace setup and admin routes.
6. `circular-client`: `Client`, `Watch`, `Replica`.
7. The `circular` binary.
8. Tests, then the docs.

## 11. Acceptance criteria

- `just check` and `just test` pass. `just check` includes the wasm build of `circular-client`.
- A client that loads a snapshot and then watches ends with exactly what a fresh snapshot would
  give, across sync activity, which the tests check by comparison.
- No route or frame ever carries a session, a user token or an unsealed secret.

## Gap-fills (flag any you disagree with)

1. **`IssueHead` in the replica, the full issue on open (§3, §5.4).** Bodies stay out of the
   snapshot, as D80 says, and the stream carries them only for open issues.
2. **Open issues ride the workspace socket**, using `open` and `close` frames, not a second
   socket per issue. The limit is 20 per stream.
3. **The snapshot is read at the hub's safe horizon,** and the overlap with the stream is
   removed by version comparison on the client (§5.1).
4. **The reference closure is on the server (§5.3).** Shared objects that are no longer
   referenced linger until the next snapshot.
5. **`circular-migrate` becomes `circular migrate`,** and the `circular` binary starts with
   `serve`, `migrate` and `auth init`.
6. **Workspace creation runs bootstrap in the background** and returns 201 at once. The creator
   isn't added as a member.
7. **Field history** (`…/issues/{id}/history`) is in plan 04, since it's a read over data plan 01
   already keeps.
8. **CORS is off**, because the web GUI is same-origin.
9. **Deleting a workspace** deletes its scoped objects in one `Tx`, and leaves shared objects to
   garbage collection.
10. **The installation for an org** comes from `GET /orgs/{owner}/installation` with the App
    JWT. It isn't typed in by the admin.

## Implementation notes

1. **Fill-ins are their own frame, and a stream tracks two sets.** §5.3 sent a missing shared
   object as a `create` event. That event would carry the object's current version as its `seq`,
   which could jump the client's resume cursor past events it hadn't seen. Fill-ins are
   `WatchFrame::Fill { object: SnapshotLine }` instead, and don't move the cursor. Each stream
   keeps `known` (seeded with the replica's reference closure at stream start, it routes updates
   to shared objects) and `sent` (empty at start, it decides fill-ins). Because `sent` starts
   empty, a resumed client gets each newly referenced object once even if its snapshot lacked it.
   Items and newly added issues are filled the same way, as heads.
2. **`IssueHead` has no `body_version`.** The head's own `version` covers it: an issue event bumps
   the version whether or not the body changed.
3. **Pruning runs in the server, not the inbox worker.** `AppState::run` starts an hourly task
   that calls `db::prune_events`, which deletes events past retention and advances
   `event_watermark` in one statement. The inbox worker belongs to sync, which shouldn't depend on
   API settings. Auth's own pruning stays in the inbox worker (plan 03).
4. **New codes:** 3011 `server_config` for config file errors, and 3012 `server_io` for bind and
   serve failures.
5. **Deleting the workspace or a session ends the stream.** A `session` delete matching the
   stream's own session closes it with `session_ended`. Workspace deletion closes it with
   `not_found`, unless the member deletes in the same transaction close it with `forbidden` first.
6. **Clients re-send their open set on the first frame of each connection**, not right after
   connecting, since a browser socket can't send before it opens. The server ignores opens for
   issues outside the replica and past `MAX_OPEN`.
7. **`GitHub` is `Clone`** with a shared token cache and rate budget, so `SyncEngine` and `Auth`
   share one budget (§2) without changing either constructor.
8. **Setup lives partly in `sync::setup`.** Finding a Project, building the candidate and
   checking a mapping reuse sync's private mapping helpers, so they're methods on `SyncEngine`
   and `FoundProject`. Routes are in `http::setup`. Creating a workspace runs `bootstrap` in the
   background; a mapping change runs `sweep_workspace`.
9. **The snapshot streams through a channel.** `replica::read` sends lines into an mpsc channel
   from a task that holds the REPEATABLE READ transaction, and the body counts lines on the way
   out to fill in `end.count`. Without `end`, the client discards the snapshot.
10. **`Auth::end_session`** was added for `DELETE /me/sessions/{id}`. It only ends the caller's
    own sessions.
11. **The API tests run one at a time** (`api` nextest group). The horizon is cluster-wide, so
    `db_api_horizon`'s deliberately open transaction would stall every other API test's hub.
    Other `db_` tests still run four at a time.
12. **Watch semantics in tests:** a watch starts at the hub's head, which can trail the newest
    commit by a horizon tick. Events in that gap arrive live after `caught_up`, not in the
    backlog, so tests wait for the event itself.
13. **Concurrent upserts of one mirrored object retry.** Two sync tasks inserting the same repo
    or user at once (bootstrap's sweep and a worker's refetch, say) used to fail the loser on
    `objects_pkey` (`23505`). `ServerError::is_retryable` now counts that violation, so
    `with_retry` runs the loser again and it updates the row the winner created. Other unique
    violations still fail, since a retry would hit them again. The API tests still wait for
    bootstrap before draining, to keep their event order predictable.
