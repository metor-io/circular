# Circular

Circular is a Linear-style front end for GitHub issues. GitHub stays the database: issues,
comments, sub-issues, dependencies and a GitHub Project (v2) hold everything that matters about
the work. Circular adds a fast, keyboard-first gpui interface on top: a list, a kanban board,
Gantt charts with real predecessor semantics, and hybrid full-text and semantic search.

If Circular's server disappeared tomorrow, no issue data would be lost. Only Circular-only state
would go with it: saved views, chart membership, field mappings and sessions.

The binding decisions are in [`plans/00-overview.md`](plans/00-overview.md) (D1…). Later plans
describe each piece.

## Primitives

### Workspace

A **workspace** is backed by exactly one GitHub **Project (v2)**, owned by an organization or a
user. An issue is "in Circular" when it's an item in that Project. Projects can hold issues from
many repositories, so a workspace is a single unified view across repos. The repository is a
filter facet, not a team boundary. Circular can add new issues from chosen repos to the Project
automatically.

### Issue

A GitHub issue. Its data comes from four places:

| Where | What |
| --- | --- |
| Issue itself | title, body (prose), assignees, labels, milestone, issue type, open/closed, comments |
| GitHub relations | sub-issues (parent/child) and native "blocked by" dependencies (finish-to-start links) |
| Project fields | status, priority, estimate, start date, target date, cycle (iteration), board order |
| TOML block in the body | only what neither of the above can type: SS/FF/SF links, lags, and similar |

Issues are shown as `repo#123` (`owner/repo#123` when the short form is ambiguous).

### Status

Status is the Project's single-select **Status** field. Each option belongs to a category,
mapped in the server DB: `backlog`, `unstarted`, `started`, `done` or `canceled`, as in Linear's
custom workflows. Categories drive open/closed. Moving to `done` closes the issue as completed,
moving to `canceled` closes it as not planned, and moving back reopens it. Closing an issue on
GitHub moves it to the workspace's default `done` option.

### The metadata block

Structured data GitHub can't hold lives in a TOML document inside an HTML comment at the end of
the issue body:

```markdown
The issue's prose, as written.

<!-- circular
version = 1

[[predecessors]]
issue = "metor-io/ci#42"
kind = "ss"        # fs | ss | ff | sf
lag_days = 2
-->
```

The block is invisible on GitHub. Circular hides it from its editor and rewrites it on save.
Finish-to-start links with no lag are native GitHub dependencies, not TOML entries (D18).

### Chart

A **chart** is a named Gantt plan in a workspace, stored in the server DB. Issues are added to
it explicitly, as in Linear. Bars span the issue's Start and Target Project fields in calendar
days. Predecessor links support FS, SS, FF and SF with a lag. Charts auto-schedule: moving or
extending a task pushes its successors workspace-wide, after a preview of every issue that will
change.

### Views

The list, the board and the charts are views over the workspace's issue cache. The board groups
columns by status and supports swimlanes, sub-issue progress, and inline quick-create. Card order
is the Project's native item position. Saved views live in the server DB.

## Architecture

```
 GitHub (issues, sub-issues, dependencies, Project v2)
     │ webhooks (GitHub App)          ▲ writes with the user's token
     ▼ + reconciliation / polling     │
 ┌──────────────── circular server (axum) ────────────────┐
 │ sync      → Postgres cache of issues and Project items │
 │ embed     → local model → pgvector                     │
 │ search    → Postgres FTS + pgvector, fused (RRF)       │
 │ auth      → GitHub sign-in → biscuit session           │
 │ watch     → WebSocket change stream to clients         │
 └────────────────────────────────────────────────────────┘
     ▲ HTTP + WebSocket, biscuit bearer
 ┌───┴──────────────┬───────────────────┬──────────┐
 │ gpui web (wasm)  │ gpui native       │ CLI      │
 └──────────────────┴───────────────────┴──────────┘
```

- **Server and thin clients**, as in metor-ci. The server is a cache plus coordination. GitHub
  stays authoritative.
- **GitHub App.** Webhooks and installation tokens drive sync and reads. User-authored writes
  (issues, edits, comments) use the signed-in user's token, so GitHub shows the real author and
  enforces their permissions. System writes (schedule pushes, status sync, field setup) use the
  App's installation token. User tokens are stored encrypted on the server.
- **Biscuits**, copied and adapted from `metor-ci-auth`. Signing in with GitHub (the App's OAuth
  flow) mints a session biscuit. Circular's own roles (admin, member) only gate Circular-only
  state. Workspace membership is the read boundary: members see every issue in the Project.
- **Writes are optimistic and last-write-wins.** The client applies an edit at once. The server
  re-reads the issue, splices the change in and writes it. Bulk and system writes go through a
  durable Postgres queue that respects GitHub's rate limits.
- **Event log.** Every field and status change sync observes is appended to a permanent log.
  Cycle burndown comes from it.
- **Search is hybrid.** Postgres full-text and pgvector results are fused, with structured
  filters (`status:`, `assignee:`, `repo:` …). Embeddings come from bge-small, run in-process
  with candle, over the title, body and newest comments.

## GUI

One gpui app, built for the web (gpui_web, served by the server) and as a native desktop app.
Components and theme come unchanged from metor-gpui and follow metor-panel's `STYLE.md`, so
Circular looks like a metor product. The layout, density and interactions follow Linear: a
sidebar, list, board and chart views, a ⌘K palette, single-key actions, `G`-chord navigation, and
a peek panel that expands to a full-page issue view. The desktop app signs in through the system
browser with a loopback redirect. In v1 the description editor
switches between rendered Markdown and source. It is built so that a live-styled editor can
replace it later.

## CLI

A metor-ci-style CLI: create, list, search and edit issues, manage workspaces, and mint tokens,
with pretty, raw and JSON output.

## Binary

One binary is the server, the CLI and (with a feature) the bundled web GUI, configured with
TOML. The native desktop app is a separate binary target.
