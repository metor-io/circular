# Plan 14: Documents

Plan 14 adds documents: long-form Markdown that a team writes together in Circular, such as
specs, design notes, runbooks and meeting notes. It reuses plan 13's whole live-editing stack
and gives it a second target.

- **Documents are Markdown files in GitHub repos** (decision 1). GitHub stays the database:
  a document is a file, and saving it makes a commit.
- **The same editor and the same session model.** A document has the description's
  live-styled editor, its collaborators' carets, its own undo, and its explicit Save with the
  30-minute autosave (D129). Edits made on GitHub by a push merge into an open draft (D132).
- **A Docs section in the workspace.** It has a tree of the workspace's documents, a page for
  each, links between documents and issues, and search.
- **The editor at document scale.** The `Editor` is fast enough for a description. A document
  can be 20 times longer, so metor's editor learns to reuse layout and paint only what shows
  (§5). This is the plan's main technical risk, so it is the first step and is measured.

**Numbering.** The overview's plan index assigns 11 to comments, cycles and burndown, 12 to
the CLI and 13 to live editing, so this is plan 14. Once settled, its decisions take
D135 onward in `00-overview.md`.

## Settled

From the D-log and plan 13:

- **GitHub holds the text (D1, D5).** A session is a shared draft in front of a file, never a
  second home for it. Every draft is either saved or autosaved.
- **Live editing is generic over `Target` (plan 13 §11).** `Target::RepoFile { repo, branch,
  path }` is already on the wire. Sessions, the op log, the relay, presence, snapshots,
  rebasing, the offline outbox and the cross-instance relay need no change. Only the
  per-target `match` arms are new: the write, the ingest, the size limit and the writer check.
- **Explicit save with a safety net (D129).** Pressing Save is the only way text reaches
  GitHub, apart from the autosave of a draft nobody is in.
- **Save identity (D130).** The presser is the commit's author. Every other contributor since
  the last save gets a `Co-authored-by:` trailer. An autosave commits as the latest
  contributor, falling back to earlier ones.
- **Writers (D131).** For a file, a writer has push access to the repo, checked with the
  user's token and cached for 10 minutes.
- **User-authored writes use the user's token (D3, D41).** GitHub enforces branch protection
  and permissions.
- **The GUI rules (CLAUDE.md, D102).** Edit in place, leaving keeps what was typed, every menu
  is the Inspector, metor's shapes and the type scale, and writes show at once (D103).

## Decisions

Each has options and a recommendation. None is settled yet.

1. **Where documents live.**
   - (a) **Markdown files in the workspace's repos.** *Recommended.* Documents version with
     the code they describe, show on github.com, and can be reviewed in PRs. Plan 13 §11
     assumed this.
   - (b) The repos' GitHub wikis. A wiki is a git repo too, but GraphQL can't reach it, so
     every read and write would clone over git. Wikis are also off by default in many orgs.
   - (c) Circular's own objects. This is the simplest to build, but it breaks "GitHub is the
     database", and the text would exist nowhere else.

2. **Which files are documents.**
   - (a) **A folder per repo, chosen in workspace settings.** *Recommended.* It defaults to
     `docs/` in each repo the workspace includes, and can be switched off per repo. Every
     `.md` and `.markdown` file under it, at any depth, is a document.
   - (b) Every Markdown file in the included repos. This would sweep in READMEs, changelogs,
     vendored files and generated docs.
   - (c) One repo per workspace that holds all its documents. This is tidy, but documents
     then live apart from their code.

3. **How a Save reaches the default branch.**
   - (a) **Commit straight to the default branch, falling back to a branch and PR when GitHub
     refuses.** *Recommended.* Save means "GitHub has it now", as it does for issues. A
     protected branch refuses the commit. The save then goes to a branch,
     `circular/docs/<path-slug>`, with a draft PR. Later saves of that draft go to the same
     branch until the PR merges or closes. The page shows "In review" with a link to the PR.
   - (b) Always a branch and PR per editing session, with checkpoints squash-merged
     (plan 13 §11). Every document change gets review, but publishing then always takes a
     second step on GitHub, and drafts live on branches for days.
   - (c) Always straight to the default branch, and a refusal is an error. This is the
     simplest, but a team with protected branches couldn't use documents at all.

4. **What the editor shows in the first cut.**
   - (a) **Today's editor, plus an outline and links that work.** *Recommended.*
     - The source stays visible and styled as in descriptions (D122).
     - An outline of headings sits beside the page.
     - Relative links (`../design/sync.md`) open the document in Circular.
     - Tables stay monospace.
     - Images show as their alt text, so nothing loads from other origins.
   - (b) Also render tables as grids and show images. This needs block widgets in the editor
     whose height isn't one line. A remote image loading would move text, which the "nothing
     moves" rule forbids unless space is reserved first. It suits a later plan.

