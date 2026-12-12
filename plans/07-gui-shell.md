# Plan 07: The GUI shell (web)

Plan 07 builds Circular's GUI as a gpui app running in the browser (D2, D100):

- the app frame: sign-in, a workspace switcher, the sidebar, path routing with browser history,
  and a reconnecting live replica per open workspace
- the issue list with grouping, ordering and display options, filtered locally as you type and
  searched on the server when the query has text (D94)
- the peek panel and the full issue page with an editable description and properties (D22, D23)
- issue creation, inline and bulk edits through `Pending` (plan 05), and their failures
- the ⌘K palette, single-key actions and `G` chords (D48)
- account and workspace settings, and a first-run flow that creates a workspace
- the server pieces the GUI needs: workspace slugs (D99), live picker lookups (D71), and
  serving the bundle from the `circular` binary

The native desktop app is deferred (D100). Everything here is plain gpui except one platform
module, so the desktop app later is mostly a new `main`, as metor-ci found. The board is plan 08,
the Gantt plans 09 and 10, comments and cycles plan 11.

## 1. Shape

```
crates/
  circular-ui/        the app: platform-neutral gpui, plus `platform` (wasm or in-memory)
    src/
      lib.rs          init, run(cx)
      platform.rs     location, history, localStorage, sessionStorage, title, open(url)
      session.rs      the signed-in client, sign-in handoff, expiry
      route.rs        Route ⇄ path
      app.rs          Root: frame, sidebar, banner, overlays, key dispatch
      workspace.rs    one live workspace: Replica + Pending + the watch task
      keys.rs         single-key actions and G chords
      palette.rs      the ⌘K command set
      views/          sign_in, setup, list, peek, issue, create, settings, pickers, common
  circular-web/       the wasm entry and index.html
```

