# Plan 13: Live editing

Plan 13 replaces the description's rendered ↔ source toggle (D23) with the live-styled editor
that D23 and `DESIGN.md` left room for, and makes that editor collaborative:

- **A live-preview Markdown editor.** You type Markdown and it shows with inline formatting.
  Markers stay visible and dimmed (D122), and the idle description uses the same layout, so
  starting an edit moves nothing (D123).
- **Live collaboration on a document.** Every member with it open sees edits as they are
  typed, along with the other editors' cursors and selections in their names and colors. Each
  person has their own undo.
- **A Zed-style operation-based CRDT** in `circular-types`, which builds for wasm (D124). The
  server relays its operations over the workspace socket (D126) and keeps them in Postgres
  (D127, D128).
- **Explicit saves, with a safety net (D129, D130).** A draft is shared live in Circular, and
  reaches GitHub when someone presses Save, as that person. A draft left with no one editing
  for 30 minutes autosaves. Edits made on GitHub meanwhile merge into the draft (D132).
- **Generic over the target.** A document edits a `Target`. This plan builds only
  `Target::IssueBody`. Markdown files in repos, edited through pull requests with Checkpoint as
  their save, are a later plan's `Target::RepoFile` (§11). Nothing here assumes an issue body
  except the `IssueBody` arms of the per-target `match`es.

**Numbering.** The overview's plan index already assigns 11 to comments, cycles and burndown
and 12 to the CLI, so this is plan 13. The decisions are D121–D134 in `00-overview.md`.

## Settled

From the D-log before this plan:

- **GitHub holds the text (D1, D5, `DESIGN.md`).** A session is a shared draft in front of
  the target, not a second home for the text. Every draft is either saved to GitHub or
  autosaved.
- **The metadata block stays out of the editor (D27, D40, D61).** For an issue, the CRDT holds
  only `Issue.prose`, and `MetaState::join` adds the block back when saving. The codec
  invariant `split(join(p, m)) == (p, Valid(m))` is untouched. Files have no block.
- **User-authored writes use the user's token (D3, D41), and GitHub enforces them (D28).**
- **Writes show at once (D103).** Local operations apply before the server sees them. Others
  in Circular see a draft at once; GitHub sees it on save.
- **The GUI rules.** Edit in place; leaving keeps what was typed; a caret only while focused;
  menus are Inspectors; metor's shapes and the type scale (CLAUDE.md, D102).

All fifteen decisions below were settled by the user on 2026-12-13, as D121–D134. Decision 15
was folded into 9.

## Decisions

The options are kept for the record.

1. **Scope. D121, chosen by the user (2026-12-13): (a).**
   - (a) Issue descriptions are live. The comment composer and comment edits use the same
     editor, single-user. Titles stay single-line last-write-wins (D15). Repo files come later
     (§11).
   - (b) Descriptions and titles are both live.
   - (c) Descriptions, titles and comments are all live.

   Collaboration matters for the long shared text. A title is one line, and GitHub limits who
   may edit a comment. (b) would need only a `Target::IssueTitle`.

2. **Marker display. D122, chosen by the user (2026-12-13): (a).**
   - (a) **Shown and dimmed, always.** A marker keeps its place and width, drawn in
     `text_tertiary` (§5.2).
   - (b) Revealed at the caret (Typora, Obsidian).
   - (c) Inline markers hidden (Linear, Notion).

   With (b), text reflows when the caret crosses a span, as it does when a collaborator types
   nearby, which the "nothing moves" rule forbids. With (c), the caret steps over invisible
   characters.

3. **The idle description. D123, chosen by the user (2026-12-13): (a). It amends D23.**
   - (a) The idle description is the editor's `static_element`: the same layout with no
     caret.
   - (b) It stays rendered Markdown with markers hidden, and switches layout on click.

   (b) moves everything on focus. With (a), live drafts also show in the idle view.

4. **The CRDT. D124, chosen by the user (2026-12-13): (a).**
   - (a) **Our own, after Zed** (`circular_types::text`, §4).
   - (b) yrs (MIT): `TextRef`, `StickyIndex`, `UndoManager`, lib0 binary updates.
   - (c) cola (MIT): no text storage, no undo.
   - (d) loro or automerge (MIT): full document CRDTs of 4.6 MB and 3.6 MB of wasm.

   Ingesting a GitHub edit at an older version (§7.3) needs "visible at version V", which
   Zed's design gives directly. Per-user undo works through an undo map. Ops are JSON, and
   documents are small enough for a flat `Vec<Fragment>`. A 10,000-case convergence proptest
   gates step 2. Zed's crates are GPL-3.0-or-later, so only the ideas are borrowed. yrs
   remains the fallback.

5. **Wire format. D125, chosen by the user (2026-12-13): (a).**
   - (a) JSON frames (D82), pinned in `wire.rs`.
   - (b) Binary frames (postcard), which would amend D82.

6. **Transport. D126, chosen by the user (2026-12-13): (a).**
   - (a) **Multiplex the workspace socket** with `Doc*` frames beside `Open` and `Close`.
   - (b) A WebSocket per document.
   - (c) Ops POSTed and fanned out as `events` through the hub.

   The socket is already bidirectional, authorized and reconnecting
   (`circular-client/src/watch.rs`), as Zed's `Peer` is. (c) is ruled out by decision 7's
   reasons.

7. **Where documents live. D127, chosen by the user (2026-12-13).**
   - **A `doc` object** (`doc_<ULID>`, plan 01 §2) per target, written only through `Tx`
     (§6.1). It holds:
     - the session state: epoch, the version GitHub holds, dirty-since, unsaved contributors,
       and the save lease and error
     - who is editing: replica assignments, each with user and writer flag
     - the save records

     Its events reach every client through the watch, so the replica knows which documents
     have drafts, who is editing them and who wrote what is unsaved (§8).
   - **One side table, `doc_ops`.** It is the append-only edit log beside its object, as
     `events` sits beside `objects`, plus one snapshot row per epoch (§6.2).

   **Storage-rule amendment:** *"A live document's unsaved edits are kept in `doc_ops` until
   someone saves them to GitHub, or the idle autosave does."* Because saving is explicit
   (decision 9), this is wider than D111's exception. A draft can live as long as people keep
   working on it, plus 30 minutes once they stop. It is still bounded: every draft reaches
   GitHub by a save or the autosave, and §8 shows every member that it exists.

   **Why the edit log can't be objects:**
   - **Cost per write.** Every `Tx` write takes `nextval` from the global sequence and appends
     an `events` row. At typing rate, that means a sequence tick and an event per keystroke
     batch.
   - **Latency.** Events reach streams only once the hub's horizon passes them. A write waits
     up to `PENDING_TICK` (250 ms, `hub/listener.rs`), and longer behind an open transaction.
   - **Fan-out.** Events go to every stream whose replica holds the issue: every member of
     every workspace holding it (D55), not the two people typing.
   - **Shape.** An object is current state, replaced whole. An edit log is append-only and
     ordered.
   - **Retention.** `events` keeps 7 days (D86). Keystrokes would sit in the feed for a week.

   The `doc` object changes at human speed: joins, leaves, a contributor's first unsaved edit,
   saves. That is what `objects` is for.