5. **How the Docs section is organized.**
   - (a) **A folder tree mirroring the paths, grouped by repo.** *Recommended.* A document's
     name in the tree is its first heading, falling back to the file name. The path shows on
     hover.
   - (b) A flat list sorted by last edit, with folders as a filter. It is closer to Linear
     Docs, but hides the structure the repo already has.

6. **Create, rename, move and delete.**
   - (a) **Each is its own commit, made at once, as the person who did it.** *Recommended.*
     Creating commits a file holding `# <title>` and opens it. Renaming and moving rewrite
     relative links to the document in its own folder tree, in the same commit.
   - (b) Structural changes wait for the next Save. This would batch them, but leaves a tree
     in Circular that GitHub doesn't have, with no one named for it.

   Renaming or moving a document with an unsaved draft is refused until the draft is saved.
   Otherwise the session's `Target` would change under it.

7. **Links between documents and issues.**
   - (a) **Only through the text.** *Recommended.* Markdown links and `#123` references
     resolve as in descriptions. A document's page lists the issues it links to, and an
     issue's page lists the documents that link to it ("Mentioned in"). Both lists come from
     the search index (§7).
   - (b) Also a typed relation in the metadata block (an issue's `docs = [...]`). This is
     more structured, but it is another field to keep in step, and plain links carry the same
     intent.

8. **GitHub App permissions.**
   - (a) **Ask for Contents read and write, and subscribe to `push`, only when a workspace
     turns documents on.** *Recommended.* Existing installations need an org owner to approve
     the new permission. Settings shows the link to do that, and the Docs section stays off
     until GitHub reports the grant.
   - (b) Add them to the app manifest for everyone. This is simpler, but every install asks
     for write access to code, even where no one uses documents.

9. **Search.**
   - (a) **Index documents beside issues (plan 06), saved text only.** *Recommended.* Results
     get a "Doc" kind, and the palette finds documents by title. Drafts aren't indexed, as for
     descriptions (plan 13 §6.2).
   - (b) Leave documents out of search for now.

## 1. Shape

```
GitHub repo docs/ ──push webhook──▶ sync: tree diff ──▶ Document objects ─▶ replica, routing
        ▲                                   │
        │ createCommitOnBranch              └──▶ Live::observed (open drafts merge, D132)
        │ (expectedHeadOid)
   live::save, RepoFile arm ◀── Save / autosave ◀── doc session ◀── editor (plan 13 stack)
```

- **Mirrored:** a `Document` object per file. It holds the path, title, blob, commit and
  last author, but never the text. The tree is kept current from `push` webhooks, with a
  reconciliation pass behind them.
- **Live:** a `doc` object per edited file, keyed by `Target::RepoFile`, exactly as plan 13
  keys issue bodies.
- **Read on open:** a document's text is read when a page opens and held while it is shown,
  as issue bodies are (plan 04 §5.4).

## 2. Model (`circular-types`)

### 2.1 The `Document` kind

```rust
/// A Markdown file the workspace shows as a document (plan 14). Mirrored from the repo's
/// default branch; the text is read when a page opens.
pub struct Document {
    pub repo: RepoId,
    /// The path in the repo, such as `docs/design/sync.md`.
    pub path: String,
    /// The first heading, else the file name without its extension.
    pub title: String,
    /// The git blob and commit the mirror last read.
    pub blob: String,
    pub commit: String,
    pub size: u64,
    /// The last commit's author, when GitHub knows them as a user.
    pub updated_by: Option<UserId>,
    pub updated_at: DateTime<Utc>,
}
spec!(Document, Document, DocumentId, unscoped);
```

- **Identity.** A `Document` is keyed `docf_<ULID>`, with a unique index on `(repo, path)`.
  A git blob's node id changes with every edit, so it can't be the key.
- **Renames.** A push that deletes one path and adds another with the same blob is a rename.
  The object keeps its id and gets the new path, so links to its page keep working. Any other
  delete deletes the object.
- **Workspace scope.** A workspace's documents are those under its repos' document folders
  (decision 2). They are computed from `Workspace.docs` at query time and never copied into
  the object, so changing the folder doesn't rewrite every document.

### 2.2 Workspace settings

```rust
pub struct DocsConfig {
    /// Folders by repo; a repo absent here uses `docs/`. An empty list turns it off.
    pub folders: BTreeMap<RepoId, Vec<String>>,
    pub enabled: bool,
}
```

The field is `Workspace.docs: Option<DocsConfig>`. `None` means documents are off, which is
the default. The wire golden for `Workspace` grows by one optional field.

### 2.3 Wire

- **Snapshot.** `SnapshotLine::Document` and `AnyEvent::Document` carry the workspace's
  documents. The snapshot also carries their `doc` objects, as it does for issue bodies.
- **Reading a document.** `GET …/docs/{document}` returns `{ document, text }`, read from
  GitHub at the mirrored blob.
- **Commands.** `POST …/docs` creates a document from `{ repo, folder, title }`.
  `PATCH …/docs/{document}` renames or moves one with `{ path }`. `DELETE …/docs/{document}`
  deletes one. Each answers with the `Document` once GitHub has the commit.
- **Saving.** The existing save route serves files unchanged:
  `POST …/docs/{doc}/save { epoch, through }` (plan 13 §3.2).
- **New codes (3xxx and 4xxx):**
  - `doc_in_review`: a save went to a PR branch;
  - `doc_path_taken`;
  - `doc_has_draft`: rename or delete while a draft is unsaved;
  - `docs_not_permitted`: the app lacks Contents access.

## 3. Sync (`circular-github`, `circular-server::sync`)

- **Queries.**
  - `DocumentTree`: REST `GET /repos/{o}/{r}/git/trees/{sha}?recursive=1`, filtered to the
    folders.
  - `DocumentBlob`: GraphQL `object(oid:)`, which gives `text`, `byteSize` and `isBinary`.
  - `ViewerPermission`: `repository.viewerPermission`. A writer is `WRITE`, `MAINTAIN` or
    `ADMIN`.
- **`push` webhook, default branch only.**
  1. Diff the commits' `added`, `modified` and `removed` paths against the folders.
  2. For each changed document, read its new blob and title, update the object, and call
     `Live::observed` (§4.3).
  3. Pair renames by blob.
- **Reconciliation.** A daily pass and the workspace bootstrap read the whole tree and repair
  the mirror, as plan 02's reconciliation does for issues. A truncated tree (over 100,000
  entries) falls back to listing each folder.