`circular-ui` follows metor-ci's `metor-ci-web` closely (D32): a `Root` view, `navigate(route,
cx)`, a `Session` global, pure reducers tested natively, and a `platform` module whose native
half is an in-memory fake for tests. It differs in two ways. State is one `Replica` per open
workspace rather than a store per query, because the snapshot already holds the whole workspace
(plan 04). And the crate split follows D50, so `circular-desktop` can later reuse
`circular-ui` unchanged.

### 1.1 Dependencies (D97)

| Dependency | Pin |
| --- | --- |
| Rust | 1.100.0 for the whole workspace (from 1.98) |
| gpui, gpui_platform | `metor-io/gpui` rev `2f9c11f7…`, gpui 0.3.0; `gpui_platform` without default features, so wasm stays single-threaded on stable |
| metor-gpui | `metor-io/metor` branch `sphw/circular-widgets`, cut from `sphw/official-gpui` (`ec690bff`), pinned by rev |
| `[patch.crates-io]` | gpui, calloop and khronos-egl as metor-ci's `official-gpui` branch has them |
| wasm-bindgen | 0.2.130 (the CLI version must match), web-sys, js-sys, wasm-bindgen-futures |

These are metor-ci's `official-gpui` pins, so the two apps share one gpui. When metor-ci merges
that branch, Circular's revs move with it.

### 1.2 metor-gpui additions (D98)

Built generically on `sphw/circular-widgets`, with metor-gpui's theme and metrics, and pinned
by rev here. Each has a gallery entry in metor-gpui's `web_gallery` example.

| Widget | What it is |
| --- | --- |
| `Palette` | A filtered command list in a `menu_card` over a scrim: a `TextField`, sections, fuzzy match with highlighted runs, j/k/↑/↓ and Enter, a trailing hint per row (a shortcut or a value). The host supplies items and handles the pick. |
| `Picker` | The same list anchored to an element or opened at a point, for single or multiple choice: leading icon or swatch, a check column for multi-select, a "no matches" row, and an optional async source so items can arrive after a lookup. Status, priority, assignee, labels, milestone, cycle, estimate, repo and parent all use it. |
| `DatePicker` | A month grid with keyboard movement, today, and "clear". Inclusive calendar days (D49). |
| `Avatar` | A round avatar with initials on a tone from the login's hash. Images come later (§11). |
| `Toast` | A stack in a corner: a tone, a message, an optional action ("Undo", "Retry", "Open"), auto-dismiss or sticky. |
| `Tabs` | Horizontal segmented tabs, for "Active / Backlog / All" and settings sections. |

The chord module's `Transient` already covers the `G` which-key popup (§7).

## 2. Workspace slugs (D99)

A workspace gains a URL slug:

```rust
pub struct Workspace {
    // …
    /// Its URL name: lowercase letters, digits and dashes, 2–40 characters, unique on the
    /// server, not a reserved word.
    pub slug: String,
    /// Slugs it had before, newest first, so old links still resolve.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub former_slugs: Vec<String>,
}
```

- **Creating:** `CreateWorkspace.slug` is optional. Without it the server derives one from the
  name, adding `-2`, `-3`… on collision.
- **Renaming:** `UpdateWorkspace.slug` (admins). The old slug moves to the front of
  `former_slugs`.
- **Uniqueness:** a unique expression index on `payload->>'slug'` for workspaces. A new slug may
  not equal another workspace's current slug. It may equal someone's former slug, which that
  workspace then loses (current slugs win).
- **Reserved:** `api`, `auth`, `github`, `healthz`, `settings`, `setup`, `sign-in`, `assets`,
  and anything starting with `ws_`.
- **The migration** backfills slugs from names for existing workspaces.
- **On the wire:** `MeWorkspace` gains `slug` and `former_slugs`, so the GUI resolves a path's
  slug from `/me` with no new route. API paths keep workspace ids.
- **Codes:** 1018 `slug_invalid` (422) and 1019 `slug_taken` (409).

## 3. Server pieces

### 3.1 Live picker lookups (D71)

Pickers list what is mirrored first, then ask GitHub for the rest. The server proxies these
with **the caller's own token** (gap-fill 1). Nothing is stored. Choosing an item writes it,
and the write's refetch mirrors it (plan 05 §1).

```
GET /api/v1/workspaces/{ws}/lookup/repos?q=                  repos the installation reaches
GET /api/v1/workspaces/{ws}/lookup/repos/{repo}/labels?q=
GET /api/v1/workspaces/{ws}/lookup/repos/{repo}/milestones?q=
GET /api/v1/workspaces/{ws}/lookup/repos/{repo}/assignees?q=
GET /api/v1/workspaces/{ws}/lookup/issues?q=                 issues outside the Project, for parent and relations
```

- Each returns up to 50 items, in the same shapes as the mirrored kinds but without ids
  Circular doesn't have. Repos come with node ids, so they can go straight into a create.
- Operation `read`. Results are cached in memory for 60s per user and query, so typing in a
  picker doesn't spend rate limit on every keystroke.
- Each lookup is one GraphQL query in `circular-github::queries`.

### 3.2 Serving the bundle

As metor-ci D66:
- `circular serve` serves the GUI from `/`, on the same origin as `/api/v1`.
- The `circular` binary's `web` feature embeds `dist/` with rust-embed. Without it, `/` serves
  a short "GUI not built" page.
- Precompressed `.br`/`.gz` files are chosen by `Accept-Encoding`. Hashed names are
  `immutable`, and `index.html` is `no-cache`.
- Any path that isn't `/api`, `/auth`, `/github` or `/healthz` and has no extension serves
  `index.html`.
- Sign-in's `return_to` for the web is the path the user was on (plan 03).

## 4. App frame

### 4.1 Startup and sign-in

1. `circular_web::start` calls `circular_ui::run`. It initializes metor-gpui and loads settings
   from `localStorage`, then opens one full-window view, `Root`.
2. **Handoff:** if the URL carries `?code=` (plan 03's return), the GUI exchanges it at
   `POST /auth/exchange` with the PKCE verifier it saved in `sessionStorage` before leaving.
   It stores the session in `localStorage` (`circular.session`) and replaces the URL without
   the code. `?error=CIR-…&message=` shows on the sign-in page.
3. **Signed out:** the sign-in page has one button, "Sign in with GitHub". It makes a verifier,
   saves it and the current path, and goes to `/auth/github/login?return_to=…&challenge=…`.
4. **Signed in:** `GET /me` gives the user and their workspaces.
   - The route's slug picks the workspace. A former slug redirects to the current one.
   - `/` opens the last workspace used (`localStorage`), else the first.
   - With no workspaces, server admins see setup (§9.3) and others see "you aren't in a
     workspace yet".
5. **Expiry:** any `session_ended` or 401 signs out (as metor-ci's `Session::expire`). The page
   keeps the route, so signing back in returns to it.

### 4.2 Live workspace

`WorkspaceState` is an entity holding one open workspace:

- `replica: Replica`, `pending: Pending` (the overlay), and `me: UserId`
- `status: Loading | Live | Reconnecting | Resyncing`
- `_feed: Task<()>`, the loop below

The feed runs on the foreground executor (wasm is single-threaded):
1. Load `snapshot` into a new `Replica`.
2. `watch(ws, Some(replica.version))`. Apply each frame, then `pending.reconcile(&replica)`,
   and notify.
3. A dropped socket sets `Reconnecting`, and the client's `Watch` resumes by itself.
   `ResyncRequired` loads a fresh snapshot and keeps `pending`.
4. `status` drives a metor-gpui `Banner`: "Reconnecting…" or "Catching up…".

Only the current workspace is live. Switching workspaces drops the old entity and its socket.
Issue bodies and comments come through `Watch::open`/`close` as the peek and issue page show
them (plan 04 §5.4).

### 4.3 Frame

The layout is Linear's:
- a **sidebar** on the left: the workspace switcher at the top, then the views, then settings
- a **banner** row
- the **page**

The sidebar is metor-gpui `side_tabs` and is resizable. `[` collapses it to the icon rail, and
its width is kept in settings.

| Sidebar item | Route | Plan |
| --- | --- | --- |
| My issues | `/{slug}/my-issues` | 07 |
| Issues | `/{slug}/issues` | 07 |
| Board | `/{slug}/board` | 08 (shown disabled) |
| Cycles | `/{slug}/cycles` | 11 (shown disabled) |
| Timeline | `/{slug}/timeline` | 10 (shown disabled) |
| Settings | `/{slug}/settings` | 07 |

### 4.4 Routes

```
/                                       last workspace, else setup or "no workspace"
/sign-in
/setup                                  create a workspace (server admins)
/settings                               account: theme, density, sessions
/{slug}/issues[?q=…&view=…]             all issues; view = active | backlog | all
/{slug}/my-issues[?tab=assigned|created]
/{slug}/issue/{owner}/{repo}/{number}   the issue page
/{slug}/settings[/members|statuses|fields]
```

- `Route` parses from a path and query (`From<&str>`) and renders back (`Display`), as in
  metor-ci, with unit tests both ways.
- Issue paths always carry the owner, so they stay unambiguous. The page shows `repo#123`
  (D26). An issue reached by a repo's former name redirects to its current path.
- The query and view live in the query string. Changing them replaces history rather than
  pushing.
- The peek isn't a route. It sits over whatever is shown, and Back closes it first.
- `platform::set_title` follows the route: "CI-123 Title · Metor", "Issues · Metor".

## 5. The issue list

### 5.1 Rows

One row per item, 36px high, in metor-gpui row styling. It uses gpui's `uniform_list`, so a
50,000-item Project scrolls without laying out every row. Left to right:

- the priority icon
- the key, `repo#123`
- the status icon (category shape, status color)
- the title, with sub-issue progress (`2/5`)
- label pills
- the cycle and the target date, red when overdue and open
- the estimate
- the assignee avatars

Which properties show is a display option (§5.3).

### 5.2 Groups and order

- **Grouping** by status (the default), assignee, priority, repo, cycle, label or none.
  - Status groups follow the workspace's status order, within category order.
  - Groups have headers with counts, fold with a click (remembered), and empty groups hide.
- **Order** within a group: manual (Project position, the default), priority, updated,
  created, target date or estimate.
- **Views:**
  - Active means unstarted and started.
  - Backlog means backlog.
  - All means everything, with done and canceled grouped last.
  - My issues is assigned to me, or created by me.
- **Pure core:** grouping and ordering are a pure function `layout(&Replica, &Resolved, &Display)
  -> Vec<Row>` (`Row::Header` or `Row::Item`), unit-tested natively. It reruns when the replica
  or the query changes. Rows are a flat list, so `uniform_list` indexes them directly.

### 5.3 Display options

The Display button opens a `Picker` with grouping, ordering, "show sub-issues nested",
"show closed in Active", and the property toggles. Choices are remembered per view in
`localStorage`, not on the server, until saved views exist (D9).

### 5.4 Filtering and search

A query field sits above the list. It uses plan 06's language, with key-value chips rendered
inline over the text.

- **As you type:** `Query::parse`, then `resolve` against `replica.context(me, today)`, then
  `layout`. Every keystroke updates the list locally (D94).
- **Errors:** a `QueryError` underlines its range and shows its message under the field. The
  list keeps the last good result.
- **Text:** when the query has text, after 250ms idle the GUI calls `Client::search`. It then
  shows the server's order in a single "Results" group, still filtered locally, so an issue an
  event just moved out of the filters drops out at once. Snippets show under titles, with
  highlights. With `semantic: false` a quiet hint says only words match.
- **Completion:** typing a key offers values from the replica (statuses, labels, users,
  cycles), through the `Picker` anchored to the caret.

### 5.5 Selection and actions

- Selection is the focused row plus a set of marked rows.
- `J`/`K` and ↑/↓ move, and `X` or Shift-click marks, with Shift for a range. `⌘A` marks all
  visible rows, and `Esc` clears.
- `S`, `P`, `A`, `L`, `E` (estimate), `⇧C` (cycle), `⇧D` (target date) and `⇧S` (start date)
  open the matching picker for the selection.
- **One issue:** the edit is `IssuePatch` through `Pending` and `edit_issue` (plan 05 §4).
- **Several issues:** `bulk_edit`. A toast follows the job from `replica.jobs`, with "Retry" on
  failure.
- **Drag to reorder** is plan 08's (the board shares it). Here the manual order only reads.
- **Right-click** opens the same actions in a `menu_card`, plus "Open on GitHub", "Copy link"
  and "Copy `repo#123`".

## 6. Peek and issue page (D22, D23)

`Space` or a click on a row opens the **peek**: a popup centered over the page (D101, which
replaced the original side panel; see the revision notes at the end). `Enter`, or its expand
button, goes to the **issue page**. Both are one view, `IssueView`, sharing one layout.

- **Header:** `repo#123`, Open on GitHub, copy link, and close (peek only).
- **Title:** click to edit, as a single-line `TextField`. Enter saves through `Pending`.
- **Description:**
  - Rendered with metor-gpui `Markdown` by default.
  - `E` or "Edit" switches to a multiline `TextField` over the raw Markdown, without the
    metadata block (plan 05 hides it). `⌘Enter` saves; `Esc` asks before discarding changes.
  - The save is `IssuePatch.body` with the base version, so a conflict (`edit_conflict`) keeps
    your text and shows GitHub's next to it to merge by hand (plan 05 §4.2).
  - The editing state lives in one place, so a live-styled editor can replace it later (D23).
- **Properties:** a column on the right of the issue page, a block under the title in the
  peek. Status, priority, assignees, labels, estimate, cycle, start and target, milestone,
  repo and parent, each opening its picker.
- **Sub-issues:** a nested mini-list using the list's row, with progress and an "Add
  sub-issue" field that creates in place.
- **Relations:** blocked by, blocking, and predecessors with their kinds and lags (D20). Add
  or remove through pickers that search the replica and the `lookup/issues` route.
- **Activity:** `history` (plan 04) as a compact timeline under the description: who changed
  which field, and whether it came from GitHub or Circular. The comments thread joins it in
  plan 11.
- **Navigation:** in the peek, `J`/`K` move the list's focus and the peek follows.

## 7. Keyboard and palette (D48)

Key dispatch runs in one place, `Root::on_key_down`, in this order:

1. A focused `TextField` gets every key except `Esc` and the primary-modifier shortcuts
   (as metor-ci's `views/input.rs`).
2. An open overlay (palette, picker, modal, chord) gets keys next.
3. Global shortcuts:
   - `⌘K` palette, `C` create, `/` focus the query field, `[` sidebar, `?` the shortcut sheet
   - `G` opens a chord `Transient` with `I` issues, `M` my issues, `B` board, `C` cycles,
     `T` timeline, `S` settings, and `W` to switch workspace (a submenu of workspaces)
4. Otherwise the page's `key(..) -> bool`: the list's and the issue view's keys (§5.5, §6).

All bindings live in a table in `keys.rs`: a key, a context, a label and an action. The palette
and the `?` sheet render from it, so they can't drift from what the keys do. Customization comes
later (D48).

**⌘K palette.** On top it shows actions for the current selection or issue, then navigation,
then the workspaces to switch to, then create. Typing filters all of them. Typing that matches
no command searches issues: titles fuzzy-matched in the replica at once, and `Client::search`
results after 250ms. A `repo#123` jumps to that issue.

## 8. Creating issues

`C`, a "+" in the sidebar, or "Create issue" in the palette opens a `Modal`:

- the repo, preselected to the last used, from mirrored repos plus `lookup/repos`
- the title and description
- the properties strip: status (defaulting to the current group's, or the first unstarted),
  priority, assignees, labels, estimate, cycle, dates and parent
- "Create more", which keeps the modal open
- `⌘Enter` creates through `create_issue` (plan 05 §5), and a toast offers "Open"

In a group or under a parent, the modal starts with that group's value or that parent.

## 9. Settings and setup

### 9.1 Account (`/settings`)

- **Theme:** every metor-gpui palette, with DARK as the default, and density.
- **Timestamps:** relative or absolute.
- **Sessions:** `me/sessions` with "Sign out" each and "Sign out everywhere else".

All of it is kept in `localStorage`.

### 9.2 Workspace (`/{slug}/settings`)

Admin-only parts are read-only for members.

- **General:** name, slug (§2), estimate scale, and the repos whose new issues are auto-added.
- **Members:** the members and admins teams (`set_teams`), invites, and the member list with
  each member's source. The D29 notice sits in this section: members see every issue in the
  Project, private repos included.
- **Statuses:** each Status option's category, and the default done status (D7).
- **Fields:** the role mapping and `create_fields` for unmapped roles. Workflow warnings come
  from `workflows` (D43).

### 9.3 Setup (`/setup`)

For server admins:
1. Enter an organization and a Project number. `find_project` returns the candidate mapping
   and statuses.
2. Review the mapping, the status categories and the fields to create.
3. Name and slug the workspace, then create it (`create_workspace`).

Then it opens the new workspace. The list shows "Syncing…" until the snapshot is complete.

## 10. Build

As metor-ci (D66):

- **`just web`:**
  1. `cargo build -p circular-web --target wasm32-unknown-unknown --profile wasm-release`
  2. `wasm-bindgen --target web`
  3. `wasm-opt -Oz`
  4. content-hashed names substituted into `index.html`
  5. `.br`/`.gz` copies, all into `dist/`
- **`just build-web`:** builds the binary with `--features web`.
- **Profile** `wasm-release`: `opt-level = "z"`, fat LTO, one codegen unit.
- **Nix:**
  - `packages.circular-web` builds `dist/`.
  - `packages.circular` gains the `web` feature, with `CIRCULAR_WEB_DIST` pointing at it.
  - The container (plan 06) carries both.
  - The dev shell adds wasm-bindgen-cli 0.2.130, binaryen and brotli.
- **`just check`:** adds a wasm32 check of `circular-ui` and `circular-web`.
- **`index.html`:** a full-page canvas on the theme's background with a "Loading…" text, as
  metor-ci's.

## 11. Gap-fills (flag any you disagree with)

1. **Lookups use the caller's GitHub token.** Pickers then show what the user can see and
   assign. GitHub would refuse the write otherwise, and each user's rate budget pays for their
   own typing. The installation token is the alternative, which would list things the user
   can't then write.
2. **Avatars are initials for now.** Loading `avatar_url` images in gpui_web, and their cache
   and CORS behaviour, is checked during implementation. Images are added if it works and
   noted if not.
3. **No local cache of the replica.** Every start loads a snapshot. Persisting it in IndexedDB
   for an instant start is a later plan.
4. **Fonts ship as metor-gpui has them.** The bundle size is measured and recorded, and the
   open question stays open (00-overview open question 3).
5. **Display options are per browser,** until saved views (D9).
6. **Only the current workspace is live.**
7. **The peek is not a route.**
8. **Sub-issues show nested under their parent only when the option is on.** By default
   they're rows like any other, with the parent's key beside the title.
9. **The activity timeline reads `history` on open, then follows the replica.** Field changes
   from the watch append live. No separate activity stream.

## 12. Tests

- **Pure:** `Route` round trips, including former slugs and paths with an owner. `layout` for
  every grouping and order. The key table's conflicts (no key bound twice in one context).
  Slug validation and derivation.
- **Server:** `db_api_slug_*` covers create, derive, rename, former-slug lookup, reserved words
  and collisions. `db_api_lookup_*` runs over `FakeGitHub`, which gains the lookup queries,
  and checks the cache.
- **GUI:** gpui `TestAppContext` tests over the real API and `FakeGitHub`, as metor-ci's
  harness: a `spawn_blocking` thread entering the runtime. Names start with `db_ui_`, serial.
  - sign-in handoff and expiry
  - the list renders the snapshot, and a webhook change moves a row
  - the query field filters locally, and text calls search
  - `S` on a row edits optimistically, then confirms
  - a failed edit rolls back with a toast
  - a bulk edit's toast follows its job
  - peek, then Enter to the page, then Back
  - a description conflict keeps the user's text
  - `G I` and ⌘K navigation
  - the reconnecting banner
  - a former slug redirects
- **Browser:** headless Chromium can't run gpui_web's wgpu (metor-ci plan 06 §8). A manual
  pass in a real browser closes the plan, recorded in the implementation notes.

## 13. Implementation steps

1. **Toolchain and pins:** move to Rust 1.100 and gpui 0.3, and add the pins and patches
   (§1.1). The existing crates still pass `just check` and `just test`.
2. **Slugs** (§2): model, migration, API, codes, tests.
3. **Lookups** (§3.1) and their `FakeGitHub` queries.
4. **metor-gpui** `sphw/circular-widgets`: `Palette`, `Picker`, `DatePicker`, `Avatar`,
   `Toast` and `Tabs`, each in the gallery. Pin the rev.
5. **`circular-ui` frame:** platform, session and sign-in, routes, `Root`, the sidebar, and
   the live `WorkspaceState` with the banner. Then `circular-web`, `just web`, and serving
   (§3.2).
6. **The list:** `layout`, rows, groups, display options, query field and search, selection
   and actions.
7. **`IssueView`** as peek and page, and create.
8. **Keyboard:** the key table, chords, the palette and the `?` sheet.
9. **Settings and setup.**
10. **Nix and the container:** `packages.circular-web` and `--features web`. Then tests, the
    manual browser pass, and docs (implementation notes, CLAUDE.md).

## 14. Acceptance criteria

- A server admin signs in on a fresh server, creates a workspace from a Project, and sees its
  issues in the list.
- A member filters with the query language and the list updates on each keystroke. Text
  queries return ranked results with snippets.
- Status, priority, assignee, labels, estimate, cycle and dates change from the keyboard on one
  issue or many. The change shows at once and settles when GitHub confirms, or rolls back
  with a message.
- A change made on GitHub appears in an open list and an open peek without a reload. A dropped
  connection shows the banner and recovers.
- Issue URLs survive a reload and a workspace slug rename.
- `just check` (including wasm32 for the GUI crates) and `just test` pass. The bundle size is
  recorded.

## Implementation notes

1. **Step 1: toolchain and pins.** The workspace is on Rust 1.100. gpui (`metor-io/gpui`
   `2f9c11f7`), metor-gpui (`ec690bff`, metor's `sphw/official-gpui`) and the `[patch.crates-io]`
   entries match metor-ci's `official-gpui` branch. `gpui_platform` and the workspace entry for
   `circular-ui` join with `circular-web` in step 5, since cargo 1.100 warns about unused
   dependencies; until then the calloop and khronos-egl patches warn as unused. A skeleton
   `circular-ui` (`init` only) proves the pins build natively and for wasm, and `just check`
   checks it for wasm32.
   - Clippy 1.100 flags `result_large_err`. The client's `Error::Api` now boxes its `ApiError`,
     and the hub's `Stop` boxes `Fatal` and `Failed`.
   - Cargo 1.100 moved test binaries (metor-ci's runner tests needed a fix); nothing here looks
     binaries up, so nothing changed.
2. **Step 2: slugs.** `circular_types::Slug` is a validated newtype (`TryFrom<String>`,
   `FromStr`, `Slug::from_name`, `with_suffix`), checked when read off the wire. The API takes
   `Slug`s, so a malformed slug in a body is a body error; `slug_invalid` is `SlugError`'s code,
   for the GUI's own checks. Reserved slugs also include anything starting with `ws-`.
   - **No backfill in the migration.** A SQL backfill would write `objects` outside `Tx`, with
     no version or event. The migration only adds the unique index (over workspaces that have a
     slug); `Workspace.slug` defaults to empty for old payloads, and `http::backfill_slugs` gives
     each such workspace a slug through `Tx` when `circular serve` starts.
   - `claim_slug` runs in the create or update transaction. A derived slug avoids current and
     former slugs; a wanted one may take another workspace's former slug, which that workspace
     loses in the same transaction. A unique-index race reads as `slug_taken`.
   - Tests: `wire.rs` (golden and `slugs`), `tests/slugs.rs` (create, derive, rename, takeover,
     members refused, backfill through `Tx` and idempotent).
   - `db_api_retention` was flaky: it prunes up to the head, and the hub's head can trail it
     while other databases in the cluster hold transactions open. It now waits for a snapshot
     past the watermark. `db_api_watch`'s re-apply assertion prints the frame if it ever fails
     again (it failed once in about 17 full runs after the tombstone fix, with no message).
3. **Step 3: lookups.** `circular-github` gains `LookupLabels`, `LookupMilestones` and
   `LookupAssignees` (user token, `node(id:)` on the repo, `query: $q`, first 50), `LookupIssues`
   (user token, `search(type: ISSUE)` with `org:<Project owner> is:issue`), and the REST
   `installation/repositories` shape. `FakeGitHub` answers all of them.
   - **Repos use the installation, not the caller's token.** Only repos the App reaches can hold
     Circular's issues, so that list is the right one to offer; it's read in pages of 100 (up
     to 1,000), archived repos dropped, filtered by `owner/name`. Gap-fill 1 holds for the rest.
   - Results are small `Found*` types in `circular_types::api`, not mirrored kinds: a lookup
     has no version, and an issue from a search has none of `IssueHead`'s detail.
   - `http::lookup::LookupCache` keeps answers for 60s per (user, lookup, query), as JSON, and
     drops expired ones on each access. `AppState.lookups` holds it.
   - Client: `lookup_repos`, `lookup_labels`, `lookup_milestones`, `lookup_assignees`,
     `lookup_issues`. Test: `tests/lookup.rs`.
4. **Step 4: metor-gpui widgets.** Branch `sphw/circular-widgets` in a worktree at
   `~/code/metor-circular-widgets`, cut from `origin/sphw/official-gpui` (b42cc038, a little
   past the ec690bff pin). Pushed, and the workspace pins `metor-gpui` to its rev
   (c59b2416).
   - **`Toast` already existed** on that base (`Toasts`, failures sticky, four at most), so it
     needed nothing.
   - **`fuzzy::FuzzyMatch`**: in-order, case-insensitive matching that prefers word starts and
     runs, unless a word start would strand the rest of the query. Byte positions for
     highlighting.
   - **`Picker`** (an entity): a text field over a virtualized list of `PickerItem`s grouped by
     section, ranked within each section. Single choice emits `Picked`; `.multiple()` toggles
     and stays open. `QueryChanged` lets the host run lookups and `set_items` keeps the
     highlight; `set_loading` shows "Searching…". ↑↓, ctrl-n/p, page keys, Enter, Escape.
   - **`Palette`**: a `Picker` centered over a scrim, so the palette and every picker are one
     widget (§8).
   - **`DatePicker`** (an entity): a Monday-first month grid; arrows, page keys, Home, Enter,
     Backspace clears, and typed `2026-12-31` or `12/31` picks without walking the grid.
   - **`Avatar`**: initials on a theme line color chosen by FNV-1a of the lowercased name,
     with the image drawn over them when it loads.
   - **`Tabs`**: an underlined row with optional counts, for `PageHeader::tabs`.
   - The web gallery has a Pickers page and a command palette.
   - Metor's flake can't provide Rust 1.100 yet (its rust-overlay lock is older), so the branch
     is built and tested in Circular's dev shell. Its tests need `gpui_platform`'s native font
     and windowing libraries, which that shell lacks; they were run with those added by
     `nix shell` (70 pass). Clippy and a wasm check are clean.
5. **Step 5: frame, web entry, serving.**
   - `circular-ui`: `platform` (as metor-ci's, plus `sessionStorage` as `Store::Tab` and Web
     Crypto randomness), `settings`, `route`, `session`, `workspace`, `app` (`Root`,
     `navigate`) and `views` (sign-in, sidebar, and plain pages for the routes later steps
     fill in).
   - **Sign-in** keeps the PKCE verifier in `sessionStorage`, so a sign-in started in one tab
     can't be finished in another; the server's return path is the page the user was on. A
     handoff whose verifier is missing says so on the sign-in page.
   - **Former slugs** redirect with `replace` once `/me` has loaded. An unknown slug shows a
     message rather than a 404 page, since it may be a workspace the user isn't in.
   - **`circular-web`** is the wasm binary only; it depends on `circular-ui` for wasm alone,
     so native workspace builds don't warn about an unused dependency.
   - **Serving** is metor-ci's `web.rs`, as a method `WebAssets::respond` so its tests need no
     database. Reserved prefixes are `/api`, `/auth`, `/github` and `/healthz`; reserved
     misses answer with the API's `not_found` error, other misses as metor-ci.
     `db_api_errors` now checks `/auth/nope`, since `/nope` is a GUI route.
   - `unicode-properties` is locked to 0.1.3: `gpui_platform_web` pins it exactly.
   - The bundle is 23.8 MB of wasm, 10.1 MB gzipped and 5.2 MB with brotli (gap-fill 4),
     measured at step 10 with byte counts. An earlier 11 MB figure came from `du`, which
     reports compressed disk usage on ZFS.
   - **GUI tests** live in `circular-server/tests/ui.rs` beside the `support` harness rather
     than in `circular-ui`, which would need the harness exported. They are `db_ui_` and run in
     the serial `api` group. `Session::with_client` builds a signed-in session for them.
6. **Step 6: the list.** `layout` (pure, unit-tested) and `views::list::IssueList`.
   - **Grouping by assignee or label uses the first** (by login, by name), so each issue is one
     row and `uniform_list` indexes rows directly. Linear repeats an issue under every group;
     that can come with saved views.
   - **No status** counts as backlog when open and done when closed, so the board's unsorted
     column shows in Backlog and All rather than nowhere.
   - Status groups fold by status id, cycle groups by iteration id, so folds survive reordering.
   - **Assignee choices** are the workspace's members plus the targets' current assignees, from
     the replica. `lookup/assignees` joins when the picker learns to look up as you type.
   - **Label choices** are the focused issue's repo's labels: labels belong to a repo, so a
     bulk label edit applies to targets in that repo.
   - **Bulk progress** is a toast when the job is queued and another when it ends, read from
     `replica.jobs`. metor-gpui's toasts have no buttons, so "Retry" isn't there yet.
   - **Not yet:** inline key-value chips and completion in the query field (§5.4). The field
     underlines a query error's range and shows its message under it.
   - Today is UTC (`platform::today`), for overdue marks and date filters.
   - Search results show the snippet inline after the title, since rows are one height.
   - Clicking a row focuses it and asks the root to show it (the peek comes in step 7).
   - GUI test `db_ui_list_edits_filters_and_searches`: an optimistic status edit, a local
     filter, server search, a bulk edit followed to its end, and a refused edit rolling back.
     GUI tests advance the test executor's clock while waiting, so timers fire.
7. **Step 7: the issue view and create.** `views::issue::IssueView` (peek and page),
   `views::create::CreateModal`, and `views::fields`, the property pickers all three share
   through `Values`, the properties of an issue or a draft.
   - **The peek** opens on Space or a click, and Space on the same row closes it. J/K move the
     list's focus and the peek follows. Esc closes it. **It isn't resizable yet:** a fixed
     560px panel.
   - **Key order** in `Root`: the peek or the issue page first (E, S, P, A, L, ⇧C, ⇧D, ⇧S,
     Esc), then the list, then `[` and `C`. E is the description in the issue view and the
     estimate in the list, as §5.6 and §6 say; the issue view's estimate is its properties
     block.
   - **Description:** ⌘Enter saves with the base. On `edit_conflict` the editor keeps your
     text, shows GitHub's above it, and takes GitHub's as the next base. Esc with changes
     asks with a second Esc rather than a dialog.
   - The view reads the full issue (`load_issue`) and its history when it opens, and the
     history again whenever the issue's version moves. It drops the description on close.
   - **Relations:** blocked-by add (a picker over the replica's issues; `lookup/issues` isn't
     used yet) and remove; blocking is read-only; predecessors show kind and lag and can be
     removed. **Adding predecessors** (with kind and lag) waits for the timeline plan.
   - **Sub-issues:** a mini-list with progress, and "Add sub-issue" that creates in the
     parent's repo with `parent` set.
   - **Activity** shows field changes from `history`, newest first, without `position`.
   - **Create:** `C` opens it. The repo starts as the last used (`Settings::last_repo`), the
     status as the first unstarted. ⌘Enter creates; "Create more" keeps it open. The success
     toast names the new issue but has no "Open" button (metor-gpui toasts have none). **Not
     yet:** starting from the focused group's value or the peeked parent, and `lookup/repos`
     for repos the workspace hasn't mirrored.
   - GUI test `db_ui_peek_edit_and_create`: peek and follow, a description conflict and the
     merge, and creating through the modal.
8. **Step 8: keyboard.** `keys::BINDINGS` is the table: key, modifier, scope (Global, List,
   Issue), label and action. The list and the issue view dispatch through `keys::action` into
   `act(Action)`, which the palette calls too, and the `?` sheet renders the table. A unit
   test checks no binding in a scope shadows another.
   - **Order** in `Root::on_key_down`: a focused field or overlay keeps its keys (they never
     reach the root), then the `?` sheet, then global bindings, then the peek or issue page,
     then the list.
   - **The `G` chord** has I issues, M my issues, S settings, A account, and W to switch
     workspace (the first nine, by digit). Board, cycles and timeline join when their plans
     build them.
   - **The palette** lists selection actions (when there is a selection or an open issue),
     create, navigation, other workspaces, then every issue in the replica by title, all
     fuzzy-filtered by metor-gpui's Picker. `repo#123` or `owner/repo#123` adds a jump.
     **No server search in the palette:** the Picker filters every item by its label, so
     hits matching only body text would be hidden. Server search stays in the list's query
     field until the Picker gains an unfiltered item kind (a metor-gpui change).
   - GUI test `db_ui_keys_palette_chord_and_sheet`.
9. **Step 9: settings and setup.** `views::account::AccountPage`,
   `views::workspace_settings::WorkspaceSettingsPage` and `views::setup::SetupPage`, held by
   `Root` while their route shows, so unsaved edits survive redraws. `views::form` has the
   shared pieces: `Form` (a page's text fields, one active), rows, buttons and segmented
   choices.
   - **Account:** theme (every palette in metor-gpui's registry), motion, and timestamps
     (`Settings::absolute_times`; the activity list follows it), all in `localStorage`; the
     sessions list with Sign out each and Sign out everywhere else; Sign out. **Density** isn't
     there: metor-gpui has no density setting yet.
   - **Workspace settings:** General (name, URL name, estimate scale, auto-add repos), Members
     (teams, invites with a role, the member list with each member's sources, removing
     invites, and the D29 notice), Statuses (categories and the default done status), Fields
     (which roles are mapped, creating the missing fields, and GitHub's workflows with a
     warning when any are on). Members see it all read-only.
   - **The field mapping is read-only** in settings: the workspace object doesn't hold the
     Project's field list with names, so remapping waits for a route that lists them.
     Setup shows the names, from `find_project`.
   - A new URL name reloads `/me` (`app::refresh_me`) and replaces the route with the new
     slug; the old one keeps redirecting.
   - **Setup:** look up, review (each role's field, or "a new field will be created", and the
     status categories), name, create. One `create_workspace` call, with `create_fields` for
     the missing roles; then `/me` reloads and the new workspace opens.
   - GUI test `db_ui_setup_and_settings`: setup from a new Project, then a rename in settings.
10. **Step 10: packaging, tests and docs.**
    - **Nix** (done in step 5): `packages.circular-web` runs `just web` through crane;
      `packages.circular` builds with `--features web` and `CIRCULAR_WEB_DIST` pointing at it,
      so the container, which carries `circular`, serves the GUI. `nix build .#circular` was
      run to check it (see below for the bundle size).
    - **Tests:** §12's GUI list is covered by `db_ui_frame_follows_the_workspace`,
      `db_ui_sign_in_and_expiry`, `db_ui_list_edits_filters_and_searches`,
      `db_ui_peek_edit_and_create` (now also Enter to the page and Back, through
      `platform::back`, the in-memory history's Back), `db_ui_keys_palette_chord_and_sheet`
      and `db_ui_setup_and_settings`. **Not covered:** the reconnecting banner (the harness
      can't drop the watch socket yet) and `G I` (the test drives `G M`, the same path).
    - Flat lists show a sub-issue's parent key after its title (gap-fill 8).
    - An issue's description is kept while any view shows it: `WorkspaceState` counts the
      views per issue, so closing the peek doesn't drop what the page shows.
    - **Avatars** go through metor-gpui's `Avatar::url`, gpui's `img`. Whether
      avatars.githubusercontent.com loads in gpui_web (CORS) is for the manual pass
      (gap-fill 2).
    - **The manual browser pass hasn't been done.** This step ran unattended, with no GitHub
      App or browser to drive. It, and acceptance criterion 1 against real GitHub, are the
      open items before the plan closes.
    - `db_api_watch` failed once under load (the nix build running alongside) and passed
      three times alone: a timing flake in the plan 04 test, not a GUI change.
    - **Smoke test of the nix build:** `circular serve` from `nix build .#circular`, against an
      empty database and a dummy App config in polling mode, served `index.html` at `/` and
      at deep routes (`/acme/issues`), the wasm brotli-encoded, `/healthz`, and the sign-in
      redirect to GitHub. A malformed PKCE challenge answers 502 (`signin_failed`, CIR-2005, a
      plan 03 code), where a 400 might fit better: left for review.
    - `just web` now prints sizes from byte counts.

### Revision after the first browser pass (D101, D102)

The first look in a browser (2026-12-12) brought two fixes and a restyle toward metor-ci.

- **Fixes found in the browser:**
  - The snapshot stream panicked under the compression layer, which polls a body again
    after it ends; it is fused now (`db_api_snapshot_compressed`).
  - The browser's WebSocket refused the token as a subprotocol because of its `=` padding;
    the browser strips it and the server pads it back (`unpadded_tokens_verify`).
- **Peek popup (D101):** `Root` draws the peek centered over `theme.scrim()`, in
  `surface_bg` with a 6px radius, a border and `shadow_lg`, as metor-gpui's `Modal` is drawn.
  A mouse-down on the scrim closes it.
- **Issue view (D102, Linear's layout):** both modes share one layout.
  - **Header:** the page shows a breadcrumb (Issues › `repo#n` and the title); the peek
    shows `owner/repo#n`. Both have a "GitHub" text button and icon buttons: copy link
    (`Icon::Link`), show or hide properties (`Icon::RightSideBar`), and, in the peek only,
    expand (`Icon::Maximize`) and close.
  - **Main column:** centered and at most 760px wide. It holds the title at 22px, the
    description (with "Add description…" when empty), sub-issues ("Add sub-issues"),
    relations ("Add blocked by"), then a rule and Activity, each entry with the actor's
    avatar.
  - **Properties column:** 280px on `bg_secondary`, Linear's rows: an icon and the value, or
    "Set priority" and the like, with the field name as a tooltip. Labels have their own
    heading. Hiding it is saved as `properties_collapsed`.
  - metor-gpui has no external-link or copy icon, which is why "Open on GitHub" stays text.
- **Frame:** the root is `bg_primary`, as metor-ci's is. The sidebar has metor-ci's chevron
  toggle: in the header row when expanded, at the foot of the rail when collapsed (`[` as
  before). The collapse isn't animated yet; metor-ci slides it with a `Fade`.
- **Page bars:** metor-ci's 44px bar with the title at 15px. Tabs are `common::selector`,
  metor-ci's `Switch::choice` wrapper, fitted to its labels: the issue views, My issues'
  Assigned/Created and the settings tabs. The settings forms' choices are sliders too, and
  their one-option toggles are switches. metor-gpui's `Tabs` and `PageHeader` are no longer
  used.
- **Lists:** `Display.style` (`ListStyle::Table` by default, or `Cards`) is set by a List/Table
  switch in the page bar and saved with the view's display options.
  - **Table rows:** flat rows on half-strength rules; the focused row is `selection_bg`
    across, with no accent bar.
  - **Cards:** metor-ci's list mode. Each row is a 4px-radius card tinted with its status
    color (fill at 10%, border at 45%); the focused card's border takes the full color.
  - **Group headers:** plain muted text with no fill or rule.
  - **Marking:** while any rows are marked, every row shows a check box.
- **Shapes:**
  - Status icons are rounded-square badges in metor-ci's `state_badge` style: backlog a
    dashed empty square; unstarted Pause, started Play, done Check and canceled Cancel, on
    the status color at 25%.
  - Label swatches are small squares.
  - Avatars are rounded squares, changed in metor-gpui (`9312c6a` on `sphw/circular-widgets`,
    pushed and pinned).

### Second browser pass (D103, D104)

- **Table rows are metor-ci's table.** The Table style is metor-gpui's `Table`, driven by
  `views::table::IssueRows`.
  - It has a header row and a column per shown property (`list::Col`); the title column
    flexes.
  - The focused row is tinted `selection_bg`, and marked rows a dimmer shade.
  - Group headers are rows whose name sits in the title column, as metor-ci's job table
    draws its note rows. A Table delegate can't span columns.
  - Rows and cards now fill the width.
- **The focus is lit only after keys move it** (`IssueList::lit`). A row clicked to open its
  peek isn't left lit when the peek closes, as `:focus-visible` behaves.
- **Text fields let go when a click lands outside them** (`common::release_outside`). This
  covers the list's query, the issue view's title, description and sub-issue fields, and
  the settings forms. The root takes the keys back. The create modal's fields are left
  alone, since a click on its chips is part of filling it in.
- **Local-first writes (D103):**
  - `Pending` holds drafts (`draft`, `created`, `is_draft`, `drafts`). The layout lists
    them, and they show as `repo#…`. A draft can't be peeked, marked or edited, and
    `edit_all` skips it.
  - The create modal closes, or clears with "Create more", without waiting. GitHub's answer
    comes as a toast that names the title on failure, so a failed issue's text survives
    only in that toast.
  - A bulk edit applies the patch to each issue's overlay. When the job finishes, it
    `discard`s them: the job's state arrives on the stream after its issues, so the replica
    holds the new values by then. The "Updating n issues…" toast is gone, since the change
    shows at once.
  - A description save closes the editor at once. A 409 with `details.prose` reopens it
    with your text, GitHub's as the base and beside it, and a toast. If the view has closed
    by then, only the toast is left.
- **The ⌘K palette is metor-panel's (D104).** metor-gpui's `Inspector` (metor `ff546fd1`) is
  the panel's inspector, moved out of metor-panel.
  - `views::palette::rows` builds a `HeaderRow` per section and a `CommandRow` per command.
    An issue row carries its `repo#N` as a tag.
  - Each section header is a provider row (`InspectorRow::query_rows`). When the query names
    an issue (`repo#123`), the header replaces the list with the jump to it. Each header also
    sets the search's placeholder.
  - A command runs a frame after the palette closes, so the inspector's hand-back of focus
    to the root happens first.
  - Every other menu is the inspector too (`views::menu`, metor `617a9496`): the property
    pickers, the repo picker, the "…" properties, "Blocked by", the display options and the
    workspace switcher. `menu::Choice` is the plain data a menu lists; `menu::open` makes
    `CommandRow`s of it, with a leading icon, dot or avatar, a check, and `toggle` rows for
    choices of several. The display options follow the display (`open_live`), since
    picking one grouping unchecks the others. metor-gpui's `Picker` is gone.
  - The workspace switcher is a centered menu now, not a dropdown under the sidebar header.
  - The date picker stays its own menu card, placed where the menus are; inside the
    inspector's view page it would be a card in a card.
  - A menu's close names it (`EntityId`), so a menu opened from another (the "…" chip)
    isn't closed when the first one finishes fading.
- **Sub-issues as Linear shows them.**
  - "Add sub-issues" opens the create draft inline (`CreateModal::inline`): a card with
    the status icon and title, the description, and pill chips for repo, priority,
    assignees and labels. The other properties show as chips once set, behind "…" until
    then. Cancel and Create sit on the right.
  - The draft starts in the parent's repo. Keys are the modal's: Enter moves to the
    description, ⌘Enter creates, Esc cancels. The card closes after creating.
  - Its pickers float over the window, through `deferred`/`anchored`, since the card sits
    in a scrolled page.
  - Lists nest sub-issues under their parent by default (`Display::nested`). A display
    saved before this keeps its choice.
  - A nested row starts with an elbow (`common::elbow`).
  - Progress is a pill with a ring, drawn on a canvas, and the done/total count
    (`common::progress_pill`).
- **Third browser pass.**
  - **Type scale.** Text takes one of four sizes from `views::common`: `TEXT`, `SMALL`,
    `HEADING` and `TITLE`. The issue title and the draft's title edit at their shown size
    (`TextField::font_size`).
  - **Inactive fields.** A field that doesn't have the keys draws without a caret
    (`static_element`).
  - **Nesting.** Nesting is stored under a new key (`nest`), so displays saved flat before
    nesting became the default now nest.
  - **Group headings.** In the table, a group's heading spans every column
    (`TableDelegate::spans`) and is tinted `bg_secondary`.
  - **Menus open at the click.** A menu opened by a click opens there, as metor-panel's
    right-click menus do; one opened from a key is centered. This covers property chips,
    the properties column, Blocked by, the display options and the workspace switcher.
    The date picker follows the same rule.
  - **Picks change the draft directly.** A pick in the create draft applies to it within
    the menu's update, rather than updating the draft again from inside its own update.
- **Inline description, as Linear.**
  - A click in the prose, or E, edits it in place as Markdown source. There is no box and
    no hint line.
  - Leaving the editor saves it, whether by Escape, ⌘Enter or a click elsewhere, and so
    does leaving the title editor. Enter starts a new line.
  - The editor is metor's multiline `TextField` drawn as the input handler. It wraps
    paragraphs at its width and grows with them. Before this it shaped the text as one
    line, so a newline drew as a glyph.
  - The Esc-twice discard is gone: nothing typed is lost.
- **Inline title.** The title edits in place like the description: no box, at its shown
  size and line height (`TITLE_LINE`), and it wraps. Enter, Escape (which cancels) and a
  click elsewhere (which saves) end it. Pasted newlines become spaces.
- **Develop mode.** `just web-dev` builds the GUI with the `wasm-dev` profile into
  `dist-dev/`. The profile uses opt-level 1, no LTO, 256 codegen units and incremental builds.
  There is no wasm-opt, no compression and the file names are fixed, so the server sends them
  uncached. `circular serve --web-dir <dir>` (`CIRCULAR_WEB_DIR`) serves the GUI from that
  directory, read on each request, in place of the embedded bundle. `just dev` builds both
  and serves `.dev/demo`. After `just web-dev`, a reload shows the new GUI without
  restarting the server. A clean build takes about 35 s.
