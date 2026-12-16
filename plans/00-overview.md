# Circular Implementation Plans: Overview and Decisions

This is the source of truth that later plans build on. It records every design decision made
during planning. Where a later plan disagrees with this file, this file wins until someone
changes it deliberately. A later decision that amends an earlier one is noted in both rows.

Base design: [`../DESIGN.md`](../DESIGN.md).

## Decision log

### Foundations

| # | Topic | Decision |
|---|-------|----------|
| D1 | Topology | **Server plus thin clients**, as in metor-ci. A server syncs GitHub, caches issues, holds the vector index and issues biscuit sessions. Clients talk only to the server. GitHub stays authoritative. The server is a cache plus coordination. |
| D2 | GUI targets | One gpui codebase, built both for the **web (gpui_web)** and as a **native desktop** app. |
| D3 | GitHub identity | A **GitHub App**. Webhooks and installation tokens drive sync and reads. Writes use the signed-in user's **user-to-server token**, so edits show the real user ("via Circular") and GitHub enforces their permissions. Sign-in uses the App's OAuth flow. *Amended by D41: system writes use the installation token.* |
| D4 | Scope | A workspace spans **many repos in a unified view**. The repo is a filter facet. Boards and charts mix issues from any repo. There is no team concept in v1. |
| D5 | GitHub Projects | **Projects (v2) is the backing store** for typed planning fields: status, priority, estimate, start and target dates, cycle, board order. |
| D6 | Workspace ↔ Project | **One workspace is one Project.** An issue is in Circular when it's an item in that Project. Circular can add new issues from chosen repos to the Project automatically. |
| D7 | Status | The Project's single-select **Status field** is the workflow. Each option is mapped, in the server DB, to a category: `backlog`, `unstarted`, `started`, `done` or `canceled`. The category drives open/closed: `done` closes as completed, `canceled` closes as not planned, other categories reopen. An issue closed on GitHub moves to the workspace's default `done` option. |
| D8 | Relations | **Native GitHub features where they exist:** sub-issues for parent/child, native dependencies ("blocked by") for finish-to-start links, issue types for kind. TOML covers only what GitHub can't express. |
| D9 | Workspace state | Teams (future), saved views, board config, status categories, field mappings, charts and sessions live in the **server DB**. |
| D10 | TOML role | The TOML block holds **only what Projects and native relations can't type**: the SS/FF/SF link kinds, lags, and later similar structured data. |
| D11 | Card order | Board order is the Project's **native item position** (`updateProjectV2ItemPosition`). It's one global order, not per-view. Dragging never edits the issue body. |

### Server

| # | Topic | Decision |
|---|-------|----------|
| D12 | Database | **Postgres + pgvector**, the same stack as metor-ci (sqlx, Postgres in the nix dev shell). The vector index shares the database and transactions. |
| D13 | Embeddings | A **small local embedding model running in the server process**. Issue text never leaves the server. |
| D14 | Search | **Hybrid search.** Postgres full-text and pgvector results are fused with reciprocal rank fusion in one search box, alongside structured filters (`status:`, `assignee:`, `repo:` …). |
| D15 | Writes | **Optimistic, last write wins.** The client applies an edit immediately. The server re-reads the issue from GitHub, applies the change to the fresh copy and writes it. A concurrent edit can be lost only inside that window. On failure the client rolls back and shows an error. Bulk and system writes go through the durable queue (D45). |

### Gantt charts

| # | Topic | Decision |
|---|-------|----------|
| D16 | Link kinds | **FS, SS, FF and SF**, each with a lag (negative for lead) in days. |
| D17 | Scheduling | **Auto-schedule (push).** Moving or extending a task pushes its successors forward. Push follows links **across the whole workspace**. Before anything is written, a preview lists every issue that will change, including those not on the current chart. |
| D18 | Native links | **Only FS links are native** "blocked by" dependencies, so GitHub's "blocked" badge stays correct. SS, FF and SF live only in TOML. A lag on an FS link is a TOML entry alongside the native link. |
| D19 | Chart membership | Charts are workspace objects with **explicit membership** ("add issue to chart", as in Linear), stored in the server DB. Adding an issue doesn't edit it on GitHub. |
| D20 | Calendar | **Calendar days.** Durations and lags count every day. No working-day calendar. |
| D21 | Widget | **Extend metor-gpui's `Gantt`** with an editable planning mode: day-granularity ruler, drag and resize, drawing links, and per-link kinds. This needs coordinated metor branches and rev bumps, as in metor-ci. |

### GUI