- **What becomes a document.**
  - **Binary or huge files.** A file that `isBinary` or is over `[server.live]
    max_file_bytes` (1 MiB) is mirrored but marked read-only. Its page says why.
  - **Line endings, BOM, final newline.** CRLF is converted to LF on read, and the file's
    style is restored on write. A BOM and a missing final newline are kept the same way. The
    session works in LF without a BOM. `Document` records the style.
- **The fake.** `FakeGitHub` grows trees, blobs, `createCommitOnBranch` with head checks,
  branch protection that refuses direct commits, PR creation, `push` deliveries and
  `viewerPermission`.

## 4. Live documents for files (`circular-server::live`)

### 4.1 Routing and joining

- **Allowed targets.** A stream may join a `Target::RepoFile` whose `Document` is in its
  workspace (§2.1). The Watcher keeps the workspace's document paths beside its issue set.
  `branch` is the default branch, or the review branch while one is open (§4.2).
- **Opening text.** A new session starts from the blob at `Document.blob`. `GithubVersion`
  for files is `RepoFile { commit, blob }`, as plan 13 defined it.
- **Size.** The limit is `max_file_bytes` for files and `MAX_BODY_CHARS` for issue bodies:
  one more arm in `Room::limit`.
- **Writers.** A writer has `viewerPermission` in `WRITE`, `MAINTAIN` or `ADMIN`, cached for
  10 minutes, as for issues.

### 4.2 Saving a file

This is the `RepoFile` arm of `Live::write` (plan 13 §7.2), with the same lease, text-at-seq
and contributor bookkeeping.

1. **Commit.** `createCommitOnBranch` on the target branch carries one addition: the path,
   with the text in the file's line-ending style.
   - `expectedHeadOid` is the branch head the save last saw.
   - The message is `Update <path>`, with a body of `Co-authored-by:` trailers for the other
     contributors.
   - A trailer needs an address: `<databaseId>+<login>@users.noreply.github.com`. `User`
     gains `database_id`, read by sync.
2. **The head moved** (another commit landed). Read the file at the new head.
   - If its blob is the one `synced` names, only other files changed: retry on the new head,
     up to 3 times.
   - If it changed, merge it in with `observed` and answer `doc_changed`, as for issues.