8. **Fan-out across instances. D128, chosen by the user (2026-12-13): (a).**
   - (a) **Postgres.**
     - Each batch is one `INSERT` into `doc_ops`, ordered by §6.2's advisory lock.
     - The commit sends `NOTIFY circular_docs '{doc}:{seq}'`.
     - Each instance keeps one `LISTEN`.
     - Peers on the same instance get the batch from memory at commit.
   - (b) One owner instance per document, with forwarding over HTTP.
   - (c) Polling `doc_ops`.

   Five typists batched at 50 ms make at most about 100 inserts a second, well within reach of
   NOTIFY. Postgres is already the queue for webhooks and jobs (D45, D68).

9. **When text reaches GitHub. D129: the user chose explicit save with a safety net, for
   issues and files alike.** This replaces the debounced flush recommended earlier, and the
   former decision 15, the checkpoint interval for files.
   - **Save.** ⌘S, or the Save button in the description's header row, writes the draft to
     GitHub as the person who pressed it. A repo file's equivalent is Checkpoint (§11).
   - **The safety net.** A document with unsaved edits and no participants for
     `[server.live] autosave_idle` (30 minutes by default) autosaves under decision 10's
     fallback chain. A draft that people are still in is never saved behind their backs.
   - **Visible drafts.** "Unsaved changes by Ana and Ben" shows on rows and in the header for
     every member, from the `doc` object (§8).
   - **Considered and set aside:**
     - a save 10 s after typing settles, plus on last leave
     - a save only on last leave
     - saving every few seconds

     All three made GitHub's revisions accidental. With explicit saves, each revision in
     GitHub's edit history is deliberate and named. The cost is that github.com shows the old
     text until someone saves (§8), and that drafts live longer in Circular (decision 7).

10. **Save identity and attribution. D130, chosen by the user (2026-12-13).**
    - **A Save is authored by its presser.** For an issue it is a body update under the
      presser's token. For a file, the presser is the committer, with `Co-authored-by:`
      trailers for the other contributors since the last save.
    - **An autosave** uses the latest contributor's token: the newest op in the unsaved range,
      then the next newest, and so on. It is recorded as an autosave.
    - **Every contributor** is recorded in the `doc` object's `saves`. The activity shows
      "Ana saved Ben's and Cy's edits" or "autosaved edits by Ben".
    - **Considered:** the session starter's token, and the installation token. The second
      breaks D41 and, with decision 11, would let non-writers write through the App.

11. **Who may type. D131, chosen by the user (2026-12-13): (a).**
    - (a) **Only verified writers.**
      - A member joins read-only.
      - They become a writer once GitHub confirms, with their own token, that they can write
        the target: `viewerCanUpdate` for an issue, push access for a file.
      - The check is cached per (user, repo) for 10 minutes.
    - (b) Any member types, and the save uses any token that works.

    Under (b), a member who reads a private repo only through Circular (D29) could have text
    written under a colleague's name. Saving needs the same check: only a writer can press
    Save.

12. **Edits made on GitHub during a session. D132, chosen by the user (2026-12-13): (a). It
    amends D89 for live documents.**
    - (a) **Merge.** GitHub's new text is diffed against the text GitHub last held and
      applied as replica-0 ops at that version (§7.3). An unsaved draft keeps its changes,
      and GitHub's arrive beside them.
    - (b) Keep D89: refuse on save, and merge by hand.

    Overlapping edits to one sentence can interleave, but they stay visible and undoable. D89
    still covers non-live `PATCH` body edits.

13. **The widget's home. D133, chosen by the user (2026-12-13): (a).**
    - (a) **metor-gpui**: `editor::Editor` and `markdown::Highlighter`.
    - (b) `circular-ui`.

14. **Heading sizes. D134, chosen by the user (2026-12-13): (a).**
    - (a) Add `H1 = 18` and `H2 = 16`. `H3` uses `HEADING`, and `H4`–`H6` use `TEXT`,
      semibold.
    - (b) Use the existing scale only.

15. **The checkpoint interval for repo files.** Folded into decision 9 (D129): a Checkpoint is
    explicit, as Save is. The idle autosave is the only automatic commit.

## 1. Shape

```
circular-types   text (the CRDT), live (Target, GithubVersion, the Doc spec, wire frames), codes
circular-server  live (sessions, relay, doc_ops, snapshots, sinks, ingest, autosave), the save route, hooks
circular-client  live::LiveDoc (local replica, outbox, rejoin), frames on Watch, save(), docs in the Replica
circular-ui      views::description (the host: CRDT ↔ editor, presence, undo, Save), marks on rows
metor-gpui       editor::Editor, markdown::Highlighter (D133)
```

## 2. Zed: what we borrow and what we don't

These come from Zed's source (`zed-industries/zed`, read at commit `7257a97`) and the post
"How CRDTs make multiplayer text editing part of Zed's DNA" (Sobo, 2022). They are ideas, not
code: the crates are GPL-3.0-or-later (D124).

**Borrowed:**

| Zed | Where | Here |
| --- | --- | --- |
| Inserted text is immutable. A position is (insertion id, offset), and an id is (replica, Lamport). | `crates/text/src/text.rs` `Fragment`, `InsertionFragment`; the blog | `text::Fragment`, `text::Anchor` (§4) |
| Concurrent inserts at one spot are ordered by Lamport descending, with the replica breaking ties. | `apply_remote_edit` | the same rule |
| Deletes carry a version vector. | `EditOperation.version` | `Op::Edit.version` |
| Undo is a map from op id to count; odd means undone. Each user undoes their own transactions. | `undo_map.rs`, `History`, `UndoOperation.counts` | `text::UndoMap`, `Op::Undo` |
| Ops wait until their version has been observed, and applying an op twice does nothing. | `deferred_ops`, `can_apply_op` | `Doc::apply` |
| Lamport clocks, a `Global` version vector, and replica ids handed out by the server. | `crates/clock/src/clock.rs` | `text::Version`, `text::Lamport` |
| Ops keyed `(buffer, epoch, lamport, replica)`, inserted `ON CONFLICT DO NOTHING`, with metadata in rows beside them. | collab `buffer_operations`, `buffers`, `channel_buffer_collaborators` | `doc_ops`; the `doc` object |
| **Snapshot plus epoch bump:** when the last collaborator leaves, the epoch is replayed into text and a new epoch starts from it. | `leave_channel_buffer_internal` → `snapshot_channel_buffer`, `buffer_snapshots` | §6.3: a snapshot row starts the new epoch |
| Rejoin sends `{epoch, version}`. The server sends what the client lacks, and the client re-sends its offline ops. | `rejoin_channel_buffers`, `channel_store.rs` | `DocJoin { since }` (§3.3) |
| A dead server's collaborators are cleared. | `clear_stale_channel_buffer_collaborators` | instance locks (§6.4) |
| Selections are relayed, never persisted, and colors come from a participant index. | `UpdateSelections`, `players().color_for_participant` | `DocPresence` (§8) |

**Not borrowed:**

- **SumTree and rope.** Our documents are kilobytes, so a `Vec<Fragment>` is enough, and
  `gpui_sum_tree` (Apache-2.0) stays available if profiling disagrees.
- **`FullOffset` ranges at a version.** Ours are located by anchors.
- **Tombstones kept forever.** Ours last one epoch.
- **Dropping a buffer whose epoch moved.** We rebase the client's offline work with a
  three-way merge (§3.3).
- **Host authority and protobuf.**
- **tree-sitter-markdown.** It is C, and wasm makes that hard.

## 3. Wire (`circular_types::live`)

### 3.1 Identity

