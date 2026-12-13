# Plan 13: Live editing

Plan 13 replaces the description's rendered ↔ source toggle (D23) with the live-styled editor
that D23 and `DESIGN.md` left room for, and makes that editor collaborative:

- **A live-preview Markdown editor.** You type Markdown and it shows with inline formatting.
  Most markers stay visible, dimmed, and the idle description uses the same layout, so starting
  an edit moves nothing.
- **Live collaboration on a document.** Every member with it open sees edits as they are
  typed, the other editors' cursors and selections with names and colors, and their own undo.
- **A Zed-style operation-based CRDT** in `circular-types` (wasm). The server relays its
  operations and keeps them in Postgres while a session is live.
- **GitHub stays the database.** When typing settles, the server saves the merged text to
  GitHub through the target's sink, using an editor's own token. Edits made on GitHub during a
  session are merged in as operations from a "GitHub" replica rather than refused.
- **Generic over the target.** A document edits a `Target`. This plan builds only
  `Target::IssueBody`. Markdown files in repos, edited through pull requests with commits as
  checkpoints, are a later plan's `Target::RepoFile` (§11). Nothing here assumes an issue body
  except the `IssueBody` arms of the per-target `match`es.

**Numbering.** The overview's plan index already assigns 11 to comments, cycles and burndown,
and 12 to the CLI, so this is plan 13. `plans/00-overview.md` needs a row for it in the index
(depends on 05, 07). That edit is left for whoever records the decisions.

## Settled

These come from the request and the D-log, and aren't reopened:

- **GitHub holds the text (D1, D5, `DESIGN.md`).** A live session is a buffer in front of the
  target, not a second home for it. Every session ends with GitHub holding its text.
- **The metadata block stays out of the editor (D27, D40, D61).** For an issue, the CRDT holds
  only `Issue.prose`, and `MetaState::join` adds the block back at save time. The codec
  invariant `split(join(p, m)) == (p, Valid(m))` is untouched. Files have no block.
- **User-authored writes use the user's token (D3, D41); GitHub enforces them (D28).**
- **Writes show at once (D103).** Local operations apply before the server sees them.
- **Edit in place; leaving keeps what was typed; a caret only while focused; Inspector menus;
  metor shapes and the type scale.** All of these bind the editor (CLAUDE.md, D102).
- **Storage (decision 7, chosen by the user 2026-12-13).** Session state is a `doc` object
  written through `Tx`. The edit log is one side table, `doc_ops`.

## Decisions

Decision 7 is the user's. The others are open: each lists options and a recommendation, and
the user decides (CLAUDE.md). Chosen ones become D121 onward.

1. **Scope.**
   - (a) Issue descriptions are live. The new comment composer and comment edits use the same
     editor, single-user. Titles stay single-line last-write-wins (D15). Repo files come later
     (§11).
   - (b) Descriptions and titles are live, as two documents per issue.
   - (c) Descriptions, titles and comments are all live.

   **Recommendation: (a).** Collaboration matters for the long shared text. A title is one
   line, so its last-write-wins window is short. GitHub lets only a comment's author or a repo
   writer edit a comment, and comments are rarely co-written. (b) is cheap to add once the CRDT
   exists: it would need a `Target::IssueTitle`.

2. **Marker display.**
   - (a) **Shown and dimmed, always.** Every marker keeps its place and width and is drawn in
     `text_tertiary`. The content between markers takes the style. The rule for each construct
     is in §5.2.
   - (b) **Revealed at the caret,** as in Typora and Obsidian: hidden until the caret enters
     the span.
   - (c) **Hidden.** Inline markers are hidden and structural ones shown, as in Linear and
     Notion.

   **Recommendation: (a).** With (b), text reflows whenever the caret enters or leaves a bold
   word, which the "nothing moves" rule forbids, and a collaborator's edit near your caret
   reflows your line. With (c), the caret steps over invisible characters, and a selection
   can't show what it will delete. (a) is also what was asked for: markers visible, with no
   exceptions to memorize.

3. **The idle description.**
   - (a) It is the editor's static element (`static_element`, no caret): the same live-preview
     layout with dimmed markers. Clicking to edit changes nothing on screen but the caret.
   - (b) It stays rendered Markdown with markers hidden, as metor-gpui's `Markdown` does, and
     switches on click.

   **Recommendation: (a).** CLAUDE.md requires that entering an editor move nothing, and (b)
   moves everything. With (a), others' live edits also show in the idle view. This amends D23:
   there is no toggle.

4. **The CRDT.**
   - (a) **Our own, after Zed** (`circular_types::text`, §4): a fragment list with tombstones,
     (replica, Lamport) insertion ids, anchors, version vectors, an undo map and deferred ops.
   - (b) **yrs** (MIT, 0.28, active): `TextRef`, `StickyIndex` anchors, and an `UndoManager`
     with tracked origins. Updates use lib0 binary encoding.
   - (c) **cola** (MIT, 0.5): a small op-based text CRDT with anchors. It doesn't store text
     and has no undo.
   - (d) **loro** or **automerge** (MIT): full document CRDTs, with about 4.6 MB and 3.6 MB of
     wasm.

   **Recommendation: (a).** Four needs point the same way:
   - **Ingesting a GitHub edit at an older version (§7.3).** This needs the text at the
     version GitHub last held, and needs a diff of it turned into ops against that version.
     Zed's design does this directly, since each fragment's visibility can be asked "at
     version V". yrs can reach an older state only through snapshots with garbage collection
     off, with no clean way to author ops against them.
   - **Per-user undo,** as Zed does it with an undo map of counts.
   - **JSON operations under D82,** pinned in `wire.rs`.
   - **Code we can read.** Documents are kilobytes, so a plain `Vec<Fragment>` is enough; the
     core is about 1,500 lines.

   The cost is correctness risk. A 10,000-case convergence proptest gates step 2. Zed's crates
   are GPL-3.0-or-later and Circular is MIT/Apache-2.0, so only the ideas are borrowed. (b) is
   the fallback, since 1 MB of wasm is small beside today's 23.8 MB, but it costs JSON and the
   version-relative ingest.