3. **Branch protection refused the commit** (decision 3a).
   - Create `circular/docs/<path-slug>` from the head, commit there, and open a draft PR,
     titled with the document's title and listing the contributors.
   - The `doc` object records `review: { branch, pr, url }`, and the session's target branch
     becomes the review branch.
   - The answer is `doc_in_review`. The page shows "In review" with the PR's link.
   - When sync sees the PR merged or closed (`pull_request` webhook), the review ends and the
     session rebases onto the default branch, as an ingest does.
4. **Record** `synced = RepoFile { commit, blob }` and push a `Save`, exactly as for issues.

The autosave is unchanged, and so is its fallback chain (D130). An autosave refused by branch
protection goes to review like a Save.

### 4.3 Ingesting a push

`Live::observed(doc, text)` is already generic. The push handler calls it with the new text
and `RepoFile { commit, blob }`. The tick's prose check becomes a `match` on the target:

- **Issues:** compare `Issue.prose`, as now.
- **Files:** compare `Document.blob` with `synced`.

## 5. The editor at document scale (metor-gpui)

**The cost today.** Each keystroke makes the `Editor` re-parse the whole text
(`Highlight::new`), then shape and lay out every line (`Layout::new`), twice: once to
measure, once to prepaint. Paint then draws every row. That is fine at 2 KB, and unmeasured
at 100 KB.