```rust
pub enum Target {
    IssueBody { issue: IssueId },
    /// Later (§11); refused by this plan's server.
    RepoFile { repo: RepoId, branch: String, path: String },
}
/// What GitHub holds for a target, opaque to everything but its sink.
pub enum GithubVersion {
    /// SHA-256 of the prose. `updatedAt` also moves on label and title changes.
    IssueBody { prose_sha256: String },
    RepoFile { commit: String, blob: String },
}
```

- **Documents.** A **document** is a `doc` object (`DocId`, `doc_<ULID>`), unique per target.
  Its log is divided into **epochs** (`u32`). An epoch starts when a session starts from
  GitHub's text, or at a snapshot (§6.3).
- **Replicas** are `u16`.
  - `0` is GitHub: the text GitHub holds, and ingested edits.
  - `1` is the snapshot: a draft carried into a new epoch.
  - `2…` are handed out per (document, epoch) at join and recorded in the object.
- **Clocks.** `Lamport { value: u32, replica: u16 }`, and a `Version` vector of
  `(replica, value)`.

### 3.2 Frames and the save route

```rust
// ClientFrame, beside Open and Close.
DocJoin { target: Target, since: Option<DocCursor> },   // DocCursor { doc, epoch, seq }
DocOps { doc: DocId, epoch: u32, ops: Vec<Op> },         // one batch, ≤ 64 KiB
DocPresence { doc: DocId, epoch: u32, presence: Presence },
DocLeave { doc: DocId },

// WatchFrame. None of these move the seq cursor.
DocState { doc, epoch, replica: u16, ops: Vec<Op>, seq: u64 },  // the epoch's ops, seq 0 first
DocOps { doc, epoch, seq: u64, ops: Vec<Op> },
DocAck { doc, epoch, seq: u64, through: Lamport, hash: Option<u64> },
DocPresence { doc, replica: u16, presence: Presence },
DocClosed { doc, epoch, reason: CloseReason },   // Ended | Snapshot | Forbidden | TooLarge | Diverged

pub enum Op {
    Edit { id: Lamport, version: Version, deletes: Vec<Span>, after: Option<Anchor>, text: String },
    Undo { id: Lamport, version: Version, counts: Vec<(Lamport, u32)> },
}
pub struct Anchor { insertion: Lamport, offset: u32, bias: Bias }
pub struct Span { insertion: Lamport, start: u32, end: u32 }
```

- **Save** is a request, not a frame, because its presser needs the answer, as with inline
  edits (D88): `POST /api/v1/workspaces/{ws}/docs/{doc}/save {epoch, through: u64}`.
  - **Auth.** Operation `write`, and the caller must be a verified writer (D131).
  - **What is saved.** The text at seq `through`, which is what the presser saw.
  - **The answer.** `200 {save}` or the error. The client first sends its outbox and waits for
    the `DocAck` that covers it, so its own typing is in `through`.
- **Who is editing, the save state, unsaved contributors and saves** are the `doc` object,
  delivered by ordinary watch events (§8).
- **Goldens.** `Op`, `Target`, `GithubVersion`, the `Doc` object, every frame and the save
  request get goldens in `tests/wire.rs`.
- **Limits.** A batch is at most 64 KiB. A document is at most what its target allows: for a
  body, 65,536 characters less the metadata block. Going over gives `doc_too_large`.

### 3.3 Join, rejoin and offline

- **Join.**
  - **When.** `WorkspaceState` sends `DocJoin { target: IssueBody }` when a description is
    shown, beside `Open`. Joins count against `MAX_OPEN`.
  - **The server.** It finds or creates the `doc` object and starts a session if there is none
    (§6.3). It records the replica in the object and answers `DocState` with the current
    epoch's ops from its snapshot row on.
- **Outbox.** Local ops apply at once (D103). They queue in `LiveDoc::outbox` and go out once
  per frame, or every 50 ms. They stay until `DocAck` covers them.
- **Reconnect.** `Watch` re-sends `DocJoin { since }` for each joined document.
  - **Same epoch.** The server sends the ops after `seq` and keeps the replica. The client
    re-sends its outbox, and duplicates are ignored by the primary key.
  - **New epoch.** A snapshot happened, or the session ended and started again (§6.3). The
    client rebases on a scratch `Doc`:
    1. Start from its last acknowledged text `B`.
    2. Apply the outbox, giving `L`.
    3. Apply `diff(B, S)` as replica 0, where `S` is the new epoch's current text.
    4. Read the merged text `M`, and send `diff(S, M)` as local edits.

    A client that was current when the snapshot was taken has an empty outbox, so it simply
    reloads. Its undo stack is cleared, because undo can't reach across epochs.
- **Offline persistence.** The outbox is in memory until step 6 keeps it in browser storage.

## 4. The CRDT (`circular_types::text`)

```rust
pub struct Doc {
    replica: u16,
    clock: u32,
    version: Version,
    fragments: Vec<Fragment>,        // document order, tombstones included
    insertions: HashMap<Lamport, Arc<str>>,
    undo: UndoMap,                   // Lamport -> count
    deferred: Vec<Op>,
    history: History,                // this replica's transactions
}
struct Fragment { insertion: Lamport, start: u32, end: u32, deletions: SmallVec<[Lamport; 2]> }
```

- **Visible text** is every fragment whose insertion isn't undone and whose deletions are all
  undone. `Doc::text()` caches it.
- **Visibility at a version.** `Doc::text_at(&Version)` counts only what the version has
  observed. Ingest uses it to recover the text GitHub last held (§7.3) without storing it.
- **Local edits.** `Doc::edit(Vec<(Range<usize>, String)>) -> Vec<Op>` resolves offsets to
  anchors, splits fragments, ticks the clock and records the transaction.
- **Remote ops.** An op whose version isn't yet observed is deferred, and a duplicate is
  skipped. An insert skips concurrent insertions at its spot that have a higher Lamport.
- **Undo.**
  - **Grouping.** Edits under 300 ms apart group into one transaction, which breaks at
    whitespace after a word.
  - **Undo and redo** emit `Op::Undo` with absolute counts.
  - **Selections.** Transactions record selection anchors, so the caret goes back with them.
- **Remote selections** bias starts left and ends right.
- **Convergence** gates step 2 (§12). The proptest runs 2–5 replicas through 10,000 cases of
  random edits, undos, redos, delivery orders and duplicates. Every replica must end with the
  same text, equal to a causal-order reference.

## 5. The editor

### 5.1 `metor_gpui::editor::Editor`

A multiline editor generalized from `TextField`. It lays out styled blocks and owns no undo
history.

- **Data in, edits out.**
  - **State.** It holds `text: String`, the selections, `Vec<Block>` (§5.2) and `Vec<Run>`.
  - **Local edits.** Keys, pastes and IME commits append `Edit { range, text }` to a log,
    which the host drains with `take_edits()`.
  - **Remote edits.** `apply(edits)` takes them and moves the local selections as anchors
    move.
  - **No traits.** It uses a host callback in the style of `TextFieldHost`.
- **Layout.**
  - **Shaping.** Each block is shaped with its runs at its own size and line height.
    `TextField::wrapped_element` shapes one run per paragraph.
  - **Indents.** A block has an inset and a hanging indent.
  - **Decorations.** A code block's background, a quote's bar and a rule's line, at
    `CONTROL_RADIUS`.
- **Selection and hit testing** work across blocks. `bounds_for_range` returns the real
  rectangle, replacing the caret stand-in in `text_field.rs`.