5. **Wire format for operations.**
   - (a) JSON frames on the existing socket (D82), pinned in `wire.rs`.
   - (b) Binary frames (postcard) beside the JSON ones, which amends D82.

   **Recommendation: (a).** A keystroke batch is about 150 bytes before deflate, and one
   encoding keeps tests and logs uniform. `Frame::Other` already ignores binary, so (b) stays
   open.

6. **Transport.**
   - (a) **Multiplex the workspace socket.** New `ClientFrame`s (`DocJoin`, `DocOps`,
     `DocPresence`, `DocLeave`) and `WatchFrame`s (`DocState`, `DocOps`, `DocAck`,
     `DocPresence`, `DocClosed`) ride the socket `Watch` already keeps alive. A document is
     joined much as an issue is opened (plan 04 §5.4).
   - (b) A WebSocket per document.
   - (c) Operations POSTed over HTTP and fanned out as `events` through the hub.

   **Recommendation: (a).** The socket is already bidirectional (`ClientFrame::Open`/`Close`),
   authorized, kept alive by heartbeats and reconnected with backoff
   (`circular-client/src/watch.rs`). Zed also multiplexes everything over one connection
   (`crates/rpc`'s `Peer`). Doc frames don't move the seq cursor, just as `Fill` doesn't. (b)
   duplicates reconnect and auth. (c) is what decision 7 rules out for the edit log.

7. **Where documents live. Chosen by the user (2026-12-13).**
   - **A `doc` object** (`doc_<ULID>`, plan 01 §2) per target, written only through `Tx` (§6.1).
     It holds:
     - the session state: the epoch, the version GitHub holds, the dirty time, and the save
       lease and error
     - who is editing: the replica assignments, each with its user and writer flag
     - the save records: the contributors to each save

     Its events reach every client through the watch, so the replica knows which documents
     are live, who is editing them, and whether changes are unsaved (§8).
   - **One side table, `doc_ops`.** It is the append-only edit log beside its object, as
     `events` sits beside `objects`. It is relay state, deleted once GitHub holds the text.

   **Storage-rule amendment:** *"A live document's edits are kept in `doc_ops` until GitHub
   holds the text."* This is a second bounded exception to "the store holds only what GitHub
   holds", beside D111. It lasts one save window, or the length of a failed save.

   **Why the edit log can't be objects:**
   - **Cost per write.** Every `Tx` write takes `nextval` from the global sequence and appends
     an `events` row. At typing rate, that means a global sequence tick and an event per
     keystroke batch.
   - **Latency.** Events reach streams only once the hub's horizon passes them. A write waits
     up to `PENDING_TICK` (250 ms, `hub/listener.rs`) and more behind an open transaction,
     which is far too slow to show a collaborator's typing.
   - **Fan-out.** Events go to every stream whose replica holds the issue: every member of
     every workspace holding it (D55), not just the two people in the editor. The hub then
     routes and filters each one.
   - **Shape.** An object is current state, replaced and versioned as a whole. An edit log is
     an append-only sequence whose rows are never updated and whose order matters. Storing it
     as objects would mean either one object per op, or a payload rewritten on every
     keystroke.
   - **Retention.** `events` keeps 7 days (D86), so every keystroke's event would sit in the
     feed for a week after GitHub holds the text.

   The `doc` object, by contrast, changes at human speed: a join, a leave, a save, the first
   unsaved edit. That is what `objects` is for.

8. **Fan-out across server instances.**
   - (a) **Postgres.** Each batch is one `INSERT` into `doc_ops` (ordering in §6.2). The commit
     sends `NOTIFY circular_docs '{doc}:{seq}'`. Every instance keeps one `LISTEN`, as the hub
     does, and reads new rows for documents its clients have joined. Peers on the same
     instance get the batch from memory once it commits.
   - (b) **One owner per document.** An advisory-lock lease picks the owning instance, and the
     others forward to it over HTTP.
   - (c) Polling `doc_ops` every 100 ms.

   **Recommendation: (a).** Five typists batched at 50 ms make at most about 100 inserts a
   second. NOTIFY's commit-time lock only matters at thousands a second. Postgres is already
   the queue for webhooks and jobs (D45, D68). (b) is the path if a workspace outgrows (a).

9. **When to save to GitHub.** This is the issue-body policy; each target's sink has its own
   (§7.1).
   - (a) **When typing settles.** Save 10 s after the last op, at once when the last
     participant leaves the editor, and at most every 2 minutes during continuous typing.
   - (b) Only when the last participant leaves.
   - (c) Every few seconds while dirty.

   **Recommendation: (a).** Each body save is a revision in GitHub's edit history and an
   `issues.edited` webhook, so (c) floods the history. With (b), an open tab keeps text off
   GitHub all day. The timings are `[server.live]` config keys.

10. **Whose token saves, and attribution.**
    - (a) **The latest contributor's.** A save uses the token of the participant with the
      newest op in the saved range, falling back to the next. Every contributor is recorded in
      the `doc` object's save records, and the activity shows "edited by Ana with Ben and Cy".
      A commit sink (§11) can also credit them with `Co-authored-by:` trailers.
    - (b) The session starter's token.
    - (c) The installation token, as a system write.

    **Recommendation: (a).** GitHub shows a real person, the likeliest "editor", and Circular
    keeps the full list. (c) breaks D41 and, with decision 11, would let non-writers write
    through the App.

11. **Who may type.**
    - (a) **Only verified writers.** A member joins read-only and becomes a writer once the
      server confirms with their own token that they may write the target. For an issue body
      that is `viewerCanUpdate` on the issue; for a file it is push access to the repo
      (`viewerPermission` ≥ `WRITE`). The result is cached per (user, repo) for 10 minutes.
    - (b) Any member may type, and the save uses any token that works.

    **Recommendation: (a).** Under (b), a member who can read a private repo only through
    Circular (D29) could get text written to GitHub under a colleague's name, which defeats
    D28.

12. **Edits made on GitHub during a session.**
    - (a) **Merge.** GitHub's new text is diffed against the text GitHub last held for the
      document and applied as replica-0 operations at that version (§7.3). Concurrent typing
      on both sides survives, and a live document never sees `edit_conflict`. This amends D89
      for live documents.
    - (b) **Keep D89.** The save refuses, and the editors merge by hand in plan 07's conflict
      UI.

    **Recommendation: (a).** With several typists, "merge by hand" has no owner. The cost is
    that overlapping edits to one sentence can interleave; they stay visible, attributed and
    undoable. D89 still covers `PATCH` body edits from clients that aren't live.

13. **Where the editor widget lives.**
    - (a) **metor-gpui, on `sphw/circular-widgets`:** `editor::Editor` (multi-run,
      multi-block layout, selection, IME, remote selections, an edit log) and
      `markdown::Highlighter`. Circular keeps the CRDT and the session.
    - (b) Everything in `circular-ui`.

    **Recommendation: (a).** CLAUDE.md and D98 put generic widgets in metor-gpui. Neither part
    knows about CRDTs.

14. **Heading sizes.**
    - (a) Add `H1 = 18` and `H2 = 16` to the type scale. `H3` is `HEADING` (14), and `H4`–`H6`
      are `TEXT`, semibold. These match metor-gpui's `Markdown`.
    - (b) Use only the existing scale: `H1` and `H2` are `HEADING`, and the rest `TEXT`
      semibold.

    **Recommendation: (a).** With the title at `TITLE` (20), (b) makes `#` and `##` look the
    same.

15. **The checkpoint interval for repo files (later, §11).**
    - (a) **Commit often** (the issue-body timings), and squash on merge. Circular holds unsaved
      text for seconds to minutes, and the branch history is noise that the squash erases.
    - (b) **Long checkpoints** (every 15–30 minutes, plus an explicit Checkpoint action and on
      last leave). Each commit is meaningful, but Circular holds unsaved text longer, which
      widens the storage exception in decision 7.

    **Recommendation: (a), decided in the later plan.** The exception was accepted because it
    is short. Squash-merge makes frequent commits free in the history that matters. It is
    listed here so the generic save policy (§7.1) leaves room for both.

## 1. Shape

```
circular-types   text (the CRDT), live (Target, GithubVersion, DocSpec, wire frames), codes
circular-server  live (sessions, relay, doc_ops, sinks, ingest), migration, hooks in sync and the hub
circular-client  live::LiveDoc (local replica, outbox, rejoin), frames on Watch, docs in the Replica
circular-ui      views::description (the host: CRDT ↔ editor, presence, undo), issue.rs glue
metor-gpui       editor::Editor, markdown::Highlighter (decision 13)
```

## 2. Zed: what we borrow and what we don't

These come from Zed's source (`zed-industries/zed`, read at `7257a97`) and the post "How CRDTs
make multiplayer text editing part of Zed's DNA" (Sobo, 2022). They are ideas, not code: the
crates are GPL-3.0-or-later (decision 4).

**Borrowed:**

| Zed | Where | Here |
| --- | --- | --- |
| Inserted text is immutable. A position is (insertion id, offset), and an insertion id is (replica, Lamport). | `crates/text/src/text.rs` `Fragment`, `InsertionFragment`; the blog | `text::Fragment`, `text::Anchor` (§4) |
| Concurrent inserts at one spot are ordered by Lamport descending, with the replica breaking ties. | `apply_remote_edit` | the same rule |
| Deletes carry a version vector, so they never tombstone text they didn't see. | `EditOperation.version` | `Op::Edit.version` |
| Undo is a map from op id to count, where odd means undone. Concurrent undos agree, and each user undoes their own transactions. | `undo_map.rs`, `History`, `UndoOperation.counts` | `text::UndoMap`, `Op::Undo` |
| Ops wait until their version has been observed, and applying an op twice does nothing. | `deferred_ops`, `can_apply_op` | `Doc::apply` |
| `Lamport { value, replica }`, a `Global` version vector, and replica ids handed out by the server. | `crates/clock/src/clock.rs` | `text::Version`, `text::Lamport` |
| Persisted ops keyed `(buffer, epoch, lamport, replica)`, inserted `ON CONFLICT DO NOTHING`. Session metadata lives in rows beside them. | collab `buffer_operations`, `buffers`, `channel_buffer_collaborators`; `db/queries/buffers.rs` | `doc_ops`; the `doc` object (§6) |
| Compaction when the last collaborator leaves: the epoch is replayed into text and bumped. | `leave_channel_buffer_internal` → `snapshot_channel_buffer` | At session end GitHub holds the text, the epoch's ops are deleted, and the next session starts a new epoch (§6.3) |
| Rejoin sends `{epoch, version}`. The server returns what the client lacks, and the client re-sends its offline ops. | `rejoin_channel_buffers`, `channel_store.rs` | `DocJoin { since }` (§3.3) |
| Stale collaborators of a dead server are cleared. | `clear_stale_channel_buffer_collaborators` | instance locks (§6.4) |
| Selections are relayed, never persisted. Each replica's last set wins, and colors come from a participant index. | `UpdateSelections`, `SelectionSet`, `players().color_for_participant` | `DocPresence` (§8) |

**Not borrowed:**

- **`SumTree` and the rope.** Our documents are kilobytes (GitHub caps a body at 65,536
  characters), so a `Vec<Fragment>` and a `String` do. `gpui_sum_tree` is Apache-2.0 if
  profiling disagrees.
- **Ranges as `FullOffset` at the sender's version.** Ours are located by anchor, which is
  simpler on a flat list and is what the blog describes.
- **Tombstones kept forever.** Ours last one session (§6.3).
- **Dropping a buffer whose epoch moved.** We rebase the client's offline work with a
  three-way merge (§3.3).
- **Host authority and protobuf.** Here the server orders ops (`seq`), and the wire stays JSON
  (D82).
- **tree-sitter-markdown.** It is C and hard to build for wasm, and pulldown-cmark is already in
  metor-gpui (§5.3).

## 3. Wire (`circular_types::live`)

### 3.1 Identity

```rust
pub enum Target {
    IssueBody { issue: IssueId },
    /// Later (§11); not accepted by this plan's server.
    RepoFile { repo: RepoId, branch: String, path: String },
}
/// What GitHub holds for a target, opaque to everything but its sink.
pub enum GithubVersion {
    /// SHA-256 of the prose. `updatedAt` moves on label and title changes too, so a hash is used.
    IssueBody { prose_sha256: String },
    /// The branch head the file was read or committed at, and the file's blob oid.
    RepoFile { commit: String, blob: String },
}
```

- **Documents.** A **document** is a `doc` object (`DocId`, `doc_<ULID>`) with one `Target`,
  unique per target. Each session of it has an **epoch**, a `u32` bumped whenever a session
  starts from GitHub's text.
- **Replicas** are `u16`. `0` is GitHub: it supplies the base text and every ingested external
  edit. Replicas `1…` are handed out per (document, epoch) at join, one per connection, and
  recorded in the object.
- **Clocks.** `Lamport { value: u32, replica: u16 }`; a `Version` is a vector of
  `(replica, value)`.

### 3.2 Frames

```rust
// ClientFrame, beside Open and Close.
DocJoin { target: Target, since: Option<DocCursor> },   // DocCursor { doc, epoch, seq }
DocOps { doc: DocId, epoch: u32, ops: Vec<Op> },         // one batch, ≤ 64 KiB
DocPresence { doc: DocId, epoch: u32, presence: Presence },
DocLeave { doc: DocId },

// WatchFrame. None of these move the seq cursor.
DocState { doc, epoch, replica: u16, ops: Vec<Op>, seq: u64 },  // the answer to a join; op 0 is the base
DocOps { doc, epoch, seq: u64, ops: Vec<Op> },                  // a batch from someone else
DocAck { doc, epoch, seq: u64, through: Lamport, hash: Option<u64> },
DocPresence { doc, replica: u16, presence: Presence },          // carets and focus, ephemeral
DocClosed { doc, epoch, reason: CloseReason },                  // Ended | Forbidden | TooLarge | Diverged

pub enum Op {
    Edit { id: Lamport, version: Version, deletes: Vec<Span>, after: Option<Anchor>, text: String },
    Undo { id: Lamport, version: Version, counts: Vec<(Lamport, u32)> },
}
pub struct Anchor { insertion: Lamport, offset: u32, bias: Bias }
pub struct Span { insertion: Lamport, start: u32, end: u32 }
```

- **Edits.** An edit deletes the spans it saw at `version` and inserts `text` after `after`.
- **Offsets** are UTF-8 bytes within the insertion, always on char boundaries. `Editor`
  converts them to UTF-16 only for IME.
- **Who is editing, the save state and saves** are not frames. They are the `doc` object,
  delivered by ordinary watch events (§8).
- **Goldens.** `Op`, `Target`, `GithubVersion`, `Doc` and every frame get goldens in
  `tests/wire.rs`.
- **Limits.** A batch is at most 64 KiB. A document is at most what its target allows: for a
  body, 65,536 characters less the metadata block. Going over gives `doc_too_large`.

### 3.3 Join, rejoin and offline

- **Join.**
  - **When.** `WorkspaceState` sends `DocJoin { target: IssueBody }` when a description is
    shown, alongside `Open`. Joins count against `MAX_OPEN`.
  - **The server.** It finds or creates the `doc` object, starts a session if none is live
    (§6.3), records the replica in the object, and answers `DocState`.
  - **The client** builds its `Doc` from the epoch's ops, the first of which is the base
    insertion.
- **Outbox.** Local ops apply at once (D103). They queue in `LiveDoc::outbox` and go out as one
  `DocOps` per animation frame, or every 50 ms while typing. They stay there until `DocAck`
  covers them.
- **Reconnect.** `Watch` re-sends `DocJoin { since }` for each joined document, as it re-sends
  its open set.
  - **Same epoch.** The server sends the ops after `seq` and keeps the replica. The client
    re-sends its outbox, and ops that already landed are ignored by the primary key.
  - **New epoch.** The session ended while the client was away. The client rebases with a
    three-way merge on a scratch `Doc`:
    1. Start from the old epoch's acknowledged text `B`.
    2. Apply the outbox, giving `L`.
    3. Apply `diff(B, S)` as replica 0, where `S` is the new base.
    4. Read the merged text `M`, and send `diff(S, M)` as local edits.

    Nothing typed is lost.
- **Offline persistence.** The outbox is in memory until step 6 keeps it in browser storage
  through `platform`.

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
  observed. Ingest uses it to recover the text GitHub last held (§7.3) without storing a copy.
- **Local edits.** `Doc::edit(Vec<(Range<usize>, String)>) -> Vec<Op>` resolves offsets to
  anchors, splits fragments, ticks the clock and records the transaction.
- **Remote ops.** An op whose version isn't yet observed is deferred, and a duplicate is
  skipped. An insert skips concurrent insertions at its spot that have a higher Lamport.
- **Undo.** Edits group into a transaction when they are under 300 ms apart, and a transaction
  breaks at whitespace after a word. Undo and redo emit `Op::Undo` with absolute counts.
  Transactions record selection anchors, so the caret goes back with an undo.
- **Anchors** resolve by finding their fragment. Remote selections bias starts left and ends
  right.
- **Size.** Linear seeks over a few thousand fragments take microseconds.
- **Convergence** is the step 2 gate (§12). The proptest runs 2–5 replicas through 10,000
  cases of random edits, undos, redos, delivery orders and duplicates. Every replica must end
  with the same text, equal to a reference that applied the ops in causal order.

## 5. The editor

### 5.1 `metor_gpui::editor::Editor`

A multiline editor generalized from `TextField`. It lays out styled blocks, and it owns no
undo history.

- **Data in, edits out.**
  - **State.** It holds `text: String`, the selections, `Vec<Block>` (§5.2) and `Vec<Run>`
    styles.
  - **Local edits.** Keys, pastes and IME commits append `Edit { range, text }` to a log and
    update `text`. The host drains the log with `take_edits()`.
  - **Remote edits.** `apply(edits)` takes them and moves the local selections as anchors
    move.
  - **No traits.** It uses a host callback in the style of `TextFieldHost`.
- **Layout.**
  - **Shaping.** Each block is shaped with its runs, at its own size and line height.
    `TextField::wrapped_element` shapes one run per paragraph.
  - **Indents.** A block has an inset and a hanging indent, for list continuations and quote
    bars.
  - **Decorations.** A code block's background, a quote's bar and a rule's line, at
    `CONTROL_RADIUS`.
- **Selection and hit testing** work across blocks. `bounds_for_range` returns the range's
  real rectangle, replacing today's caret stand-in (`text_field.rs`), so the IME candidate
  window sits on the composed text.
- **Remote selections** are `Vec<(Range<usize>, Hsla, SharedString)>`, painted under the text.
  A 2 px caret shows a name flag, a rounded rectangle (D102), while that person has typed in
  the last 3 s.
- **`static_element()`** paints the same layout with no caret or input handler. It is the idle
  view (decision 3).
- **Keys.**
  - `TextField`'s keys carry over.
  - ⌘B, ⌘I and ⌘K wrap the selection in `**`, `_` or `[…](…)`, as ordinary edits.
  - In lists, Tab and ⇧Tab indent, and Enter continues the marker.
  - ⌘Z and ⇧⌘Z go to the host.

### 5.2 `metor_gpui::markdown::Highlighter`: marker rules (decision 2)

`Highlighter::highlight(&str) -> (Vec<Block>, Vec<Run>)`:
- **Parsing.** Each change re-parses the whole text with pulldown-cmark's `into_offset_iter`
  and GitHub's options: tables, strikethrough and task lists, plus autolinks. 20 KB parses in
  well under a millisecond natively, so there is no incremental parsing.
- **Blocks** are cut at source lines.
- **Markers** keep their width and are drawn in `text_tertiary`.

| Construct | Markers | Content |
| --- | --- | --- |
| Heading `#`…`######` | `#`s and the space, dimmed, at the heading's size | `H1`/`H2`/`HEADING`/`TEXT` semibold (decision 14) |
| Strong, emphasis, strikethrough | `**`, `_`, `~~`, dimmed | bold, italic, struck |
| Inline code | backticks, dimmed | monospace on `bg_secondary`, `PILL_RADIUS` |
| Link `[t](u)`, autolink | `[`, `](u)` dimmed, URL included | link color; ⌘-click opens it (http, https and mailto, as `Markdown` allows) |
| Image `![alt](u)` | all dimmed | alt text; nothing is fetched |
| List `-`, `*`, `1.` | the marker, dimmed, in a gutter; wrapped lines hang | as a paragraph |
| Task `- [ ]`, `- [x]` | dimmed | a click on `[ ]` toggles it, as an edit |
| Quote `>` | dimmed, with a bar | `text_secondary` |
| Fenced code | fence lines and the info string, dimmed | monospace block on `bg_secondary` |
| Table | pipes and the delimiter row, dimmed | monospace, so aligned source lines up |
| Rule `---` | dimmed, with a line through the row | — |
| Escapes, HTML, comments | the backslash dimmed; HTML and comments dimmed whole | — |
| `#123`, `owner/repo#1`, `@login` | — | link color, in a pass after pulldown (not chips, which would change the width) |

### 5.3 Why pulldown-cmark

- **pulldown-cmark 0.13** is already in metor-gpui. `into_offset_iter` gives each event's
  source range, which is exactly what styling source needs.
- **comrak** reports positions as line and column, and is heavier.
- **tree-sitter-md** (Zed's choice) is C, and incremental parsing isn't needed at this size.

### 5.4 The host (`circular-ui::views::description`)

- **The description view.** `DescriptionView` owns the `LiveDoc` and the `Editor`.
  - **Typing.** Editor edits go through `Doc::edit` into the outbox.
  - **Remote ops.** `Doc::apply` returns the visible changes, which go to `Editor::apply`.
  - **Undo.** ⌘Z calls `Doc::undo`.
- **Saving.** Blur sends empty presence. There is nothing else to "save": typing is already in
  the outbox, and the save to GitHub is the server's job (§7).
- **What goes.** For live documents, `BodyEditor`, its `base` and the 409 panel go
  (decision 12). `IssuePatch.body` stays for clients that aren't live.
- **The `Pending` overlay.** While joined, the view reads `LiveDoc::text`, not
  `Pending::view(..).prose`. A replica prose update from our own save doesn't overwrite it.

## 6. Storage (decision 7)

### 6.1 The `doc` object (`circular_types::live::DocSpec`)

```rust
pub struct Doc {
    pub target: Target,
    /// The current session, if one is live or unsaved.
    pub session: Option<Session>,
    /// The latest saves, newest first, at most 50 (decision 10).
    pub saves: Vec<Save>,
}
pub struct Session {
    pub epoch: u32,
    /// What GitHub holds, and the seq of the edit log whose text it equals.
    pub synced: GithubVersion,
    pub synced_seq: u64,
    /// Set by the first op after `synced_seq`; cleared by a save.
    pub dirty_since: Option<DateTime<Utc>>,
    pub participants: Vec<Participant>,  // { replica, user, writer, color, instance }
    pub lease: Option<DateTime<Utc>>,    // one instance saves at a time
    pub error: Option<ApiError>,         // the last failed save, shown to everyone
}
pub struct Save { pub epoch: u32, pub seq: u64, pub by: UserId, pub contributors: Vec<UserId>,
                  pub at: DateTime<Utc>, pub version: GithubVersion }
```

- **Kind.** `doc` is a new `object_type` value. It is unscoped, like `issue`, because an issue
  is shared by every workspace that holds it (D55).
- **Lookup.** A unique expression index on `payload->'target'` finds a target's document.
- **Writes.** Only through `Tx`, and only at human speed: joins and leaves, the first unsaved
  op after a save (`dirty_since`), the lease, and each save or error. Typing never touches
  it.
- **Lifetime.** The object outlives its sessions. Between sessions, `session` is `None` and
  `saves` stays, so the activity can name contributors long after.
- **No text in the payload.** The base and the synced text aren't stored in the object, so
  every member's replica stays small.
  - **The base** is the epoch's first op in `doc_ops` (seq 0, a replica-0 insertion).
  - **The text GitHub holds** is `Doc::text_at(version at synced_seq)`, recomputed from the
    log. For an issue body it also equals the stored `Issue.prose`, which the sync hook checks
    against the hash in `synced` (§7.3).
  - **Files.** A later `RepoFile` sink would read the blob at `synced.blob` if it ever needed
    it.
- **Routing.** In the hub, a `doc` event for an `IssueBody` routes like its issue: to every
  stream whose replica holds the issue (plan 04 §5.3). The snapshot includes the `doc`
  objects of the replica's issues, which are only the ones ever edited live.

### 6.2 The edit log: `doc_ops` (migration `m2026121x_000008_live`)

```sql
CREATE TABLE doc_ops (
  doc      text NOT NULL,             -- the doc object's id
  epoch    integer NOT NULL,
  seq      bigint NOT NULL,           -- per document and epoch, gap-free, in commit order
  replica  integer NOT NULL,
  lamport  bigint NOT NULL,
  op       jsonb NOT NULL,            -- circular_types::text::Op, the wire form
  PRIMARY KEY (doc, epoch, lamport, replica),   -- Zed's key; re-sends are ON CONFLICT DO NOTHING
  UNIQUE (doc, epoch, seq)
);
```

**Ordering without a counter row.** A batch is one transaction:
1. `SELECT pg_advisory_xact_lock(hashtextextended(doc, 0))`
2. read `coalesce(max(seq), -1) + 1`, using the unique index
3. insert the batch's new ops with that seq
4. `NOTIFY circular_docs`, then commit

- **Why this orders correctly.** The advisory lock serializes one document's writers until
  commit. A seq can therefore never commit before a lower one, and readers need no horizon,
  unlike the global sequence the hub tracks.
- **The backstop.** `UNIQUE (doc, epoch, seq)` catches a bug in the locking.
- **Why not a counter column.** The `doc` object can't hold the head: that would be a `Tx`
  write per keystroke batch. A one-row-per-document counter table would work too, but the
  advisory lock gives the same order with nothing to create or clean up.
- **Rules.**
  - `live` is the only writer of `doc_ops`, and `Tx` the only writer of `objects`, `events`
    and `field_events`.
  - The only way a document's text reaches `objects` is a save followed by sync's refetch
    (§7.2).
  - `search_docs` changes on save, not per keystroke.

### 6.3 Sessions and compaction

- **Start.** The first join with no live session writes `session` through `Tx`: `epoch + 1`,
  `synced` and `synced_seq = 0`. It then inserts seq 0, the replica-0 insertion of GitHub's
  text. For an issue that is the stored `Issue.prose`.
- **End.** A session ends when it has no participants, `synced_seq` is the last seq, and it
  has been quiet for 10 minutes (`[server.live] linger`). The epoch's `doc_ops` rows are
  deleted, and `session` is set to `None` in the same transaction.
  - **Why this is enough compaction.** GitHub holds the text, which acts as the snapshot.
  - **Long sessions.** A session that passes 20,000 ops starts a new epoch at its next save,
    and clients rejoin (§3.3).
- **A dirty session never ends.** It keeps its ops and its error until a save succeeds (§9).

### 6.4 Server structure (`circular-server/src/live`)

- **`Live`** holds the sessions with clients on this instance: the server's `Doc`, the joined
  streams and the ephemeral presence. The hub stream forwards doc frames between the socket
  and `Live`, after checking that the target is in the stream's replica.
- **One `LISTEN circular_docs`** reads new rows for the sessions held here. It drops this
  instance's own echoes, and after a reconnect it reads everything past each session's last
  seq, as `hub/listener.rs` does.
- **Stale participants.** Each instance holds a session-level advisory lock on its own
  instance id for its lifetime. A sweep removes participants whose instance's lock is no
  longer held (`pg_locks`). This covers a crashed server, as Zed's
  `clear_stale_channel_buffer_collaborators` does, with no heartbeat writes.

## 7. GitHub

### 7.1 Sinks: one per target

The save path is a `match` on `Target`. There is no trait (CLAUDE.md): a closed set is an enum.

| | `IssueBody` (this plan) | `RepoFile` (later, §11) |
| --- | --- | --- |
| Policy | decision 9: 10 s idle, last leave, at most every 2 min | decision 15 |
| Write | `updateIssue { body: meta.join(text) }` | `createCommitOnBranch` with `expectedHeadOid` |
| Compare-and-swap | none: a github.com edit inside the read-to-write window is lost (D15) | yes: a moved head is refused, the push is ingested, and the save is retried |
| Batching | one body per mutation | one commit can carry several files |
| Attribution | the latest contributor; the rest in `saves` | the latest contributor as author, every contributor as a `Co-authored-by:` trailer |
| Edits made on GitHub | `issues.edited` webhook, polling and reconciliation | `push` webhook to the branch |
| `synced` | `IssueBody { prose_sha256 }` | `RepoFile { commit, blob }` |
| Permission (decision 11) | `viewerCanUpdate` on the issue | push access to the repo |
| Metadata block | split and joined (§7.4) | none |

A `live` worker on each instance scans for sessions due under their sink's policy. It takes the
lease with a `Tx` CAS on the object's version, so only one instance saves at a time. It then
picks the saving user per decision 10, from `participants` and the replicas of the ops after
`synced_seq`, and reads that user's token as inline edits do (plan 05 §4).

### 7.2 A save (`IssueBody`)

1. Let `S` be the text at the last seq `h`.
2. **Read GitHub.** Re-read the issue (source `reconcile`, as plan 05 note 3) and
   `MetaState::split` it.
3. **External change.** If the hash of GitHub's prose isn't `synced`, someone edited it on
   GitHub. Ingest the change (§7.3) and go back to step 1.
4. **No change.** If `S` equals the synced text, only advance `synced_seq`.
5. **Join.** Compute `meta.join(S)` with the fresh meta. Prose holding a `<!-- circular` line
   fails here (`join_refuses_prose_holding_a_block_start`), and the failure becomes the
   session's `error` (§9).
6. **Write.** Send `updateIssue` with the user's token, through `circular_github::mutation`.
7. **Refetch.** Refetch the issue through sync with `{source: circular, actor: user}`. This
   writes `objects`, `events` and the `body` row in `field_events` (plan 05 §1).
8. **Record.** In one `Tx` on the `doc`, set `synced`, `synced_seq = h` and
   `dirty_since = None`, clear `lease` and `error`, and push a `Save`.

The `issues.edited` webhook that follows refetches prose whose hash matches `synced`, so `live`
does nothing.

### 7.3 Ingesting an edit made on GitHub (decision 12)

This is generic over the target. After sync stores a changed body (from a webhook, a poll or
reconciliation), it calls `Live::observed(target, text, version)`. A later plan would call it
for a `push` to a file's branch. It does nothing unless a session is live and `version`
differs from `synced`. Otherwise:

1. Let `V` be the version at `synced_seq`. `Doc::text_at(V)` is the text GitHub held last.
2. Diff it against `text`, character by character, over grapheme clusters, using `similar`
   (MIT/Apache-2.0, server-only).
3. Turn each hunk into an `Op::Edit` from **replica 0**, anchored at `V`, with `version = V`.
   These ops are concurrent with everything typed since, so the CRDT merges both, as if GitHub
   were a collaborator typing at `V`.
4. Append them as a normal batch. Then, in a `Tx`, set `synced` to `version` and `synced_seq`
   to the batch's seq.

A `PATCH` body edit that arrives while a session is live is applied the same way, so a CLI edit
merges too. D89's refusal stays only for documents that aren't live.

### 7.4 The metadata block (`IssueBody` only)

- **Outside the CRDT.** The block never enters it. Each save joins `S` with the block GitHub
  holds at step 2, so predecessor edits (plans 05 and 10) and live prose don't overwrite each
  other beyond D15's window.
- **Invalid blocks.** `Invalid` and `Unsupported` blocks pass through untouched (D40).
- **The codec invariant holds,** because the CRDT's text is exactly `p`.
- **Files** have no block, so their sink writes the text as it is.

## 8. Presence and what the replica shows

**Durable state, on the `doc` object.** Every member's replica sees it through ordinary watch
events (§6.1). The GUI can show, without joining:

- **Live documents.** List and board rows of issues with a live session show a presence mark,
  with the participants' avatars on hover.
- **Who is editing.** The issue header shows the participants' avatars (rounded rectangles,
  D102) in their colors, marked *editing* (`writer`, focused) or *viewing*.
- **Unsaved changes.** `dirty_since` shows as "Saving…" in the description's corner, and as
  "Not yet on GitHub" after a minute. `error` shows its reason, such as "Ana's GitHub access
  was refused" or "This line would hide the rest of the description", to every member, not
  just the editors.
- **Saves.** The activity shows "edited by Ana with Ben and Cy" from `saves`, matched to the
  `body` field event's seq.

**Ephemeral state, on `DocPresence` frames.**
- **What it carries.** `Presence { focused, selections: Vec<(Anchor, Anchor)>, lamport }`,
  for carets, selections and focus. It is relayed in memory, and between instances inline in
  `NOTIFY circular_docs` (far below 8,000 bytes). It is never stored, and each replica's
  newest set wins.
- **Joining and leaving.** Only joins and leaves write the object; caret movement never does.
- **Colors.** A participant's color is an index into the theme's categorical palette,
  assigned at join as the lowest one free, like Zed's participant index. One user in two tabs
  is two replicas with one color.
- **Leaving.** A participant leaves on `DocLeave`, a socket close, or 45 s of silence
  (`CLIENT_SILENCE_SECS`). Their replica stays assigned for the epoch.

## 9. Failure modes

| Failure | Behavior |
| --- | --- |
| GitHub 5xx, timeout, rate limit | The save backs off `2^n` s (at most 5 min), as jobs do. `error` is set after the first failure and shown (§8). Typing continues, and nothing is lost while `doc_ops` holds it. |
| The saving user's token is missing or refused | Try the next contributor (decision 10). If none can write, `error = github_forbidden`, and the session waits for a writer to join. |
| A `<!-- circular` line in the prose | `join` refuses, `error` names the line, and the editor underlines it. Typing continues. |
| Over the target's size | `doc_too_large` refuses the batch, and the editor shows the count near the limit. |
| An edit made on GitHub mid-session | Merged (§7.3). |
| Server restart | Sessions reload from the `doc` object and `doc_ops` on the first join, and the stale-participant sweep tidies up (§6.4). Clients rejoin at `{epoch, seq}` with their outbox. |
| Two instances | Ops cross by NOTIFY. Seq order comes from the advisory lock, and saving from the object's lease. Replica ids are assigned in the join's `Tx` with the version CAS. |
| A lost NOTIFY | Reconnecting reads past each session's last seq, and a 5 s safety tick does the same. |
| Diverged replicas (a bug) | Every 100 ops, `DocAck.hash` carries the server's text hash. On a mismatch, the client rebases its outbox as for a new epoch (§3.3) and reloads. |
| A member removed mid-session | The hub's re-authorization closes the stream (plan 04 §5.3), which leaves the session. |
| Write access lost on GitHub | The 10-minute check, or a 403 on save, clears `writer` in the object. |

## 10. Steps

Each step ships.

1. **The single-user editor.**
   - metor-gpui's `editor::Editor` and `markdown::Highlighter`.
   - The description uses them with today's `IssuePatch.body` save and D89's panel. The idle
     view becomes the static element (decision 3). Comments get the editor too.
2. **The CRDT.** `circular_types::text` with the proptests and goldens.
3. **Relay and storage.** The `doc` kind and `doc_ops`, `live`, the frames, `LiveDoc`, and the
   host's undo. Saving happens on last leave only, on one instance.
4. **GitHub reconciliation.** The full save policy, attribution in `saves`, ingest from sync,
   and §9's failure handling.
5. **Presence.** Carets, selections and name flags; avatars in the header and on rows from the
   `doc` object; writer checks.
6. **Hardening.** Cross-instance NOTIFY, stale-participant sweeps, divergence hashes,
   long-session epochs, and the offline outbox in browser storage.

## 11. Repo files through PRs (later)

A later plan adds `Target::RepoFile { repo, branch, path }` for Markdown files edited through
pull requests, with commits as checkpoints. This plan only keeps the way open:
- documents are keyed by `Target`
- `synced` is an opaque `GithubVersion`
- ingest takes any target's new text and version
- the save is a `match` on the target, with its own policy, write and permission (§7.1)
- the metadata block lives only in the `IssueBody` arm

**What a file sink does better.** `createCommitOnBranch` takes `expectedHeadOid`, which is a
compare-and-swap that issue bodies lack. A push that moved the head is refused, ingested
through the `push` webhook or a read of the branch, and the commit retried, so no edit is lost
in the read-to-write window. One commit can save several files edited in one session, and it
can credit every contributor with `Co-authored-by:` trailers rather than only the `saves` list.

**What that plan would add:**
- **Branch and PR.** Starting an edit creates the branch and a draft PR, opened in
  Circular's PR view.
- **Checkpoints.** The cadence (decision 15), an explicit **Checkpoint** action that commits
  now with a message, and a commit on last leave.
- **Merge.** A squash-merge, so checkpoint commits don't reach the base branch.
- **Its own questions.** Which files are editable, how they appear in a workspace, how
  routing works for streams without an issue, and how branch protection and required reviews
  show.

**The decision it brings (15).** Longer checkpoint intervals make each commit meaningful, but
Circular then holds unsaved text longer, which stretches decision 7's storage exception from
seconds to the better part of an hour. The alternative is to commit as often as issue bodies
save and let squash-merge tidy the history.

## 12. Tests

**Unit (`circular-types`):**
- **`text`.**
  - The convergence proptest (§4), at 10,000 cases.
  - Undo and redo after a concurrent edit.
  - Anchors across splits and deletes.
  - `text_at` for old versions.
  - Deferral and duplicate delivery.
- **Ingest at a version (proptest).** With nothing typed after `V`, `diff(text_at(V), X)`
  applied at `V` gives `X`. Otherwise it keeps every later insertion.
- **Rebase.** The three-way rebase keeps offline text across an epoch change.
- **Goldens** in `tests/wire.rs` for `Op`, `Target`, `GithubVersion`, the `Doc` object and
  every frame.

**metor-gpui:**
- **`Highlighter`.** A table test with one case per row of §5.2.
- **`Editor`.** `TextField`'s input tests carried over (IME, UTF-16, mouse), plus the edit
  log, `apply` moving selections, hit testing across block sizes, and `bounds_for_range`.

**Server (`db_live_*`; `db_api_live_*` for the API, against `FakeGitHub`):**
- **Ordering.** Concurrent batches for one document get gap-free seqs in commit order, and a
  re-sent batch is ignored.
- **The `doc` object.**
  - Its events reach a second member's stream as it changes: join, first unsaved op, save
    and leave.
  - A member of another workspace that holds the issue also sees them.
  - Its payload never carries text.
- **Relay and rejoin.**
  - One member types, and another receives `DocOps`.
  - A rejoin in the same epoch gets only the missing ops.
  - A rejoin after the session ended rebases.
- **Saving.**
  - The idle, last-leave and cap timings (shortened through `[server.live]`).
  - The fake's body equals `join(text, meta)`.
  - The field log names the latest contributor, and `saves` lists them all.
- **An edit made on GitHub** mid-session, arriving by webhook, is merged into the next save
  with no `edit_conflict`. A predecessor edit during a session keeps both the block and the
  prose.
- **Failures.** A 403 falls back to the next contributor. A `<!-- circular` line sets `error`.
  A rate limit backs off and recovers.
- **Restart and instances.** A new `Live` resumes from storage. Two `AppState`s on one
  database relay to each other, and a dead instance's participants are swept.
- **Permissions.** A non-writer (the fake's `deny_writes`) joins with `writer: false`, and
  their `DocOps` are refused.

**GUI (`db_ui_live_*`, one at a time):**
- **Styling.** `## Plan` is a heading with a dimmed `##`. Focusing the description moves
  nothing, checked by measuring bounds before and after.
- **Two `Ui`s.**
  - A's text and caret show in B's view.
  - B undoes only its own edit.
  - The list row shows the live mark.
  - The header shows both avatars, and "Saving…" clears after a save.
- **A third-party edit** on the fake GitHub is merged into both views.

**Manual browser pass:** IME (Japanese, emoji), a 50 KB paste, two browsers on a throttled
link, and alignment measured from screenshots.

## 13. Acceptance criteria

- **Convergence.** Two people typing converge and see each other's caret within 100 ms on a
  LAN, and each undoes only their own work.
- **Layout.** The idle and focused description lay out identically.
- **Saving.** GitHub holds `join(live text, meta)` within the save window, attributed to
  someone who typed.
- **Visibility.** Every member's replica shows who is editing and whether changes are
  unsaved, without joining.
- **Edits made on GitHub** are merged, never lost or refused.
- **Restarts.** A restart loses no acknowledged keystroke.
- **Checks.** `just check` (with wasm32) and `just test` pass, and the bundle grows by under
  300 KB.

## Gap-fills (flag any you disagree with)

1. **One `doc` object per target,** created on first join and kept after its sessions end,
   with its `saves` capped at 50.
2. **Ops are batched once per frame, or every 50 ms.** The server doesn't batch further.
3. **Replica 0 is GitHub,** and undo never targets it.
4. **Sessions linger for 10 minutes,** and end only once saved.
5. **The writer check is cached for 10 minutes** per (user, repo).
6. **Colors take the lowest free index** in the theme's categorical palette.
7. **A session starts a new epoch after 20,000 ops,** at its next save.
8. **The `body` field event's actor is the saving user.** The `doc`'s `saves` list holds the
   rest.
9. **Seq order uses a transaction advisory lock per document** rather than a counter row
   (§6.2).
10. **A crashed instance is detected by its session advisory lock** (§6.4).

## Risks and open questions

1. **The roadmap row.** `00-overview.md`'s plan index needs a row for plan 13 (depends on 05
   and 07). The decisions here become D121 onward once chosen.
2. **CRDT correctness.** The damage is limited by the proptests and the divergence hash, by
   GitHub's edit history, and by sessions lasting minutes. yrs is the fallback.
3. **GitHub's edit history.** Each body save adds a revision under one name. Decision 9's
   timings should be checked against what github.com shows.
4. **Interleaving.** Overlapping concurrent edits, and GitHub ingestion, can jumble words. A
   word-level diff for ingestion would reduce it; whether to use one is open.
5. **Webhook lag.** An edit made on GitHub arrives seconds late, or at the next poll in token
   mode (D112). A save's pre-read catches it before writing.
6. **gpui text APIs.** Whether `WrappedLine` on the metor-io/gpui rev (D97) supports hanging
   indents and per-block line heights needs checking.
7. **Object churn.** `doc` events go to every member of every workspace holding the issue. At
   human speed that is fine, but a flapping connection could rejoin repeatedly. Leaves are
   debounced by 5 s before they are written.
8. **The bundle** is 23.8 MB today. `similar` is server-only.