**Step 1 measures before building.** A benchmark loads 10, 50, 200 and 500 KB of real
Markdown (a large repo's docs concatenated). It times typing, Enter and paste, natively and
in a release wasm build.

- **Budget:** 4 ms per keystroke at 100 KB in wasm.
- **Met:** keep only the cheapest fix below, the shaped-line cache.
- **Not met:** build each fix in order until the budget is met.

1. **A shaped-line cache.** `Layout` keeps each row's shaped gutter and body, keyed by
   `(text, kind, size, width, run styles)`. An edit reshapes only the lines whose key changed,
   and measure and prepaint share one layout. This is likely most of the win, since shaping
   dominates.
2. **Paint only what shows.** Rows outside the window's content mask aren't painted, and
   hitboxes and listeners cover only the visible rows. The page scrolls in its container, as
   the issue view does.
3. **Re-parse only what changed.**
   - Find the changed range's enclosing top-level blocks: a run of lines between blank lines
     outside fences, widened to any fence it touches.
   - Re-parse that span with pulldown-cmark, and splice its runs and lines into the old
     `Highlight`.
   - Fall back to a full parse when the edit opens or closes a fence.
4. **Long documents in the CRDT.** `text::Doc` keeps fragments in a `Vec`, so an edit costs
   O(fragments). A long session can reach tens of thousands of fragments. The benchmark also
   times `Doc::edit` and `Doc::apply` at 100,000 fragments. If they miss the budget, fragments
   move to a B-tree with summed lengths, as Zed's `SumTree` does. That would be a separate
   change behind the same API.

The idle view and the issue description get all of this for free.

## 6. The GUI (`circular-ui`)

### 6.1 The Docs section

- **Sidebar and routes.** A sidebar item, **Docs**, goes to `Route::Docs { ws, path }`:
  `/{ws}/docs` and `/{ws}/docs/{repo}/{path…}`. It shows only when documents are on.
- **The left column is the tree** (decision 5a).
  - Repos sit at the top level, then folders, then documents, by title.
  - Folders collapse.
  - A document with an unsaved draft has plan 13's draft mark. One in review has a small
    "In review" pill.
- **The page.**
  - The editor runs full height at the issue description's width (760), on `PROSE`.
  - The outline of headings sits on the right, as the properties column does, and folds
    away the same way. Clicking an entry scrolls to it.
- **The header** shows the path, the participants' avatars (plan 13 §8), "Open on GitHub",
  and the review PR when there is one.
- **The draft pill** is the same "Unsaved changes (⌘S)" pill in the bottom-right corner,
  plus "In review" while a review branch is open.
- **The editor.** There's no separate title field: the first heading is the title. A
  document opens in the editor, with the caret where it was clicked. A page with no
  participants shows the static element until it is clicked, as a description does.

### 6.2 Commands

- **New document.** In the palette and the tree's "+" menu, it asks for a title in the
  Inspector, then a folder. It creates the file as `<folder>/<slug>.md` and opens it with
  the caret after the heading.
- **Rename and Move** are in the palette and the tree's context menu. They are refused while
  the document has an unsaved draft.
- **Delete** asks once, then commits.

Each command shows at once through the pending overlay, rolls back on failure, and names the
person in the commit (decision 6).

### 6.3 Links

- **Relative links** to documents open their pages. Links to other files in the repo open on
  GitHub.
- **Issue references** (`#123`, `owner/repo#1`) open the issue.
- **Mentions.** An issue's page gains a **Mentioned in** section, listing the documents that
  link to it. A document's outline column lists **Linked issues**.

## 7. Search

- **Indexed text.** The indexer (plan 06) indexes each `Document`'s saved text, split into
  chunks at headings for the vectors.
- **Results.** They carry a `Document` kind and open the page at the matching heading.
- **Links.** The index also stores each document's issue references and relative links. Those
  feed §6.3's lists without a separate table.

## 8. Failure modes

| Failure | Behavior |
| --- | --- |
| The app lacks Contents access | Docs stays off. Settings shows the permission and the approval link. Saving answers `docs_not_permitted`. |
| Branch protection | The save goes to a review branch and PR (§4.2). |
| Head moved during a save | Retry if the file didn't change; merge and answer `doc_changed` if it did. |
| File deleted on GitHub during a session | The draft stays. The page says "Deleted on GitHub", and Save re-creates the file. |
| File renamed on GitHub during a session | The `Document` keeps its id. The session's target moves with it in one `Tx`, and its participants rejoin. |
| Binary or too large | Read-only page, with the reason. |
| A huge tree | Per-folder listing; no recursive read. |
| Co-author with no `databaseId` | Their trailer is left out, since GitHub can't match it to them without one. They're still listed in the `Save`. |

## 9. Steps

Each step ships on its own.

1. **The editor at scale.** Write the §5 benchmark, set the budget, then build §5's fixes in
   order until it's met, in metor-gpui with tests. Descriptions benefit at once.
2. **The model and sync.**
   - The `Document` kind, `Workspace.docs` and the migration.
   - The app permission and the `push` webhook.
   - Tree reconciliation and blob reads.
   - The fake GitHub.
   - The settings that turn documents on and choose folders.
3. **Live files.** Routing, the `RepoFile` save arm with the head check and the review
   fallback, push ingest, the writer check, size limits and line-ending style.
4. **The Docs section.** Tree, page, outline, commands, links and draft marks.
5. **Search and links.** Indexing, results, "Mentioned in" and "Linked issues".

## 10. Tests

- **Benchmarks** (`metor-gpui`, criterion): keystroke, Enter and paste at four sizes; the
  CRDT at 100,000 fragments. They're kept in CI as a regression check on the budget.
- **`db_docs_`:**
  - push diffs, including a rename by blob;
  - reconciliation repairs;
  - folders turning on and off;
  - binary and oversize files;
  - CRLF, BOM and final-newline round trips.
- **`db_api_docs_`:**
  - create, rename and delete as commits by the actor;
  - read on open;
  - routing refuses a file outside the workspace.
- **`db_api_live_file_`:**
  - a Save commits with co-author trailers;
  - a head that moved on another file retries;
  - a head that moved on the same file answers `doc_changed` and merges;
  - a protected branch goes to review;
  - a merged PR ends the review;
  - autosave commits as the latest contributor;
  - a reader can't type.
- **`db_ui_docs_`:**
  - the tree and the page;
  - a new document opens at its heading;
  - the pill saves;
  - a relative link opens the linked page;
  - "Mentioned in" on an issue.

## 11. Acceptance criteria

- A team turns on documents for a workspace, and its repos' `docs/` folders show as a tree.
- Two people edit one document at once, see each other's carets, and Save once. GitHub then
  has one commit by the presser, with the other as co-author.
- A push to the file while it's open merges into the draft without losing anyone's text.
- On a protected default branch, Save opens a draft PR, and merging it ends the review.
- Typing in a 100 KB document stays within the §5 budget in the browser.
- Search finds a document by a phrase in its body, and an issue lists the documents that
  mention it.

## Gap-fills (flag any you disagree with)

1. **Titles come from the first heading.** There is no front matter and no separate title
   field.
2. **New files are named `<slug>.md`** from the title, with `-2`, `-3` and so on on a
   collision.
3. **Only the default branch is mirrored.** Documents on other branches don't appear, except
   a review branch Circular itself opened.
4. **One file per Save commit.** The schema allows several files in one commit, but a
   multi-file Save would need a UI for choosing them. That waits for a need.

## Risks and open questions

- **The editor budget** is unknown until step 1 measures it. If wasm shaping is the cost and
  the line cache doesn't fix it, step 1 grows.
- **App permission upgrades** need an org owner. Until one approves, documents stay off for
  every workspace on that installation.
- **Large monorepos.** Recursive tree reads are capped at 100,000 entries. The per-folder
  fallback is slower but bounded by the document folders.
- **Review branches can go stale** if a PR is never merged. A review older than
  `[server.live] review_stale_days` (14) shows a warning on the page. Circular never closes a
  PR by itself.