- **Remote selections** are `Vec<(Range<usize>, Hsla, SharedString)>`. A caret shows a name
  flag, a rounded rectangle (D102), while that person has typed in the last 3 s.
- **`static_element()`** paints the same layout with no caret or input handler (D123).
- **Keys.**
  - `TextField`'s keys carry over.
  - ⌘B, ⌘I and ⌘K wrap the selection in `**`, `_` or `[…](…)`.
  - In lists, Tab and ⇧Tab indent, and Enter continues the marker.
  - ⌘Z, ⇧⌘Z and ⌘S go to the host.

### 5.2 `metor_gpui::markdown::Highlighter`: marker rules (D122)

`Highlighter::highlight(&str) -> (Vec<Block>, Vec<Run>)`:
- **Parsing.** Each change re-parses the whole text with pulldown-cmark's `into_offset_iter`
  and GitHub's options (tables, strikethrough, task lists), plus autolinks. There is no
  incremental parsing.
- **Blocks** are cut at source lines.
- **Markers** keep their width and are drawn in `text_tertiary`.

| Construct | Markers | Content |
| --- | --- | --- |
| Heading `#`…`######` | `#`s and the space, dimmed, at the heading's size | `H1` 18, `H2` 16, `HEADING`, `TEXT`, semibold (D134) |
| Strong, emphasis, strikethrough | `**`, `_`, `~~`, dimmed | bold, italic, struck |
| Inline code | backticks, dimmed | monospace on `bg_secondary`, `PILL_RADIUS` |
| Link `[t](u)`, autolink | `[`, `](u)` dimmed | link color; ⌘-click opens http, https and mailto |
| Image `![alt](u)` | all dimmed | alt text; nothing fetched |
| List `-`, `*`, `1.` | the marker, dimmed, in a gutter; wrapped lines hang | as a paragraph |
| Task `- [ ]`, `- [x]` | dimmed | a click on `[ ]` toggles it, as an edit |
| Quote `>` | dimmed, with a bar | `text_secondary` |
| Fenced code | fence lines and the info string, dimmed | monospace block on `bg_secondary` |
| Table | pipes and the delimiter row, dimmed | monospace |
| Rule `---` | dimmed, with a line drawn through | — |
| Escapes, HTML, comments | the backslash dimmed; HTML and comments dimmed whole | — |
| `#123`, `owner/repo#1`, `@login` | — | link color, never chips (they'd change the width) |

### 5.3 Why pulldown-cmark

- **pulldown-cmark 0.13** is already in metor-gpui, and `into_offset_iter` gives each event's
  source range.
- **comrak** reports positions as line and column, and is heavier.
- **tree-sitter-md** is C, and incremental parsing isn't needed at this size.

### 5.4 The host (`circular-ui::views::description`)

- **The description view.** `DescriptionView` owns the `LiveDoc` and the `Editor`.
  - **Typing.** Edits go through `Doc::edit` into the outbox.
  - **Remote ops.** `Doc::apply` returns visible changes for `Editor::apply`.
  - **Undo.** ⌘Z calls `Doc::undo`.
- **Save** is ⌘S or the header row's button (§8). Leaving the editor never saves to GitHub,
  but nothing typed is lost: the text stays in the shared draft (CLAUDE.md's "leaving keeps
  what was typed").
- **What goes.** For live documents, `BodyEditor`, its `base` and the 409 panel go (D132).
  `IssuePatch.body` stays for clients that aren't live.
- **The `Pending` overlay.** While joined, the view reads `LiveDoc::text`, not
  `Pending::view(..).prose`.

## 6. Storage (D127)

### 6.1 The `doc` object (`circular_types::live`)

```rust
pub struct Doc {
    pub target: Target,
    /// The current session, if one has participants or unsaved edits.
    pub session: Option<Session>,
    /// The latest saves, newest first, at most 50 (D130).
    pub saves: Vec<Save>,
}
pub struct Session {
    pub epoch: u32,
    /// What GitHub holds, and the version vector whose text equals it (§7.3).
    pub synced: GithubVersion,
    pub synced_at: Version,
    /// Set by the first op after a save; cleared by a save.
    pub dirty_since: Option<DateTime<Utc>>,
    /// Who has unsaved edits, in order of their first; it names the draft (§8).
    pub contributors: Vec<UserId>,
    pub last_op_at: Option<DateTime<Utc>>,     // written with the dirty mark and on leave, not per op
    pub participants: Vec<Participant>,        // { replica, user, writer, color, instance }
    pub saving: Option<Saving>,                // { by: UserId, autosave: bool, since }: the lease
    pub error: Option<ApiError>,               // the last failed save, shown to everyone
}
pub struct Save { pub epoch: u32, pub seq: u64, pub by: UserId, pub contributors: Vec<UserId>,
                  pub autosave: bool, pub at: DateTime<Utc>, pub version: GithubVersion }
```

- **Kind.** `doc` is a new `object_type` value. It is unscoped, as `issue` is (D55).
- **Lookup.** A unique expression index on `payload->'target'` finds a target's document.
- **Writes.** Only through `Tx`, and at human speed:
  - joins and leaves
  - a user's first unsaved op (which adds them to `contributors` and sets `dirty_since`)
  - the save lease, each save, and each error
  - snapshots
- **`last_op_at`** isn't written per op. The autosave check reads the newest op's time from
  `doc_ops` instead (§7.1).
- **Lifetime.** The object outlives its sessions, so `saves` keeps naming contributors after
  the draft is gone.
- **No text in the payload.** The text GitHub holds is `Doc::text_at(synced_at)`, recomputed
  from the log (§6.2). For an issue body it is also checked against the stored `Issue.prose`
  by hash.
- **Routing.** An `IssueBody` document's events route like its issue, to every stream whose
  replica holds the issue (plan 04 §5.3). The snapshot includes the replica's issues' `doc`
  objects, which exist only for issues ever edited live.

### 6.2 The edit log: `doc_ops` (migration `m2026121x_000008_live`)

```sql
CREATE TABLE doc_ops (
  doc      text NOT NULL,             -- the doc object's id
  epoch    integer NOT NULL,
  seq      bigint NOT NULL,           -- per document and epoch, gap-free, in commit order
  replica  integer NOT NULL,
  lamport  bigint NOT NULL,
  op       jsonb NOT NULL,            -- circular_types::text::Op, the wire form
  at       timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (doc, epoch, lamport, replica),   -- re-sends are ON CONFLICT DO NOTHING
  UNIQUE (doc, epoch, seq)
);
```

- **Snapshot rows.** An epoch begins with replica-0 and replica-1 inserts at seq 0 and 1
  (§6.3). These rows are the snapshot: plain `Op::Edit`s whose `text` holds the document, in
  the same table, read by the same code. No second table is needed, and the `doc` object never
  carries text.
- **Ordering without a counter row.** A batch is one transaction:
  1. `pg_advisory_xact_lock(hashtextextended(doc, 0))`
  2. `coalesce(max(seq), -1) + 1` for the epoch, using the unique index
  3. insert the batch
  4. `NOTIFY circular_docs`, then commit
- **Why the order holds.** The lock serializes one document's writers until commit, so seq
  order is commit order and readers need no horizon. `UNIQUE (doc, epoch, seq)` is the
  backstop. A counter on the `doc` object would mean a `Tx` write per batch, and a counter
  table gains nothing over the lock.
- **Rules.**
  - `live` is the only writer of `doc_ops`, and `Tx` the only writer of `objects`, `events`
    and `field_events`.
  - A document's text reaches `objects` only through a save and sync's refetch (§7.2).
  - `search_docs` indexes saved text only.

### 6.3 Sessions, snapshots and epochs

Drafts can now outlive their editors (D129), so the log needs compaction. It follows Zed: a
snapshot and an epoch bump.

- **Start.** The first join with no session writes `session` with `epoch + 1` and
  `synced_at` = the base op's version. It then inserts seq 0: replica 0 inserting GitHub's
  text, `Issue.prose` for an issue.
- **Snapshot.** A snapshot is taken in two cases: when the last participant leaves a document
  with unsaved edits, and when a live epoch passes 5,000 ops. One `live` transaction, plus a
  `Tx` on the object:
  1. Compute `G = text_at(synced_at)` (GitHub's text) and `D = text()` (the draft).
  2. In epoch `e + 1`, insert seq 0, replica 0 inserting `G`, and seq 1, replica 1 applying
     `diff(G, D)`.
  3. Set `epoch = e + 1` and `synced_at` = seq 0's version. Keep `contributors` and
     `dirty_since`: the draft is still unsaved, and its authors are still named.
  4. Delete epoch `e`'s rows, and send `DocClosed { Snapshot }` to anyone joined. They rejoin
     (§3.3).

  Ingest and saving work unchanged across a snapshot, because GitHub's text is still the
  epoch's replica-0 base. What a snapshot loses is per-op attribution inside the draft (the
  object's `contributors` keeps the names) and undo history (clients clear their stacks).
- **End.** A session ends when it has no participants, nothing is unsaved, and it has been
  quiet for 10 minutes (`[server.live] linger`). Its rows are deleted and `session` becomes
  `None`.
- **Size.** Without participants, a draft is two rows. While live, an epoch holds at most
  about 5,000 ops before it is compacted.

### 6.4 Server structure (`circular-server/src/live`)

- **`Live`** holds the sessions with clients on this instance: the server's `Doc`, the joined
  streams and presence. The hub stream forwards doc frames, after checking that the target is
  in its replica.
- **One `LISTEN circular_docs`.** After a reconnect it reads past each session's last seq, as
  `hub/listener.rs` does.
- **Stale participants.** Each instance holds a session advisory lock on its own instance id.
  A sweep removes participants whose instance's lock is no longer held (`pg_locks`). This is
  what Zed's `clear_stale_channel_buffer_collaborators` does, without heartbeat writes. A
  participant swept this way counts as a leave, so it can start the snapshot and the
  autosave clock.

## 7. GitHub

### 7.1 Sinks: one per target

The save path is a `match` on `Target`. There is no trait (CLAUDE.md).

| | `IssueBody` (this plan) | `RepoFile` (later, §11) |
| --- | --- | --- |
| The action | **Save**: ⌘S or the button | **Checkpoint**, the same request |
| The safety net | autosave after `autosave_idle` (30 min) with no participants | the same |
| Write | `updateIssue { body: meta.join(text) }` | `createCommitOnBranch` with `expectedHeadOid` |
| Author | the presser's token; autosave: latest contributor, then earlier ones | the presser as committer, `Co-authored-by:` for the rest |
| Compare-and-swap | none: a github.com edit inside the read-to-write window is lost (D15) | yes: a moved head is refused, ingested and retried |
| Batching | one body | one commit may carry several files |
| Edits made on GitHub | `issues.edited`, polling, reconciliation | `push` to the branch |
| `synced` | `IssueBody { prose_sha256 }` | `RepoFile { commit, blob }` |
| Who may save | `viewerCanUpdate` (D131) | push access |
| Metadata block | split and joined (§7.4) | none |

- **The autosave worker.** A `live` worker scans `doc` objects whose session has
  `dirty_since`, no participants and no `saving`. For each, it reads the newest op's `at` from
  `doc_ops`, and if that and the last leave are both older than `autosave_idle`, it saves.
- **Autosave never runs with a participant present.** A participant joined read-only still
  counts. A draft someone is looking at is theirs to save or leave.

### 7.2 A save (`IssueBody`)

1. **Take the lease.** A `Tx` CAS on the object sets `saving = {by, autosave, since}`. A
   second Save while one is in flight gets `save_in_progress`.
2. **The text.** Let `S` be the text at `through` (for a Save) or at the last seq (for an
   autosave).
3. **Read GitHub.** Re-read the issue (source `reconcile`) and `MetaState::split` it.
4. **Edits made on GitHub.** If the prose's hash isn't `synced`, someone edited on GitHub.
   Ingest it (§7.3), and:
   - **Save:** answer `409 doc_changed` with the new seq. The presser's editor already shows
     the merge, and they press Save again.
   - **Autosave:** go back to step 2.

   Nobody's name goes on a merge they haven't seen.
5. **No change.** If `S` equals GitHub's text, only record that.
6. **Join.** Compute `meta.join(S)` with the fresh meta. A `<!-- circular` line fails here
   (`join_refuses_prose_holding_a_block_start`).
7. **Write.** Send `updateIssue` with the token D130 names, through `circular_github::mutation`.
8. **Refetch.** Refetch through sync with `{source: circular, actor}`. This writes `objects`,
   `events` and the `body` row in `field_events` (plan 05 §1).
9. **Record.** In one `Tx`:
   - set `synced` and `synced_at`
   - clear `saving` and `error`
   - push a `Save` with the contributors of the saved range
   - if no ops arrived after `through`, clear `dirty_since` and `contributors`; otherwise
     keep the contributors of the later ops
10. **On failure,** steps 6–8 set `error` and clear `saving`, and the presser's request
    answers with the error.

The `issues.edited` webhook that follows matches `synced`, so `live` ignores it.

### 7.3 Ingesting an edit made on GitHub (D132)

This is generic over the target. After sync stores a changed body (from a webhook, a poll or
reconciliation), it calls `Live::observed(target, text, version)`. A later plan would do the
same for a `push`. It does nothing unless a session exists and `version` differs from
`synced`. Otherwise:

1. `Doc::text_at(synced_at)` is the text GitHub last held.
2. Diff it against `text` with `similar`, by character over graphemes. `similar` is
   MIT/Apache-2.0 and server-only.
3. Each hunk becomes an `Op::Edit` from **replica 0**, anchored at `synced_at`, with
   `version = synced_at`. The ops are concurrent with the draft, so an unsaved draft keeps
   its changes and GitHub's arrive beside them.
4. Append them as a batch, then set `synced` and `synced_at` in a `Tx`.
5. **The dirty mark.** If the draft had no unsaved edits, the document is now still clean:
   the text equals GitHub's.

This works with or without participants: an unsaved draft nobody has open still takes in
GitHub's edits. A `PATCH` body edit that arrives while a session exists is applied the same
way. D89's refusal covers only documents without a session.

### 7.4 The metadata block (`IssueBody` only)

- **Outside the CRDT.** Each save joins `S` with the block GitHub holds at that moment, so
  predecessor edits and drafts don't overwrite each other beyond D15's window.
- **Invalid blocks** pass through untouched (D40).
- **The codec invariant holds,** because the CRDT's text is `p`.
- **Files** have no block.

## 8. Presence and what the replica shows

**From the `doc` object, for every member, without joining:**

- **Drafts.** A row whose issue has unsaved edits shows a mark: a small dot in the draft color
  and "Unsaved changes by Ana and Ben" on hover, from `contributors`. A live session with
  nothing unsaved shows the participants' avatars instead.
- **The header.** The issue header shows participant avatars (rounded rectangles, D102) in
  their colors, marked *editing* or *viewing*.
- **The description's header row.** It is always present, so nothing moves when it fills.
  - **Clean:** nothing.
  - **Dirty:** "Unsaved changes by Ana and Ben, not on GitHub yet", with **Save**
    (`CONTROL_HEIGHT`, ⌘S), for writers only.
  - **In flight** (`saving`): "Saving as Ana…" for everyone, with Save disabled.
  - **Failed** (`error`): the reason for everyone, such as "Ana's GitHub access was refused"
    or "A line would hide the rest of the description on GitHub", with Save offered again.
    The presser also gets a toast. A `doc_changed` answer shows "Merged changes from GitHub:
    check and save again".
- **GitHub shows the old text until a save.** The "Open on GitHub" link in the header warns
  while a draft is unsaved. Notifications, GitHub search and anyone reading on github.com see
  the saved text only. Circular's own search does too (§6.2).
- **The activity.** It shows each `Save`: "Ana saved edits by Ana and Ben", or "Autosaved
  edits by Ben".

**Ephemeral, on `DocPresence` frames:**
- **What they carry.** `Presence { focused, selections: Vec<(Anchor, Anchor)>, lamport }`,
  relayed in memory and inline in `NOTIFY`. It is never stored, and each replica's newest set
  wins.
- **Colors.** A participant's color is the lowest free index in the theme's categorical
  palette. One user in two tabs is two replicas with one color.
- **Leaving.** A participant leaves on `DocLeave`, a socket close, or 45 s of silence. Leaves
  are written after a 5 s debounce, so a flapping connection doesn't churn the object.

## 9. Failure modes

| Failure | Behavior |
| --- | --- |
| GitHub 5xx, timeout, rate limit | A Save answers the error and sets `error`, and the presser can retry. An autosave backs off `2^n` s (at most 5 min). Nothing is lost: the draft is in `doc_ops`. |
| The token is missing or refused | Save: `user_token_missing` or `github_forbidden` to the presser, and `error` for all. Autosave: the next contributor, then `error` and a wait for a writer to join and save. |
| A `<!-- circular` line | `join` refuses, `error` names the line, and the editor underlines it. |
| Over the size limit | `doc_too_large` refuses the batch. |
| GitHub changed during a Save | `409 doc_changed` once the change is merged in; Save again (§7.2). |
| Unsaved draft, nobody back for days | It autosaves after 30 min. If that fails, it stays a two-row snapshot with its `error` shown on the row. |
| Server restart | Sessions reload from the object and `doc_ops`. Clients rejoin with their outbox. A lease past 2 minutes is treated as free. |
| Two instances | Ops cross by NOTIFY. Seq order comes from the advisory lock, and saves are serialized by the lease. Replicas are assigned with the join's `Tx` CAS. |
| A lost NOTIFY | Reconnecting reads past each session's last seq, and a 5 s tick does the same. |
| Diverged replicas | `DocAck.hash` every 100 ops. On a mismatch, the client rebases its outbox as for a new epoch. |
| A member removed mid-session | The hub closes the stream (plan 04 §5.3), which leaves the session. Their unsaved contributions stay, and remain attributed. |
| Write access lost | The 10-minute check or a 403 clears `writer`. |

## 10. Steps

Each step ships on its own.

1. **The single-user editor.**
   - metor-gpui's `Editor` and `Highlighter`.
   - The description uses them with today's `IssuePatch.body` save, triggered by ⌘S and the
     header row's button, and D89's panel.
   - The idle view becomes the static element, and comments get the editor too.
2. **The CRDT,** with the proptests and goldens.
3. **Relay and storage.**
   - The `doc` kind and `doc_ops`, `live`, the frames, `LiveDoc`, and undo.
   - The save route and the dirty mark.
   - One instance.
4. **GitHub reconciliation.** Ingest from sync, `doc_changed`, the autosave, snapshots and
   §9's failures.
5. **Presence.** Carets, flags and avatars; row marks; writer checks.
6. **Hardening.** Cross-instance NOTIFY, stale-participant sweeps, divergence hashes, and the
   offline outbox in browser storage.

## 11. Repo files through PRs (later)

A later plan adds `Target::RepoFile { repo, branch, path }`. This plan keeps the way open:
- documents are keyed by `Target`
- `synced` is an opaque `GithubVersion`
- ingest takes any target's text and version
- saving is a `match` on the target (§7.1), with one explicit action, one autosave and one
  permission check per arm
- the metadata block lives in the `IssueBody` arm only

**What a file sink does better.**
- **No lost edits.** `createCommitOnBranch` with `expectedHeadOid` is a compare-and-swap. A
  push that moved the head is refused, ingested and retried, so the read-to-write window that
  issue bodies have is closed.
- **One commit, several files.** A commit can carry several files edited in one sitting.
- **Credit for everyone.** It names the presser as committer and every other contributor
  since the last checkpoint in `Co-authored-by:` trailers.

**What that plan adds:**
- creating the branch and a draft PR when editing starts
- **Checkpoint** as the file's Save (D129), with an optional commit message, and the 30-minute
  autosave as a commit by the latest contributor
- a squash-merge, so checkpoints don't reach the base branch
- which files are editable, how they show in a workspace, and routing for streams without an
  issue

**The trade it inherits.** Under D129, a file's draft lives in Circular until someone presses
Checkpoint, which can be hours. The alternative recorded in decision 9 was frequent automatic
commits squashed on merge, which keeps less text in Circular at the cost of noisy branch
history. The user chose one explicit model for both targets. If file drafts prove too long-
lived, a shorter `autosave_idle` for files is the lever, not a change of model.

## 12. Tests

**Unit (`circular-types`):**
- **`text`.**
  - The convergence proptest, at 10,000 cases.
  - Undo and redo after a concurrent edit.
  - Anchors across splits.
  - `text_at` at old versions.
  - Deferral and duplicates.
- **Ingest at a version (proptest).** With nothing typed after `V`, the diff applied at `V`
  reproduces the new text. Otherwise it keeps every later insertion.
- **Snapshot (proptest).** For random histories, the new epoch's text equals the old draft,
  and `text_at(synced_at)` equals GitHub's text. Ingest after a snapshot gives the same text
  as ingest before it.
- **Rebase.** The three-way rebase keeps offline text across an epoch change.
- **Goldens.** `Op`, `Target`, `GithubVersion`, `Doc`, every frame and the save request.

**metor-gpui:**
- **`Highlighter`.** A table test, one case per row of §5.2.
- **`Editor`.** `TextField`'s input tests carried over, plus the edit log, `apply` moving
  selections, hit tests across block sizes, and `bounds_for_range`.

**Server (`db_live_*`; `db_api_live_*` for the API, against `FakeGitHub`):**
- **Ordering.** Concurrent batches get gap-free seqs in commit order, and re-sends are
  ignored.
- **The `doc` object.**
  - Its events reach another member's stream (in another workspace holding the issue too)
    on join, the first unsaved op of each contributor, save and leave.
  - It never carries text.
  - It is not written per op.
- **An explicit save.**
  - It writes `join(text, meta)` to the fake under the presser's token.
  - The field log names the presser, and `saves` lists every contributor.
  - Ops after `through` stay unsaved, with their contributors.
  - A second Save in flight gets `save_in_progress`.
  - A non-writer's Save is refused.
- **A Save racing a GitHub edit** gets `doc_changed`, the merge shows in the draft, and the
  second Save succeeds.
- **The autosave.**
  - It doesn't fire while any participant, read-only included, is joined, even past
    `autosave_idle`.
  - It fires once the last one has been gone that long, under the latest contributor's
    token, falling back on a 403, and records `autosave: true`.
- **Ingest.** A github.com edit by webhook with nobody joined merges into an unsaved draft. A
  clean document stays clean.
- **Snapshot and rejoin.**
  - The last leave with unsaved edits leaves two rows in the new epoch.
  - A 5,000-op epoch compacts mid-session.
  - A client rejoining with an old epoch and a non-empty outbox keeps its text.
  - A save after a snapshot writes the right text.
- **Failures.** A `<!-- circular` line sets `error`. A rate limit on autosave backs off.
- **Restart and instances.** A new `Live` resumes. Two `AppState`s relay to each other. A
  dead instance's participants are swept and start the autosave clock.

**GUI (`db_ui_live_*`, one at a time):**
- **Styling.** `## Plan` styles as a heading with `##` dimmed, and focusing moves nothing
  (bounds measured).
- **Two `Ui`s.**
  - A's typing and caret show in B's view.
  - B undoes only B's edit.
  - B's list row shows "Unsaved changes by A".
  - A presses ⌘S: "Saving as A…", then clean in both views, and the fake GitHub holds the
    text.
- **Failure.** A refused save shows the error in both views and a toast for the presser.

**Manual browser pass:** IME, a 50 KB paste, two browsers on a throttled link, and alignment
measured from screenshots.

## 13. Acceptance criteria

- **Convergence.** Two people typing converge and see each other's carets within 100 ms on a
  LAN, and each undoes only their own work.
- **Layout.** The idle and focused description lay out identically.
- **Saving.** Save puts `join(draft, meta)` on GitHub under the presser's name, and every
  contributor is recorded.
- **Visibility.** Every member sees which issues have unsaved drafts, and by whom, without
  joining.
- **The safety net.** No draft stays unsaved more than `autosave_idle` after its last
  participant leaves, unless its save fails visibly.
- **Edits made on GitHub** merge into drafts and are never lost or refused.
- **Restarts.** A restart loses no acknowledged keystroke.
- **Checks.** `just check` (with wasm32) and `just test` pass. The bundle grows by under
  300 KB.

## Gap-fills (flag any you disagree with)

1. **One `doc` object per target,** kept after its sessions, with `saves` capped at 50.
2. **Ops are batched once per frame, or every 50 ms.**
3. **Replica 0 is GitHub and replica 1 the snapshot;** users start at 2, and undo targets
   neither of the reserved replicas.
4. **`autosave_idle` is 30 minutes and `linger` 10 minutes,** both `[server.live]` keys.
5. **A snapshot happens on the last leave with unsaved edits, and at 5,000 ops in an epoch.**
6. **A Save that finds GitHub changed answers `doc_changed`** rather than saving a merge the
   presser hasn't seen. An autosave saves the merge.
7. **A read-only participant blocks the autosave too.**
8. **The writer check is cached for 10 minutes** per (user, repo).
9. **Seq order uses a transaction advisory lock per document.** Instance liveness uses a
   session advisory lock.
10. **The `body` field event's actor is the presser,** or the autosave's user.
11. **New codes:** `doc_too_large`, `doc_changed` (409) and `save_in_progress` (409), in the
    3xxx range, plus `doc_not_live`.

## Risks and open questions

1. **CRDT correctness.** The proptests and divergence hash guard it, and GitHub keeps every
   saved revision. yrs is the fallback.
2. **Long-lived drafts.** With explicit saves, text can stay off GitHub for hours. The row
   marks and the autosave are the mitigation. Watch whether people forget to save, and
   whether 30 minutes is right.
3. **Interleaving.** Overlapping edits, and GitHub ingestion into a draft, can jumble a
   sentence. A word-level diff for ingestion is an open option.
4. **Webhook lag.** An edit made on GitHub can arrive late, notably in token mode (D112).
   Save's pre-read catches it.
5. **gpui text APIs.** Hanging indents and per-block line heights still need checking on the
   pinned rev (D97).
6. **The bundle** is 23.8 MB today. `similar` is server-only.

## Implementation notes

### Step 1: the single-user editor (2026-12-13)

1. **`markdown::Highlight`, not `Highlighter`.** `Highlight::new(&str)` gives `lines`, `runs`,
   `links` and `tasks`. A type with one function that builds a value is a constructor (CLAUDE.md).
2. **Markers are what no text event covers.** Every byte starts as a marker, and each
   `Text` event and the inside of each code span clears it. Delimiters, fences, info strings,
   pipes, quote `>`s, escapes' backslashes, HTML and images all fall out of that one rule,
   with no per-construct marker tables. Containers then add their styles over their whole
   source. Styles are kept per byte and run-length encoded: a description is at most 64 KiB.
3. **Gutters.** A list item's first line hangs everything before its first child: the
   bullet or number, but not a task's `[ ]`, which a click toggles. Its other lines hang their
   indentation up to that column. Quote lines hang their `>`s, and inner items override outer
   ones.
4. **`\r\n`.** GitHub's web editor saves CRLF. A line's range leaves out its `\r`, so nothing
   draws it. The text is never normalized, which would change what is saved.
5. **`Editor` wraps a `TextField`.** `Editor.field` is a recording multiline field. Every
   change goes through one `splice`, which logs an `Edit { range, text }` when recording.
   `TextField::replace` makes a recorded edit that moves the selection with it, and `apply`
   makes unrecorded edits that came from elsewhere. Typing, selection, input methods and the
   blink stay in one place. The editor adds the layout, ⌘B, ⌘I and ⌘K (which unwrap when
   already wrapped), list and quote continuation on Enter, Tab and ⇧Tab in lists, and Up and
   Down by visual line through the last paint's layout.
6. **One element, three modes.** `static_element`, `idle_element(on_press)` and
   `input_element(focus, view)` draw the same `Layout`, and only the mode differs. Heights
   come from a measured layout at the available width, so the first frame is the right height.
   ⌘-click opens a safe link in the idle and input modes.
7. **The description.** `IssueView` keeps a second `Editor`, `reader`, for the idle
   description. A press on it opens the editor with the cursor at the pressed offset. A press
   on a task's box toggles it and saves through `IssuePatch.body` at once (D103). ⌘S saves,
   as do ⌘Enter, Escape and a click elsewhere. The conflict panel still renders GitHub's text
   with `Markdown` until D132's merge replaces it.
8. **Not yet.** Undo waits for the CRDT (step 2), since the editor keeps no history.
   Comments are not shown in the GUI yet, so they get the editor with plan 11. Remote
   selections belong to presence (step 5).

### Step 2: the CRDT (2026-12-13)

1. **RGA over Zed's fragments.** An insertion goes after a left-leaning anchor, past
   concurrent insertions there with higher Lamports. Zed resolves full offsets at the op's
   version instead. Anchors and spans name bytes of an insertion directly, so applying an op
   never looks at versions, and only `text_at` and `edit_as` do.
2. **Undo counts are kept per undo op,** so `text_at(v)` also sees the undos `v` had seen.
   Only an edit's author undoes it, so the highest count wins.
3. **One replica's ops chain.** Each op's version includes its replica's previous op, which
   is how in-order delivery is enforced and how a duplicate is recognized. `edit_as` adds
   the replica's latest op to `at` for that reason: ingest and snapshot ops from replicas 0
   and 1 are concurrent with the draft but ordered among themselves.
4. **`Change::between` is one range,** from the common prefix and suffix. A remote op or an
   undo that touches two places far apart moves a caret between them to the far end. That is
   rare, and the text is always right.
5. **`Doc::snapshot` and `Doc::merge`** live with the CRDT. The server uses the first for
   §6.3. Clients use the second for §3.3's three-way rebase, done on a scratch `Doc` exactly
   as the plan describes.
6. **Tests.** Convergence runs at 10,000 cases (2–5 replicas, 40 steps, random delivery,
   duplicates, undo and redo, against a causal-order reference), and the snapshot property
   at 2,000. The suite takes about 4 s.

### Steps 3 and 4: relay, storage and GitHub (2026-12-13)

Built together, since the save route needs ingest to answer `doc_changed`.

- **Wire.** `Doc` gained `epochs` (the last epoch used, since `session: None` would lose it)
  and `Session.replicas` (the last replica handed out). Replicas are never reused within an
  epoch: a rejoin with a cursor keeps its replica if it was handed out, and anything else gets
  the next one. `Doc.key` is `doc_key` on the wire, so the unique index can't collide with a
  ProjectItem's `target`. The goldens are in `wire.rs` (`live_docs`).
- **Migration** `m20261213_000008_live`. The unique index on `payload->>'doc_key'` has no
  type predicate, because an enum value added in a transaction can't be used in it. Other
  kinds have no `doc_key`, and nulls never collide.
- **Server** (`crate::live`). `Live` is owned by the `Hub` and handed to each stream. A room
  is this instance's view of a session. The log is the truth: ops are appended, under the
  per-document advisory lock, before they are relayed or acknowledged. The room caches
  contributors so only a first edit writes the object; saves and ingests refresh the cache.
  `DocAck.hash` (FNV-1a of the text, `text::Doc::hash`) goes out every 100 ops.
- **Writers.** Every workspace member may type for now. Step 5 adds `viewerCanUpdate`.
- **Save.** `POST …/docs/{doc}/save` takes a 2-minute lease, then rebuilds the text at
  `through` and GitHub's text at `synced_at` from the log. It writes through `sync.edit` with
  that base. `EditConflict` merges GitHub's text in as replica 0 and answers `doc_changed`.
- **Workers.** One `tick` (`[server.live] tick_ms`, 5 s) ingests changed prose, autosaves
  (`autosave_idle_secs`, 30 min), and ends clean sessions (`linger_secs`, 10 min). The tests
  run `tick` by hand.
- **Ingest.** It compares `Issue.prose`'s sha256 with `synced`, and skips text a save in
  flight is writing.
- **Snapshots.** The last one out of a dirty draft snapshots it, and so does an epoch past
  `snapshot_ops` (5,000).
- **Client.** `LiveDoc` is pure. Before its first state it keeps typed text as text. Any full
  state (a join, a new epoch, a recovery) is merged with `Doc::merge` from the acknowledged
  text, so nothing typed is lost. A resumed state resends what wasn't acknowledged.
- **Watch.** `Watch::outbox()` sends frames from the GUI. The watch remembers joins and
  rejoins each document, with no cursor, on every connection.
- **The description** joins when it opens with a session, or when editing starts. Every
  keystroke goes to the draft, and ⌘Z / ⇧⌘Z undo this client's steps. Escape and blur leave
  the editor without saving, and a task toggle is an edit to the draft. `BodyEditor`, its
  base and the 409 panel are gone.
- **The draft pill (user's decision, replacing §8's header row).** The user found a
  full-width row with a Save button too prominent. Instead, a small pill sits in the issue
  view's bottom-right corner:
  - "Unsaved changes (⌘S)" while the draft is ahead of GitHub;
  - "Saving as alice…" while a save is in flight;
  - the error, with "⌘S to retry", after a failure.

  A click saves, as ⌘S does, and the tooltip names the contributors.
- **Left for later.**
  - The autosave's `2^n` backoff. It retries each tick, three times per contributor.
  - Refusing a `<!-- circular` line.
  - The activity's Save entries.
  - The "Open on GitHub" warning.

### Step 5: presence (2026-12-13)

- **Editor.** metor-gpui's `Editor` has `remote: Vec<Remote>` (metor bdac1be9). It draws
  each one as a tinted range under the text and a 2px caret. While `flag` is set, it adds a
  name flag: a rounded rectangle in the collaborator's color (D102). The host sets `flag` for
  three seconds after that collaborator's ops arrive, and a timer repaints when it lapses.
- **Colors.** A participant's color is `theme.line_colors[color % 8]`.
- **Presence.** A presence is one selection, `(tail, head)`, as anchors leaning left. Each
  client counts its own updates in `lamport`, so the newest set wins. The server's leave
  notice has a zero lamport and clears the entry. The issue view shares a selection when it
  changes and says when it leaves the editor.
- **Writers (D131).** On a join, the server asks GitHub `viewerCanUpdate` with the user's
  token (`CanUpdateIssue`) and trusts the answer for ten minutes.
  - A user with no token is a reader.
  - A GitHub failure lets them type, since a save checks again.
  - A reader's ops are dropped.
  - The view won't open the editor for a reader. It shows "You can't edit this description
    on GitHub" instead.
  - The fake answers from `deny_writes`.
- **What shows.**
  - The issue header has an avatar per participant, outlined in their color while they are
    in the editor ("alice, editing" or "viewing").
  - "Open on GitHub" warns while a draft is unsaved.
  - A list row with an unsaved draft gets a 7px square in the queued color, naming the
    contributors on hover.

### Step 6: hardening (2026-12-13)

- **Across instances** (`live::relay`). Every append notifies `circular_docs` with
  `Note::Ops`. An instance with a room for that document reads the log past its seq and
  relays the new ops. Notes from the same instance find nothing new.
  - If the session's epoch moved on, the room closes its streams with `snapshot`, and they
    rejoin.
  - Presence travels inline as `Note::Presence`, which the sending instance ignores.
  - Saves and ingests send `Note::Refresh`, so every room reloads its cached contributors.
  - The listener catches every room up after connecting and after a reconnect. Each tick
    does the same, in case a notification was lost.
- **Stale participants.** An instance takes a session-level advisory lock on its id at its
  first join, on a connection detached from the pool for its lifetime. Each tick tries the
  lock of every other instance its sessions name. If the lock is free, that instance has
  stopped: its participants go, and `left_at` starts the clocks. Plan 13 §8's 45 s silence
  and 5 s leave debounce aren't built. A socket close leaves at once.
- **Divergence.** The hashes on `DocAck` came with step 3. On a mismatch the client rejoins
  from nothing and merges, as for a new epoch.
- **Offline outbox.** `LiveDoc::unsent` is the text the server has and the text here, until
  the server has everything. The workspace keeps it in `localStorage` under
  `circular.draft.{ws}.{issue}`. Opening the issue again joins with `LiveDoc::restore`, which
  merges it like text typed before a join. It is stored as text, not ops: a new epoch or
  replica would make old ops meaningless, and the merge is the same either way.