| # | Topic | Decision |
|---|-------|----------|
| D22 | Issue view | A **peek panel** opens over the current view (Space or click). Expanding it, or pressing Enter, goes to a **full-page** issue route. |
| D23 | Editor | v1 has a **rendered ↔ source toggle**: rendered Markdown by default, with raw Markdown edited in a multiline `TextField`. It is built so a live-styled editor can replace it in a later plan. *Amended by D123: the live-preview editor replaces the toggle.* |
| D24 | Board | Status columns plus **swimlanes** (by assignee, priority, repo, parent or cycle), **sub-issue progress** on cards with optional nesting, and **inline quick-create** per column. No WIP limits. |
| D25 | v1 scope | Besides create, edit and view, board, search, Gantt and auth, v1 includes the **comments thread**, **cycles** (from the Project's iteration field) and the **CLI**. The inbox and notifications are deferred. |
| D26 | Issue keys | Issues are shown as **`repo#123`**, and as `owner/repo#123` when the short form is ambiguous. No configured prefixes. |

### Metadata, auth, setup

| # | Topic | Decision |
|---|-------|----------|
| D27 | TOML block | A **TOML document inside an HTML comment** (`<!-- circular … -->`) at the end of the issue body. It's invisible on GitHub. Circular hides it in its editor and rewrites it on save. It carries a `version` key. (This replaces the "collapsed block" in the original brief: discoverability on GitHub was traded for a clean rendered body.) |
| D28 | Authorization | **GitHub enforces user-authored writes**, because they use the user's own token. System writes made with the installation token (D41) are gated by Circular alone, and any member may trigger them. Biscuit roles (`admin`, `member`) only gate Circular-only state: workspace settings, status categories, field mappings, charts and views. |
| D29 | Read boundary | **Workspace membership is the read boundary.** Members see every cached issue in the Project, including issues from private repos they can't access on GitHub. Admins are responsible for membership, and this must be stated clearly in the docs and the invite UI. |
| D30 | Field mapping | **Create or map.** Connecting a Project offers to map existing fields to Circular's roles (priority, estimate, start, target, cycle) and creates whichever are left unmapped. Mappings are stored by field ID in the server DB. |
| D31 | Project owners | *Superseded by D65: organization Projects only.* **Organization and user Projects.** Organization Projects sync from `projects_v2_item` webhooks. User Projects get no Project webhooks, so their item changes come from a periodic GraphQL poll. Issue webhooks still work for their repos. |
| D32 | Code reuse | **Copy and adapt** from metor-ci (biscuit auth and sessions, sign-in, the watch and WebSocket plumbing, the coded-error registry). No shared crates. metor-gpui is the one shared dependency. |
| D33 | Docs | As in metor-ci: `DESIGN.md` holds the idea, this file is the decision log, and numbered plans cover each piece, each ending in implementation notes. |


### Second round: search, fields, metadata

| # | Topic | Decision |
|---|-------|----------|
| D34 | Embedding model | **bge-small-en-v1.5** (384 dimensions) run in-process with **candle**. Pure Rust, no native runtime. Changing the model means a full reindex. |
| D35 | Embedded text | One vector per issue from the **title, then the body (TOML block stripped), then the newest comments**, truncated to the model's ~512-token window in that order. Older discussion is found only by full-text search. |
| D36 | Priority | **Linear's five levels** as a Project single-select: Urgent, High, Medium, Low. An empty field means No priority. |
| D37 | Estimate | A Project **number field**, with a **scale chosen per workspace** (exponential, Fibonacci, linear, or T-shirt sizes shown over numbers) that constrains input, as in Linear. The scale is stored in the server DB. |
| D38 | TOML contents | v1 holds **predecessors only** (`issue`, `kind`, `lag_days`) plus `version`. Fields are added only when a feature needs them. |
| D39 | Outside predecessors | Linking to an issue outside the Project **offers to add it**. Links to outside issues made on GitHub show as dashed, unscheduled stubs. They neither constrain nor get pushed. |
| D40 | Invalid TOML | **Preserve and warn.** The raw block is kept untouched, the issue shows the parse error, and edits that would rewrite the block are refused until it's fixed or a user chooses **Reset metadata**. Prose and Project-field edits still work. |

### Second round: writes, auth, sync

| # | Topic | Decision |
|---|-------|----------|
| D41 | Write identity | **Hybrid.** User-authored content (new issues, title and description edits, comments) uses the acting user's token. **System writes** (auto-schedule pushes, status ↔ open/closed sync, status reassertion, auto-adding issues to the Project, field setup) use the App's **installation token**. User tokens and refresh tokens are stored **encrypted at rest** in Postgres (AES-GCM with a data key file, like `session.key`), and the server refreshes them. (User-owned Projects are out of scope, D65.) |
| D42 | Native sign-in | **System browser plus loopback redirect** (RFC 8252). The app opens the server's GitHub sign-in, the server redirects to `http://127.0.0.1:<port>` with a one-time code, and the app exchanges the code for a biscuit. |
| D43 | GitHub workflows | **Reassert once.** When Circular writes a status, it records what it intended. If a webhook shows a GitHub Project workflow overwriting it within a short window, Circular writes it back once (loop-guarded). Settings lists the enabled workflows that can conflict. |
| D44 | Event log | Every Project-field and status change that sync observes is appended to an **event log, kept forever**. Burndown and later analytics or activity feeds derive from it. |
| D45 | Write queue | Bulk and system writes are jobs in a **durable Postgres queue**. A worker drains it within GitHub's rate limits and batches GraphQL mutations. The UI shows progress, and the queue survives restarts. Optimistic cache updates still apply immediately. |
| D46 | Local development | A **polling-only mode** turns webhooks off and polls everything on an interval. It needs no tunnel, and it exercises the same path as user Projects. |

### Second round: GUI and planning

| # | Topic | Decision |
|---|-------|----------|
| D47 | Look | **Linear's layout, density and interactions with metor-gpui's components and theme unchanged** (metor-panel `STYLE.md`: radii, pills, tones). Circular looks like a metor product. |
| D48 | Keyboard | **The full Linear model:** a ⌘K palette; single-key actions on the selection (`S` status, `P` priority, `A` assignee, `L` labels, `C` create, `E` edit, `X` select); `G`-chords for navigation (`G I`, `G B`, `G C` …); `J`/`K` to move. Built on metor-gpui's chord module. Customization comes later. |
| D49 | Scheduling | Dates are inclusive calendar days. For predecessor `P`, successor `S` and lag `L`: **FS** `S.start ≥ P.target + 1 + L`, **SS** `S.start ≥ P.start + L`, **FF** `S.target ≥ P.target + L`, **SF** `S.target ≥ P.start + L`. **Push forward only**, keeping duration. Successors are never pulled earlier. Propagation is topological across the workspace. A link that would close a cycle is rejected. Issues missing a date, and closed issues, are never moved, and the preview lists them as skipped. |
| D50 | Crates | `circular-types` (model, API, TOML codec, error codes; builds for wasm), `circular-auth`, `circular-github` (App client, REST and GraphQL, webhooks, rate limits), `circular-server`, `circular-client` (builds for wasm), `circular-ui` (the platform-neutral gpui app), `circular-web`, `circular-desktop`, `circular-cli`, and the `circular` binary (server, CLI, and the bundled web GUI with a feature). |

### Plan 01 round: storage and identity

| # | Topic | Decision |
|---|-------|----------|
| D52 | Tenancy | **One server hosts many workspaces.** A user can belong to several and switch between them. |
| D53 | Store shape | **Objects plus JSONB**, as in metor-ci: one `objects` table (`type`, `id`, `version`, `payload`) with expression indexes, and an object-level `events` table for watch. |
| D54 | Mirror identity | Mirrored GitHub objects are keyed by their **GraphQL node ID** (`I_kwDO…`). Repo, number and similar values are attributes, updated on rename or transfer. |
| D55 | Shared issues | **One `issue` object per GitHub issue, shared by every workspace.** Each Project membership is a separate `project_item` object (node ID `PVTI_…`) holding that Project's field values and position. |
| D56 | Versions | **One global version sequence**, as in metor-ci (its D52): every object write takes `nextval`, and watch streams resume from a version. |
| D57 | Migrations | **sea-orm-migration**, as in metor-ci: raw SQL through `execute_unprepared`, with entities. |
| D58 | Cached kinds | Issues, Project items, **comments, repos, users, labels and milestones** are all objects. |
| D59 | Circular's own state | **Everything is an object**, including workspaces, memberships, views, charts, sessions, user tokens and write-queue jobs. |
| D60 | TOML references | Predecessors name issues as **`owner/repo#N`**. On read they resolve through the cache, including former repo names and transferred issues. Stale references are rewritten to the current name on the next save. |
| D61 | Empty block | **No block when there's nothing in it.** Circular removes the block once it's empty, so most issues are never touched. |
| D62 | Error codes | **`CIR-NNNN`**, in a registry copied from metor-ci. |
| D63 | Event log shape | D44's log holds **field-level diffs**: one row per changed field, with old and new values, actor, source (`webhook`, `poll`, `circular`, `reconcile`), observation time and GitHub time. |
| D64 | Block escaping | **No escaping.** Nothing in the v1 schema (D38) can contain `>`. The encoder refuses output containing `-->`, and a hand edit that adds one makes the block invalid (D40). If a free-text field is ever added, switch to a collapsed `<details>` block rather than inventing an escape. |

### Plan 02 round: GitHub and sync

| # | Topic | Decision |
|---|-------|----------|
| D65 | Project owners | **Organization Projects only** (replaces D31). GitHub Apps, with installation and user tokens alike, can't reach user-owned Projects, which need a classic PAT or an OAuth App token. Everything goes through the App. Polling remains only for dev mode (D46) and reconciliation. |
| D66 | GitHub client | **reqwest plus hand-written GraphQL**: query strings next to serde response types, REST where GraphQL lacks something, App JWT and installation-token handling, rate-limit tracking. In a `circular-github` crate. |
| D67 | Sync model | **A webhook is a signal; sync refetches.** A delivery only names what changed, and sync refetches it through GraphQL and writes the result. Out-of-order or dropped deliveries can't corrupt state. |
| D68 | Webhook inbox | A **durable `webhook_deliveries` table**, outside `objects`. The signature is verified before insert, the response is 202, and a worker processes with retries, deduplicating by `X-GitHub-Delivery`. Old rows are pruned. |
| D69 | PRs and drafts | Project items that are pull requests or draft issues are **ignored**. Only issues are synced. *Amended by D149: PRs sync by repo for review; PR Project items are still ignored.* |
| D70 | Reconciliation | **Incremental hourly plus a daily full sweep.** Hourly: page the Project's items (IDs and `updatedAt` only) and refetch the changed ones, plus each referenced repo's issues updated since its watermark. Daily: refetch everything and remove what's gone. Both log as `reconcile`. |
| D71 | Mirror scope | **Only what's referenced.** Repos, users, labels and milestones are mirrored when an issue references them. Pickers for anything else ask GitHub live (plan 07). |
| D72 | Sync testing | A **fake GitHub (wiremock)** with hand-built GraphQL and REST responses and signed deliveries runs in CI. An **opt-in live suite** against a real test org runs only when its environment variables are set. |

### Plan 03 round: auth

| # | Topic | Decision |
|---|-------|----------|
| D73 | Signing key | **One server key.** The server holds a single Ed25519 key that signs session biscuits. There is no root key and no delegation certificate (unlike metor-ci D104). |
| D74 | Membership | **GitHub teams.** Each workspace names a **members team** and optionally an **admins team** in the Project's org. Admins can also invite individuals by GitHub login, including people outside the org. |
| D75 | Team checks | Team membership is applied from **`membership` and `team` webhooks**, re-checked at **sign-in**, and re-read **hourly** with reconciliation. Removal ends access at once. The App needs the organization **Members: read** permission. |
| D76 | Token contents | **Identity only.** The biscuit names the session and the GitHub user. Each request reads that user's Member objects, so role changes apply immediately and one token serves every workspace. |
| D77 | Session lifetime | **30 days, sliding.** Each use extends a session. Sign-out and revocation from settings end it at the next request. |
| D78 | Server admins | **A config list** of GitHub logins (`[server.auth] admins`). Only server admins create workspaces and set their teams. |
| D79 | API tokens | **None in v1.** The CLI signs in through the loopback redirect (D42) and saves its session. |

### Plan 04 round: API and watch

| # | Topic | Decision |
|---|-------|----------|
| D80 | Read model | **A workspace replica**, as in Linear. The client loads a snapshot of the whole workspace (issues without bodies, Project items, users, labels, repos, milestones, members, the workspace itself), then keeps it live from one workspace event stream. Filtering, sorting, grouping and the board run locally. Issue bodies and comments load per issue and are watched by id. |
| D81 | API shape | **Workspace-scoped routes**: `/api/v1/workspaces/{ws}/snapshot`, `/watch`, `/issues/{id}`, `/issues/{id}/comments` and so on. Every read checks that workspace's membership (D29). A shared issue (D55) is reached through each workspace that holds it. |
| D82 | Encoding | **JSON everywhere**, the form `tests/wire.rs` pins. HTTP responses are compressed (zstd or gzip); the WebSocket uses permessage-deflate. |
| D83 | Setup scope | Plan 04 lets server admins **create a workspace from an existing org Project and map its existing fields**, and set status categories, teams and invites. The server then runs the first sync. Creating missing fields is a GitHub write and waits for plan 05. |
| D84 | Snapshot | **Streamed NDJSON**, compressed: a header line naming the snapshot's version, then one object per line, grouped by kind. The watch stream resumes from that version. |
| D85 | Streams | **One WebSocket per workspace** (`/workspaces/{ws}/watch`). Switching workspaces swaps the socket. Losing membership closes the stream with CIR-2003. |
| D86 | Event retention | **7 days.** Older `events` rows are pruned; D44's `field_events` stay forever. A resume from before the oldest kept event gets a `resync` message, and the client reloads the snapshot. |

### Plan 05 round: writes

| # | Topic | Decision |
|---|-------|----------|
| D87 | Write API | **REST with one typed `IssuePatch`.** `PATCH …/issues/{id}` edits one issue, `PATCH …/issues` with `{ids, patch}` edits many, `POST …/issues` creates, and comments nest under the issue. Fields on the issue and on its Project item look the same to the client. The same type drives the inline write, the queued job, the client's optimistic apply and undo. |
| D88 | Execution | **Inline single, queue bulk.** A request for one issue runs inline: re-read from GitHub, write, answer with the result or an error, so the client can roll back. Bulk edits and every system write (status sync, reassertion, auto-add, field creation, later schedule pushes) are durable jobs (D45). |
| D89 | Body edits | **Refuse if changed.** A prose edit carries the prose it was based on. If GitHub's prose differs at write time, the server refuses with `edit_conflict` and returns the current text. Every other field stays last-write-wins (D15). *Amended by D132: a live document merges GitHub's edits instead.* |
| D90 | Reopen status | **The previous status.** An issue reopened on GitHub gets its last status outside `done` and `canceled`, from the field-event log (D44), else the workspace's first `unstarted` option. |
| D91 | Plan 05 scope | **All writes:** issue fields, create, close and reopen, board moves, auto-add (D6); relations (sub-issues, native blocked-by, TOML predecessors); comments; and creating unmapped fields at setup (D30, D83). The UI plans then only add UI. |
| D92 | Job visibility | **On the workspace stream.** `write_job` objects join the replica, so every member sees progress and failures live. Finished jobs are pruned after 7 days. |

### Plan 06 round: search

| # | Topic | Decision |
|---|-------|----------|
| D93 | Model files | **A file at a configured path, never in the binary.** `[server.search] model_dir` names a directory holding bge-small-en-v1.5's `model.safetensors`, `tokenizer.json` and `config.json`. The flake pins them by hash for development and copies them into the server's container image. Without `model_dir` the server searches by full text only; with an unreadable one it refuses to start. |
| D94 | Where filters run | **One parser and evaluator, on both sides.** The query language is parsed and evaluated in `circular-types` (wasm). The GUI filters its replica as the user types; the server applies the same filters to ranked text results, and serves filter-only queries for the CLI. Text terms always go to the server. |
| D95 | Test embedder | **A deterministic stub in tests.** candle is always compiled in. Tests embed with a small hashing embedder, so the index pipeline and fusion run without the model file. One test loads the real model when the files are present. |
| D96 | Search hits | **Issues, matched anywhere.** Results are issues. Full text covers the title, body and every comment, weighted in that order. A hit carries a highlighted snippet from where it matched, a comment included. The vector stays one per issue (D35). |

### Plan 07 round: GUI shell

| # | Topic | Decision |
|---|-------|----------|
| D97 | gpui base | **gpui 0.3 from `metor-io/gpui`, with metor-gpui from metor's `sphw/official-gpui`**, the pins metor-ci is moving to, so both apps share one gpui. The workspace moves to Rust 1.100. |
| D98 | New widgets | **Generic widgets go into metor-gpui** on a coordinated branch (`sphw/circular-widgets`), pinned by rev, as D21 does for the Gantt: the palette, picker, date picker, avatar, toast and tabs. One copy serves Circular, metor-ci and metor-panel. |
| D99 | URLs | **Workspace slugs.** A workspace has a unique, renameable URL slug and keeps its former slugs so old links redirect. Paths are `/{slug}/issues`, `/{slug}/issue/{owner}/{repo}/{n}` and so on. API paths keep workspace ids. |
| D100 | Targets | **Plan 07 is web only.** The native desktop app (D2) is deferred to a later plan; `circular-ui` stays platform-neutral so it needs only a new entry crate. |
| D101 | Peek | **A popup, not a side panel** (replaces D22's panel). Space or a click opens the issue centered over a scrim, at most 960px wide and 86% of the window tall, with the same layout as the issue page. Enter or its expand icon goes to the page; Esc, its close icon or a click on the scrim closes it. J/K still page through the list behind it. |
| D102 | Look | **Follow metor-ci** (and through it metor-panel): tabs are `Switch::choice` sliders; sidebars collapse (the nav sidebar to its icon rail, the issue view's properties column away); shapes are rounded rectangles, never circles or pill-shaped ends (status badges, avatars, label swatches, chips, buttons), at metor-gpui's sizes (`CONTROL_HEIGHT`, `CONTROL_RADIUS`, `PILL_RADIUS`); this binds all GUI work (CLAUDE.md); list pages offer metor-ci's two styles behind a List/Table switch saved per view, with plain-text group headers; backgrounds follow metor-ci's layering. The issue page is laid out like Linear's: a main column and a properties column. |
| D103 | Local-first writes | **Every write shows at once.** Besides single-issue edits (D15): a description save closes the editor and shows the new text, and a conflict reopens it with GitHub's text beside yours; a bulk edit shows on every marked issue until its job finishes; a created issue or sub-issue shows as a draft row (no number, no edits) until the replica holds the real one. Failures roll back and say why in a toast. |
| D104 | Palette | **metor-panel's command palette moves into metor-gpui**, and Circular uses it; the Picker's palette mode goes. One palette for the panel, metor-ci and Circular. |
| D105 | Board page | **The board is its own page**, `/{slug}/board?q=…`, reached from the sidebar and `G B` (plan 08 decision 1). |
| D106 | Board columns | **Every status is a column**, foldable to a rail and remembered per column; Canceled starts folded. Done and Canceled show recently closed issues (14 days by default, a display option) (plan 08 decision 2). |
| D107 | Board cards | **One fixed card height** per board: a key row, a title of at most two lines, one chip row. Nesting works as on the list, off by default on the board (plan 08 decisions 3 and 6). |
| D108 | Multi-card drops | **Chained inline edits**: one edit per card, in order, each placed after the one before; all show at once (plan 08 decision 4). |
| D109 | Lane drops | **A drop into another swimlane writes the lane's value** (priority, cycle, parent, or a swapped assignee). Repo lanes refuse cross-lane drops (plan 08 decision 5). |
| D110 | Board display | **The list's `Display` gains the board's fields**, saved under the key `board` with folds in `Settings.folded` (plan 08 decision 7). |
| D111 | Move positions | **Sync stores a confirmed move's key**: once GitHub accepts a move, the item's key goes between its new neighbours (source `circular`). A coalesced order pass per workspace, at most every 10 minutes, corrects drift. `reordered` deliveries start a pass debounced by 30 s. This is the one exception to "writes never store what they sent" (plan 08 decision 8). |
| D112 | Token mode | **For testing, a server can run without the GitHub App**: `[github] token_path` names a personal access token that sync and system writes use, across the whole server. People sign in through a plain OAuth App (`repo`, `project` scopes) and write as themselves. Changes made on GitHub arrive by polling, through the incremental reconciliation on a short interval. D65 stands. See `plans/investigations/github-app-optional.md`. |
| D113 | Timeline | **The sidebar's Timeline opens a workspace timeline** of every dated issue, filtered by the query bar like the list, and **named charts** (D19) list under it, each a chosen set of issues with its own row order (plan 10). |
| D114 | Timeline rows | **Rows follow the sub-issue tree**, collapsible. On a chart they keep an order the user drags, stored with the chart, and undated members sit in an Unscheduled section where drawing a bar dates them (plan 10). |
| D115 | Push preview | **Ghost bars, then confirm.** While a bar is dragged, every issue the push would move shows as a ghost, with a count of those off the chart. On release a confirm bar offers Apply (Enter) and Cancel. A change that pushes nothing writes at once (plan 10). |
| D116 | Scheduler | **Shared pure code, one job.** The scheduler lives in `circular-types`; the client runs it for the preview, the server runs it again on `POST …/schedule`, refuses a stale expectation with its own outcome, and queues the change and every move as one durable job (plan 10). |
| D117 | Planning widget | **A new widget, `plan::Plan`, beside `Gantt`** rather than a mode of it: it shares `timeline`'s axis arithmetic, and metor-ci's read-only `Gantt` is untouched. Amends D21's wording (plan 09 decision 1). |
| D118 | Parent rows | **A parent with shown sub-issues draws a summary bracket** over their bars and its own dates; the bracket isn't dragged (plan 10 decision 1). |
| D119 | Chart storage | **One `Chart` object holds its members in order**, replaced whole against the version it was based on (plan 10 decision 2). |
| D120 | Broken links | **A new or changed link its dates break pushes the successor**, previewed and confirmed as a drag is (plan 10 decision 5). |

### Plan 13 round: live editing

| # | Topic | Decision |
|---|-------|----------|
| D121 | Live scope | **Issue descriptions are live documents.** The comment composer and comment edits use the same editor, single-user. Titles stay single-line last-write-wins (D15). Repo files edited through PRs come in a later plan, which the design leaves room for by keying documents by a `Target` (plan 13 decision 1). |
| D122 | Markers | **Markdown markers are always shown, dimmed,** keeping their place and width; the content between them takes the style. Nothing is hidden, or revealed at the caret (plan 13 decision 2). |
| D123 | Idle description | **The idle description is the live editor's static element:** the same layout with no caret, so focusing it moves nothing. Amends D23: there is no rendered ↔ source toggle (plan 13 decision 3). |
| D124 | CRDT | **Our own operation-based text CRDT, after Zed's design,** in `circular_types::text` (wasm). It has (replica, Lamport) insertion ids, anchors, version vectors, an undo map for per-user undo and deferred ops. Only the ideas are borrowed: Zed's crates are GPL (plan 13 decision 4). |
| D125 | Op encoding | **JSON frames** for operations, as D82 requires, pinned in `tests/wire.rs` (plan 13 decision 5). |
| D126 | Live transport | **The workspace WebSocket carries document frames** (`DocJoin`, `DocOps`, `DocPresence` and the rest) beside `Open` and `Close`. They don't move the seq cursor (plan 13 decision 6). |
| D127 | Document storage | **A `doc` object per target, written through `Tx`,** holds the session state, the participants and the save records. It reaches every client through the watch and never carries text. **One side table, `doc_ops`,** holds the edit log and snapshots beside it. Storage-rule amendment: a live document's unsaved edits are kept in `doc_ops` until someone saves them to GitHub or the idle autosave does (plan 13 decision 7). |
| D128 | Cross-instance relay | **Postgres.** Each op batch is one insert into `doc_ops`, ordered per document by a transaction advisory lock and announced by `NOTIFY circular_docs` to one listener per instance (plan 13 decision 8). |
| D129 | Saving | **Explicit save, with a safety net.** Save (⌘S, or the editor header's button) on a description, or Checkpoint on a repo file later, writes to GitHub as the person who pressed it. A document with unsaved edits and no participants for 30 minutes (`[server.live] autosave_idle`) autosaves. Unsaved drafts show on rows and in the header without joining (plan 13 decision 9). |
| D130 | Save identity | **Whoever presses Save is the author:** the body edit uses their token, and a file commit names them as committer, with `Co-authored-by:` trailers for the other contributors since the last save. **An autosave uses the latest contributor's token,** falling back to earlier ones. The `doc` object's saves record every contributor (plan 13 decision 10). |
| D131 | Live writers | **Only verified writers type.** A member joins read-only and becomes a writer once GitHub confirms, with their own token, that they can write the target: `viewerCanUpdate` for an issue, push access for a file. The check is cached for 10 minutes (plan 13 decision 11). |
| D132 | GitHub edits mid-session | **Merge.** GitHub's new text is diffed against the text GitHub last held and applied as replica-0 operations at that version, so concurrent drafts survive. Amends D89 for live documents; D89 still covers non-live body edits (plan 13 decision 12). |
| D133 | Editor widget | **In metor-gpui,** on `sphw/circular-widgets`: `editor::Editor` and `markdown::Highlighter` (pulldown-cmark). Circular keeps the CRDT and the session (plan 13 decision 13). |
| D134 | Heading sizes | **The type scale gains `H1 = 18` and `H2 = 16`.** `H3` uses `HEADING`, and `H4`–`H6` use `TEXT`, semibold (plan 13 decision 14). |
| D135 | Document storage | **Markdown files in the workspace's repos.** A document is a file, and a save is a commit (plan 14 decision 1). |
| D136 | Which files | **A file browser plus pinned folders.** The Docs section browses each workspace repo's tree, read on demand, and any Markdown file in it opens in the live editor. Folders pinned in workspace settings form a curated Docs tree; only pinned files are mirrored and searched (plan 14 decision 2). |
| D137 | Document saves | **Always through a PR, one per document.** The first save of a document, or creating it, opens a branch `circular/docs/<path>` and a draft PR as the actor. Every later save and autosave of that document commits to the same branch until the PR merges or closes. **Merging happens only on GitHub;** Circular shows the PR and its state. Amends plan 13 §11's checkpoint sketch: saves stay D129's Save, not squashed checkpoints (plan 14 decision 3). Amended by D179 (Edit opens the PR first) and D182 (merging from the PR page). |
| D138 | Document editor scope | **The description's editor, plus a headings outline and relative links that open documents in Circular.** Tables stay monospace and images show as alt text (plan 14 decision 4). |
| D139 | Document names | **Pinned folders show documents by their first heading,** with the path on hover. **The repo browser shows file names** (plan 14 decision 5). *Amended by D187 and D188: the path shows on the row, and the browser is the Docs home's column browser.* |
| D140 | Document structure changes | **Create, rename, move and delete go through the document's PR,** as commits by the actor. Creating opens the document's branch and PR with the new file (plan 14 decision 6). |
| D141 | Documents and issues | **Linked through the text only:** Markdown links and issue references. A document lists the issues it links to, and an issue lists the documents that mention it, from the search index (plan 14 decision 7). |
| D142 | Documents' app permissions | **Added to the main GitHub App:** Contents and Pull requests read and write, and the `push` and `pull_request` events. Documents stay off for an installation until an org owner approves the upgrade (plan 14 decision 8). |
| D143 | Document search | **Pinned documents' published text is indexed beside issues, by full text and by meaning.** Documents are embedded in sections split at headings, a document ranks by its best section, and hits open at that section. Drafts and open PRs aren't indexed (plan 14 decision 9, §7). |
| D144 | Tables in the editor | **Aligned source.** Every `|` stays, dimmed, but each cell is placed at its column's x, a column as wide as its widest cell, in the body font. Tab moves between cells and Enter in the last row adds one. The bytes are never padded. Amends D122: markers keep their order, not their exact offset (plan 15 decision 1). |
| D145 | Mermaid in the editor | **The diagram replaces its source while the caret is outside the block.** Clicking the diagram or arrowing into it opens the source, with the diagram under it. Amends D122 for Mermaid blocks only (plan 15 decision 2). |
| D146 | Drawing diagrams | **merman's DrawList, replayed with gpui's paths, quads and shaped text,** in the theme's colors and fonts (plan 15 decision 3). |
| D147 | Highlighting and diagram set | **arborium with a short language list and merman with five diagram kinds,** within about 3 MB of brotli'd wasm. Other languages and diagrams stay plain code (plan 15 decision 4). |
| D148 | Spell checking | **English only, with spellbook and the bundled en_US Hunspell dictionary, on by default.** Misspelled prose is underlined; a right-click offers suggestions and adding the word, which is kept in the browser's settings. Nested pinned folders stay flat (D139) (plan 15, after its first pass). |
| D149 | PR scope | **PRs sync by repo:** every open PR in the workspace's review repos (default: its issues' repos), closed and merged ones for 14 days, and any PR linked to a workspace issue. Amends D69: PR Project items are still not `ProjectItem`s (plan 16). |
| D150 | Per-user state | **Mirrored into one owner-private `PullViewer` per user and PR:** viewed files, the pending review and `viewerCan*`, read with the user's token on open, after their writes, after pushes and by a 15-minute poll, and delivered only to the owner (plan 16). |
| D151 | Draft reviews | **GitHub's pending review.** "Add to review" writes to it at once; submit is `submitPullRequestReview`. Circular holds no draft review (plan 16). |
| D152 | Diffs | **Computed in the client from blobs,** by `circular_types::diff`, shared with the server (plan 16). |
| D153 | Blobs | **A derived `git_blobs` cache in Postgres,** filled at each push for PRs in scope and on demand, 1 MiB per blob, pruned after 30 days unread (plan 16). |
| D154 | Diff crate | **`similar`, histogram with the indent heuristic only, no deadlines,** behind a wrapper (plan 16). |
| D155 | Interdiff | **Rebase-aware per file:** head-to-head when the merge base holds, else the old change re-applied onto the new base, falling back to head-to-head with "due to rebase" marks (plan 16). |
| D156 | Thresholds | **The thresholds of decision 8:** binary by NUL, collapse over 1 MiB or 20k lines or generated, store blobs up to 1 MiB, intra-line and move cutoffs (plan 16). |
| D157 | Attention | **Deferred.** No whose-turn system for now; the synced data a later plan would need is kept (plan 16). Superseded by D190. |
| D158 | AI reviewers | **Bots plus a workspace list of AI logins** are classified, and keep GitHub's minimized state (plan 16). |
| D159 | Merging | **Merge, enqueue and auto-merge from Circular** with the user's token and `expectedHeadOid`. D137 still governs document saves (plan 16). |
| D160 | Suggestions | **Applied in Circular** as one commit by the user on the head branch, then resolved (plan 16). |
| D161 | App permissions | **Checks, Commit statuses and Merge queues: read,** with the review events. Review stays off for an installation until approved (plan 16). |
| D162 | PR search | **PRs are indexed beside issues** (title, body, conversation), with `is:pr` (plan 16). |
| D163 | PR conversation comments | **`Comment.issue` becomes `Comment.subject`,** an issue or a PR, so conversation comments reuse the comment kind and routes; payloads are migrated once and the wire golden changes (plan 16). |
| D164 | Where PRs live | **A general Pull requests view** at `/{slug}/pulls`, `G P`: every open PR with the list's filters, quick filters for the ones to review, and a For me tab; a count of open requests for you beside the sidebar item; PR pages at `/{slug}/pull/{owner}/{repo}/{n}[/changes]` (plan 17). |
| D165 | Review queue | **For me, a sectioned inbox of fixed queries** (requested, changes requested on yours, approved, waiting, reviewed by you, drafts, merged), **a tab of the Pull requests view** beside Open and Merged. No attention set (D157) (plan 17). Its sections are replaced by D190's. |
| D166 | PR page | **Overview and Changes views of one page,** sharing the header and the issue page's properties column (reviewers, checks, closing issues), which folds by default on Changes (plan 17). |
| D167 | Diff layout | **Unified by default,** split with `S`, remembered per user (plan 17). |
| D168 | File navigation | **A file tree with compressed folders and viewed marks,** plus "go to file" (`T`) (plan 17). |
| D169 | Comments in the diff | **Inline cards** across the diff's width; outdated threads gather under their file header with their original code (plan 17). |
| D170 | New comments | **Drafts by default in Changes:** leaving a composer adds it to the pending review; "Comment now" is `⇧⌘Enter`. Overview's conversation comments post at once (plan 17). |
| D171 | Submitting | **A pending-review pill** opening a submit card: verdict selector, Markdown summary, drafts list (plan 17). |
| D172 | Review keys | **Single keys over a line cursor:** `J`/`K` changes, `N`/`P` files, `⇧N`/`⇧P` threads, `Enter` comment, `V` viewed, `X` resolve, `⇧R` submit (plan 17). |
| D173 | PRs in issue lists | **Not as rows.** Issue rows, cards and pages show the PRs that close them (plan 17). |
| D174 | Revision picker | **A revision strip** (`base · v1 … vN`) with a range, defaulting to since your last review; `⇧V` for a menu (plan 17). |
| D175 | PR body editing | **The description's editor, single-user,** saved through `PullPatch` with a base; conflicts as D103's (plan 17). |
| D176 | AI comments | **Folded to one line per thread,** unfolded when a human replied or by a display toggle (plan 17). |
| D177 | Merge control | **A split merge button in the header** on both views, plus a merge-status card on Overview (plan 17). |
| D178 | Review widgets | **`DiffView`, `PathTree`, `SplitButton`, `FindBar`, `RangeStrip`, diff theme slots and review icons go into metor-gpui** on `sphw/circular-widgets` (plan 17). |
| D179 | Editing documents | **Edit opens a PR first.** A document reads static, as published, until Edit or typing. With no open Circular PR for it, an Inspector asks the PR's title (`Docs: <title>`), and Circular opens a branch and a draft PR as the user before the editor opens on the PR's text; with one, Edit goes straight into it. One PR per document; a new document opens its PR first too (D140). Nothing is saved or autosaved to the default branch, and no live session runs there. Amends D137's "first save opens the PR" (plan 18). |
| D180 | PR documents | **Documents from any open PR show in the Docs section.** Markdown files an open PR adds under a pinned folder, from Circular or not, list in the pinned tree with an `In #12` pill; published documents an open PR changes get the same pill. A docs repo's PRs sync whether or not it is a review repo (plan 18). |
| D181 | Published and PR text | **A document opens as published, with a switcher** listing its open PRs (`2 open PRs ▾`, an Inspector). Picking one shows that PR's text, editable live on its branch when the user can push. A document only PRs have opens on the first of them. The route holds the PR as `?pr=12` (plan 18). |
| D182 | Merging documents | **A document's PR state links to Circular's PR page** (`/{slug}/pull/{owner}/{repo}/{n}`); the document page has no merge button. Amends D137's "merging only on GitHub" to "merging from the PR page" (D159, plan 18). |
| D183 | Issue search | **The issue list's search finds issues only.** Its words search with `is:issue`, and the document hits under the bar (plan 14's GUI notes) are gone: documents are found in the docs view and the palette. Snippets show on one line. |
| D184 | Instant search | **Local first, server merged, no debounce.** Every keystroke matches the words against the replica at once: titles, keys (`ci#12`) and document paths. The same words go to the server's search with no delay; a request for words the field no longer holds is cancelled and its answer dropped. The server's hits slot in after the local ones, which keep their places, so arriving results only add rows below what the user is looking at (plan 19). Replaces plan 06 §5's debounce (`SEARCH_AFTER`) and the issue list's wait for the server. |
| D185 | One search | **One bar on Issues, Pull requests and Docs,** with the same filter language (`circular_types::query`), completion and instant behavior; each page's words search only its kind (`is:issue`, `is:pr`, `is:doc`). The ⌘K palette searches all three together with the same primitives (plan 19). |
| D186 | Filter completion | **Keys, then values from the replica.** Typing a key the page's kind has suggests it; after `key:` the bar suggests that key's words and the replica's names (labels, logins, repos, statuses, milestones, cycles, types). The suggestions are metor's Inspector under the caret, opened without moving anything; arrows move, Tab or Enter takes, Escape closes (plan 19). |
| D187 | Docs home | **`/{slug}/docs` is a home like Issues and Pull requests:** the shared bar on top, then a section per pinned folder listing its documents flat by title, the path below the folder muted on the row. Documents only open PRs have keep their `In #N` pill. Clicking opens the document (plan 19). Amends plan 14 §6.1's left column. |
| D188 | Docs browser | **A Browse tab beside Pinned: Finder's columns,** repo › folder › … › file, each level a column, scrolling sideways for deep trees, walked with the arrows; choosing a file opens it. **The tree sidebar is gone from the document page:** its header's path links back to the browser at each folder, and Docs to the home (plan 19). Amends D139's repo browser and plan 14 §6.1. |
| D189 | PR landing | **`/{slug}/pulls` opens on For me.** It is the default tab and comes first (For me, Open, Merged; `1` `2` `3`); the route leaves `tab=for-me` out, and `G P`, the sidebar item and its count land there. Amends D164 and plan 17 §3.2's "Open (the default)" (plan 20). |
| D190 | Whose turn | **For me is a Gerrit-style inbox of whose turn it is,** derived for the viewer from the synced head (`circular_types::pull::attention::Turn`), never stored or written to GitHub. Sections: Needs your review (requested, or reviewed before and the author pushed or wrote since; oldest wait first), Returned to you (people wrote on yours since your last push or word), Ready to merge (yours, approved, checks not failing), Waiting on others, Drafts and Recently merged (folded). Rows in the first two say why. Heads gain `pushed_at` and `said`. Supersedes D157 and D165's fixed queries (plan 20). |
| D191 | PR search order | **While the Pull requests bar has words, the tab shows one Results list in search order,** local hits first and the server's added below, as the Issues list does; the tab still decides which pull requests are in it, and For me's rows keep saying why. Sections and groups return when the bar is cleared (plan 19). |
| D192 | Search ranking | **Local hits match whole word starts only** (title, path) or the key; a word inside another no longer counts, since local hits always sit above the server's. Ties: open before closed, then most recently updated. **The server's meaning floor is per model** (bge-small 0.65, measured: related text from about 0.68, unrelated around 0.5; the hash embedder 0.35), and **meaning lists count half** in rank fusion, so a hit found by meaning alone ranks below a text hit at the same place. Amends plan 06 gap-fill 2 (plan 19). |

## Plan index and ordering (D51)

| # | Plan | Depends on |
|---|------|------------|
| 01 | [Model, metadata block and schema](01-model-and-schema.md) | — |
| 02 | [GitHub client and sync](02-github-sync.md) | 01 |
| 03 | [Auth: sign-in, sessions, membership and user tokens](03-auth.md) | 01, 02 |
| 04 | [API server, watch stream and typed client](04-api.md) | 01–03 |
| 05 | [Write path: optimistic edits, body splicing, durable queue, status sync and reassertion](05-writes.md) | 04 |
| 06 | [Search: full-text, bge-small with candle, pgvector, fusion, filter syntax](06-search.md) | 02, 04 |
| 07 | [GUI shell (web): routing, sidebar, palette and shortcuts, list, peek and issue page](07-gui-shell.md) | 04, 05, 06 |
| 08 | [Board](08-board.md) | 07 |
| 09 | [metor-gpui planning Gantt](09-planning-gantt.md) (in the metor repo) | — |
| 10 | [Timeline, charts and auto-scheduling](10-charts.md) | 05, 07, 09 |
| 11 | Comments, cycles and burndown | 07 |
| 12 | CLI | 04 |
| 13 | [Live editing: Markdown live preview, CRDT documents, saving to GitHub](13-live-editing.md) | 05, 07 |
| 14 | [Documents: Markdown files in repos, edited live](14-documents.md) | 02, 06, 07, 13 |
| 15 | [Rich blocks: syntax highlighting, tables and Mermaid](15-rich-blocks.md) | 13, 14 |
| 16 | [Pull-request review (backend)](16-pr-reviews.md) | 02, 03, 04, 05, 06, 14 |
| 17 | [Pull-request review (GUI)](17-pr-review-ui.md) | 07, 13, 14, 15, 16 |
| 18 | [Documents and pull requests](18-docs-and-prs.md) | 13, 14, 16, 17 |
| 19 | [Instant search and the Docs home](19-search-and-docs-home.md) | 06, 07, 14, 17, 18 |
| 20 | [The pull-request inbox: whose turn it is](20-inbox.md) | 16, 17 |

## Open questions

Small items left to settle in the plan that needs each one:

1. **Estimate scales.** Proposed in plan 01 §3.3, pending review.
2. **GitHub API facts (checked 2026-12-12, during plan 02):**
   - GitHub Apps can't reach user-owned Projects, which led to D65. The source is a third-party
     write-up, consistent with GitHub's permission model: Projects permissions exist only at
     organization level.
   - Project workflows expose `enabled` in GraphQL, but no mutation toggles them, so D43
     reasserts and warns.
   - Issue dependencies: REST `…/issues/{n}/dependencies/blocked_by` (POST `{"issue_id": <database
     id>}`), GraphQL `Issue.blockedBy`/`blocking`/`issueDependenciesSummary` and `addBlockedBy`,
     and the `issue_dependencies` webhook.
   - Sub-issues: `Issue.parent`/`subIssues`, `addSubIssue` and `reprioritizeSubIssue`, and the
     `sub_issues` webhook.
   - Projects hold up to 50,000 items. `projects_v2_item` (organization-only) has a `reordered`
     action.
   - Whether `items(orderBy: POSITION)` returns the manual board order is still to be checked
     against a live Project (plan 02 §5.4).
3. **Bundle size (plan 07).** metor-ci's open question about the font weight in the wasm bundle
   applies here too.
