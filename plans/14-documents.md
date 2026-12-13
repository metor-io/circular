# Plan 14: Documents

Plan 14 adds documents: long-form Markdown that a team writes together in Circular, such as
specs, design notes, runbooks and meeting notes. It reuses plan 13's whole live-editing stack
and gives it a second target.

- **Documents are Markdown files in the workspace's repos (D135).** GitHub stays the
  database: a document is a file, and saving it makes a commit.
- **A file browser plus pinned folders (D136).** The Docs section browses each repo's tree,
  and any Markdown file in it opens in the live editor. Folders a workspace pins form its
  curated Docs tree, which is mirrored and searched.
- **Every change goes through a PR (D137, D140).** A document's first save, or its creation,
  opens a branch and a draft PR for it. Every later save, rename, move or delete of that
  document commits to the same branch. PRs are merged on GitHub, never by Circular.
- **The same editor and the same session model.** A document has the description's
  live-styled editor, its collaborators' carets, its own undo, and its explicit Save with the
  30-minute autosave (D129). Commits pushed to the document's branch on GitHub merge into an
  open draft (D132). The first cut adds a headings outline and links between documents
  (D138).
- **The editor at document scale.** The `Editor` is fast enough for a description. A document
  can be 20 times longer, so metor's editor learns to reuse layout and paint only what shows
  (§5). This is the plan's main technical risk, so it is the first step and is measured.

**Numbering.** The overview's plan index assigns 11 to comments, cycles and burndown, 12 to
the CLI and 13 to live editing, so this is plan 14. Its decisions are D135–D143 in
`00-overview.md`.

## Settled

From the D-log and plan 13:

- **GitHub holds the text (D1, D5).** A session is a shared draft in front of a file, never a
  second home for it. Every draft is either saved or autosaved.
- **Live editing is generic over `Target` (plan 13 §11).** `Target::RepoFile { repo, branch,
  path }` is already on the wire. Sessions, the op log, the relay, presence, snapshots,
  rebasing, the offline outbox and the cross-instance relay need no change. Only the
  per-target `match` arms are new: the write, the ingest, the size limit and the writer check.
- **Explicit save with a safety net (D129).** Pressing Save is the only way text reaches
  GitHub, apart from the autosave of a draft nobody is in. For a document, "reaches GitHub"
  means its PR branch (D137).
- **Save identity (D130).** The presser is the commit's author. Every other contributor since
  the last save gets a `Co-authored-by:` trailer. An autosave commits as the latest
  contributor, falling back to earlier ones.
- **Writers (D131).** For a file, a writer has push access to the repo, checked with the
  user's token and cached for 10 minutes.
- **User-authored writes use the user's token (D3, D41).** GitHub enforces permissions,
  required reviews and checks.
- **The GUI rules (CLAUDE.md, D102).** Edit in place, leaving keeps what was typed, every menu
  is the Inspector, metor's shapes and the type scale, and writes show at once (D103).

## Decisions

The user settled all nine on 2026-12-13, as D135–D143. The options are kept for the record.

1. **Where documents live. D135: (a).**
   - (a) **Markdown files in the workspace's repos.** Documents version with the code they
     describe, show on github.com, and are reviewed in PRs.
   - (b) The repos' GitHub wikis. GraphQL can't reach a wiki, so every read and write would
     clone over git, and wikis are off by default in many orgs.
   - (c) Circular's own objects. This breaks "GitHub is the database".

2. **Which files are documents. D136: a file browser plus pinned folders.** The user asked for
   a file browser; of the shapes offered, they chose a browser for opening any file plus
   pinned folders for the curated tree.
   - **The browser** shows each workspace repo's whole tree, read from GitHub on demand. Any
     Markdown file opens in the live editor, wherever it is. Other files open on GitHub.
   - **Pinned folders,** chosen per repo in workspace settings, form the Docs tree. Only
     files under them are mirrored as `Document` objects, searched and listed as mentions.
   - Considered:
     - a browser with no pins, which would mirror every Markdown file;
     - a browser used only in settings to pick the folders;
     - a fixed `docs/` folder;
     - every Markdown file;
     - one docs repo per workspace.

3. **How a Save reaches the default branch. D137: always through a PR, one per document,
   merged only on GitHub.**
   - **Branch and PR.** A document's first save opens a branch, `circular/docs/<path-slug>`,
     from the default branch's head, and a draft PR from it, as the presser.
   - **Later saves.** Every later save and autosave of that document commits to the same
     branch until the PR merges or closes.
   - **Merging.** Circular shows the PR's number, state, review and check status, with a link.
     Merging, approving and resolving conflicts happen on GitHub.
   - Considered:
     - committing straight to the default branch, with a PR only when branch protection
       refuses;
     - committing straight with no fallback;
     - a Publish button in Circular that squash-merges the PR;
     - one PR per person;
     - one PR per workspace.

4. **What the editor shows in the first cut. D138: (a).**
   - (a) **Today's editor, plus an outline and links that work.**
     - The source stays visible and styled as in descriptions (D122).
     - An outline of headings sits beside the page.
     - Relative links open the document in Circular.
     - Tables stay monospace.
     - Images show as their alt text.
   - (b) Also render tables as grids and show images. This needs block widgets, and space
     reserved for images so loading doesn't move text. It suits a later plan.

5. **How documents are named. D139: titles in the pinned tree, file names in the browser.**
   The pinned tree shows each document by its first heading, falling back to the file name,
   with the path on hover. The browser shows real file names. Considered: file names
   everywhere, and titles everywhere.

6. **Create, rename, move and delete. D140: through the document's PR.**
   - **Create.** Creating a document opens its branch and draft PR with a commit holding
     `# <title>`.
   - **Rename, move and delete** are commits on the document's PR branch, opening one if
     there is none, as the person who did them.
   - **With an unsaved draft,** renaming or moving is refused until the draft is saved, since
     the session's `Target` would change under it.
   - Considered: direct commits to the default branch for structural changes.

7. **Links between documents and issues. D141: (a).**
   - (a) **Only through the text.** Markdown links and `#123` references resolve as in
     descriptions. A document lists the issues it links to, and an issue lists the pinned
     documents that mention it ("Mentioned in"). Both lists come from the search index (§7).
   - (b) Also a typed relation in the metadata block.

8. **GitHub App permissions. D142: added to the main app.**
   - **What's added:** Contents read and write, Pull requests read and write, and the `push`
     and `pull_request` events.
   - **Who approves.** An app's permissions are app-wide, so every installation gets GitHub's
     prompt to approve the upgrade.
   - **Until then,** documents stay off for that installation. Workspace settings shows why,
     with the approval link.
   - Considered: a second, optional "Circular Docs" app.

9. **Search. D143: (a).**
   - (a) **Index pinned documents' saved text beside issues (plan 06),** as the default
     branch holds it, both full text and vectors. The user asked that documents get vector
     search too: each is embedded in sections split at headings (§7). Results get a "Doc" kind, and the palette finds documents by title.
     Drafts and open PRs aren't indexed.
   - (b) Leave documents out of search.

## 1. Shape

```
                         ┌──────── browser: trees read on demand ───────┐
GitHub repo ──push──▶ sync: pinned-folder diff ──▶ Document objects ──▶ replica, search
    ▲   ▲                 │
    │   └──pull_request───┴──▶ Review state on the doc object (open / merged / closed)
    │
    │ createCommitOnBranch (expectedHeadOid) on circular/docs/<path>
    └── live::save, RepoFile arm ◀── Save / autosave ◀── doc session ◀── editor
```

- **Mirrored:** a `Document` per file under a pinned folder, from the default branch. It
  holds the path, title, blob, commit and last author, but never the text.
- **On demand:** the browser's trees and any file's text, read from GitHub when shown and
  cached briefly. A Markdown file outside the pinned folders can be edited, but it isn't
  mirrored, searched or listed in mentions.
- **Live:** a `doc` object per edited file, keyed by `Target::RepoFile`. Its `branch` is the
  document's PR branch once one exists, and the default branch before.

## 2. Model (`circular-types`)

### 2.1 The `Document` kind

```rust
/// A Markdown file under a pinned folder (plan 14, D136), mirrored from the repo's default
/// branch. The text is read when a page opens.
pub struct Document {
    pub repo: RepoId,
    /// The path in the repo, such as `docs/design/sync.md`.
    pub path: String,
    /// The first heading, else the file name without its extension (D139).
    pub title: String,
    /// The git blob and commit the mirror last read.
    pub blob: String,
    pub commit: String,
    pub size: u64,
    /// The file's line-ending style, BOM and final newline, restored on write.
    pub style: TextStyle,
    /// The last commit's author, when GitHub knows them as a user.
    pub updated_by: Option<UserId>,
    pub updated_at: DateTime<Utc>,
}
spec!(Document, Document, DocumentId, unscoped);
```

- **Identity.** A `Document` is keyed `docf_<ULID>`, with a unique index on `(repo, path)`.
  A git blob's node id changes with every edit, so it can't be the key.
- **Renames.** A push that deletes one path and adds another with the same blob is a rename.
  The object keeps its id and gets the new path. Any other delete deletes the object.
- **Workspace scope.** A workspace's documents are those under its pinned folders, computed
  from `Workspace.docs` at query time.

### 2.2 The review on the `doc` object

A file's `doc` object (plan 13 §6.1) gains its PR (D137):

```rust
pub struct Review {
    pub branch: String,
    pub pr: u64,
    pub url: String,
    pub state: ReviewState,       // Draft, Open, Merged, Closed
    pub mergeable: Option<bool>,  // GitHub's answer; None while it computes
    pub checks: Option<CheckState>,
    pub approved: bool,
    pub opened_by: UserId,
}
```

The field is `Doc.review: Option<Review>`, set by the first save or by creation and kept
current from `pull_request`, `pull_request_review` and `check_suite` webhooks. A merged or
closed review stays until the next save opens a new one, so the page can say what happened.

### 2.3 Workspace settings

```rust
pub struct DocsConfig {
    /// Pinned folders by repo; none pinned leaves only the browser.
    pub pinned: BTreeMap<RepoId, Vec<String>>,
    pub enabled: bool,
}
```

- **The field** is `Workspace.docs: Option<DocsConfig>`. `None` means documents are off,
  which is the default.
- **Turning documents on** pins `docs/` in each repo that has one (gap-fill 1).
- **The golden.** The wire golden for `Workspace` grows by one optional field.

### 2.4 Wire

- **Snapshot.** `SnapshotLine::Document` and `AnyEvent::Document` carry the workspace's
  pinned documents, and the snapshot carries their `doc` objects.
- **Browsing.** `GET …/repos/{repo}/tree?path=` lists one folder: names, kinds, sizes and
  whether each is a Markdown file. It is read from GitHub with the user's token and cached
  for 30 s.
- **Reading a file.**
  - `GET …/repos/{repo}/files?path=` returns `{ document?, text, blob, branch, style }`.
  - It reads the document's PR branch when one is open, and the default branch otherwise.
  - A pinned file also returns its `Document`.
- **Commands (D140).** Each answers once GitHub has the commit, with the `doc` object and its
  `review`:
  - `POST …/docs` creates a document from `{ repo, folder, title }`;
  - `POST …/docs/move` renames or moves one with `{ repo, from, to }`;
  - `POST …/docs/delete` deletes one with `{ repo, path }`.
- **Saving.** The save route serves files unchanged: `POST …/docs/{doc}/save
  { epoch, through }` (plan 13 §3.2). Its answer carries the `review`.
- **New codes (3xxx and 4xxx):**
  - `doc_path_taken`;
  - `doc_has_draft`: a move or delete while a draft is unsaved;
  - `docs_not_permitted`: the installation hasn't approved Contents or Pull requests;
  - `doc_not_markdown`.

## 3. Sync (`circular-github`, `circular-server::sync`)

- **Queries.**
  - `Tree`: REST `GET /repos/{o}/{r}/git/trees/{sha}`, with `?recursive=1` per pinned
    folder for the mirror, and one level at a time for the browser.
  - `Blob`: GraphQL `object(oid:)`, which gives `text`, `byteSize` and `isBinary`.
  - `ViewerPermission`: `repository.viewerPermission`. A writer is `WRITE`, `MAINTAIN` or
    `ADMIN`.
  - `PullRequest`: state, `mergeable`, review decision and the head's check rollup.
- **`push` webhooks.**
  - **To the default branch.** Diff the commits' `added`, `modified` and `removed` paths
    against the pinned folders. For each changed document, read its new blob and title and
    update the object. Pair renames by blob.
  - **To a `circular/docs/…` branch with a session.** Hand the new text to `Live::observed`
    (§4.3), so a commit pushed to the PR on GitHub merges into the draft.
- **`pull_request` webhooks** on `circular/docs/…` heads update `Doc.review`. Merged and
  closed are §4.4. `pull_request_review` and `check_suite` refresh `approved` and `checks`.
- **Reconciliation.** A daily pass and the workspace bootstrap read the pinned folders' trees
  and every open `circular/docs/…` PR, and repair the mirror and reviews, as plan 02's
  reconciliation does for issues.
- **What becomes a document.**
  - **Binary or huge files.** A file that `isBinary` or is over `[server.live]
    max_file_bytes` (1 MiB) is read-only, and its page says why.
  - **Line endings, BOM, final newline.** CRLF is converted to LF on read, and the file's
    style is restored on write, as are a BOM and a missing final newline. The session works
    in LF without a BOM.
- **The fake.** `FakeGitHub` grows:
  - trees and blobs;
  - branches, and `createCommitOnBranch` with head checks;
  - draft PRs and their states;
  - merging and closing a PR, as a test's stand-in for github.com;
  - `push` and `pull_request` deliveries;
  - `viewerPermission`.

## 4. Live documents for files (`circular-server::live`)

### 4.1 Routing and joining

- **Allowed targets.** A stream may join a `Target::RepoFile` for a Markdown file in one of
  its workspace's repos, pinned or not (D136). The Watcher checks the repo against the
  workspace and the path's extension. The `doc` object exists from the first join, as for
  issues.
- **The branch.** The target's `branch` is the default branch until the document's first
  save, then its PR branch. Opening the branch is §4.2's step 1, and it moves the session's
  target in one `Tx`. Participants get `DocClosed { snapshot }` and rejoin on the new
  target, which plan 13's rejoin already merges.
- **Opening text.** A new session starts from the file at the target branch's head, so a
  document with an open PR opens with the PR's text. `GithubVersion::RepoFile { commit,
  blob }` is the version.
- **Size.** The limit is `max_file_bytes` for files and `MAX_BODY_CHARS` for issue bodies:
  one more arm in `Room::limit`.
- **Writers.** A writer has `viewerPermission` in `WRITE`, `MAINTAIN` or `ADMIN`, cached for
  10 minutes. Opening a branch needs the same.

### 4.2 Saving a file

This is the `RepoFile` arm of `Live::write` (plan 13 §7.2), with the same lease, text-at-seq
and contributor bookkeeping.

1. **Open the review if there is none, or if the last one merged or closed.**
   - Create `circular/docs/<path-slug>` from the default branch's head, with `createRef` as
     the presser. If that branch exists from a merged or closed review, the name gets a
     `-2`, `-3` suffix.
   - Commit the save there (step 2).
   - Open a draft PR from it as the presser, titled `Docs: <title>` and listing the
     contributors.
   - Record `review`.
2. **Commit.** `createCommitOnBranch` on the PR branch carries one addition: the path, with
   the text in the file's style.
   - `expectedHeadOid` is the branch head the save last saw.
   - The message is `Update <path>`, with a body of `Co-authored-by:` trailers for the other
     contributors.
   - A trailer needs an address: `<databaseId>+<login>@users.noreply.github.com`. `User`
     gains `database_id`, read by sync.
3. **The head moved.** Someone pushed to the PR branch on GitHub, or GitHub merged the base
   into it. Read the file at the new head.
   - If its blob is the one `synced` names, retry on the new head, up to 3 times.
   - If it changed, merge it in with `observed` and answer `doc_changed`, as for issues.
4. **Record** `synced = RepoFile { commit, blob }`, and push a `Save` that carries the PR
   number, exactly as for issues.

The autosave is unchanged, and so is its fallback chain (D130). An autosave can open the
review, named for the contributor it commits as.

### 4.3 Ingesting a push

`Live::observed(doc, text)` is already generic. The push handler calls it with the new text
and `RepoFile { commit, blob }` when the push is to the session's branch. The tick's check
becomes a `match` on the target:

- **Issues:** compare `Issue.prose`, as now.
- **Files:** compare the branch head's blob with `synced`. The tick reads this only for
  sessions, since unpinned files have no mirror.

### 4.4 When the PR merges or closes

- **Merged.** The document's text is on the default branch, as GitHub merged it.
  - With no session, there's nothing to do.
  - With a session, its target moves back to the default branch, and the merged text is
    ingested like a push, so anything typed since the last save stays a draft.
  - The page shows "Merged in #12", and the next save opens a new review.
- **Closed unmerged.** The branch keeps its commits, and nothing in Circular is discarded.
  - The session's target moves back to the default branch. The default branch's text is
    ingested as GitHub's, so the closed PR's changes show as the draft's unsaved changes.
  - The page shows "#12 was closed", with the link. Saving opens a new review with the
    changes.
  - Discarding them is an edit like any other.
- **Conflicts with the base** are GitHub's to resolve: `mergeable: false` shows as "Has
  conflicts" with the link. Circular never rebases or merges a review branch itself.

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
   hitboxes and listeners cover only the visible rows.
3. **Re-parse only what changed.**
   - Find the changed range's enclosing top-level blocks: a run of lines between blank lines
     outside fences, widened to any fence it touches.
   - Re-parse that span with pulldown-cmark, and splice its runs and lines into the old
     `Highlight`.
   - Fall back to a full parse when the edit opens or closes a fence.
4. **Long documents in the CRDT.** `text::Doc` keeps fragments in a `Vec`, so an edit costs
   O(fragments). The benchmark also times `Doc::edit` and `Doc::apply` at 100,000 fragments.
   If they miss the budget, fragments move to a B-tree with summed lengths, as Zed's
   `SumTree` does, behind the same API.

The issue description gets all of this for free.

## 6. The GUI (`circular-ui`)

### 6.1 The Docs section

- **Sidebar and routes.** A sidebar item, **Docs**, goes to `Route::Docs { ws, at }`:
  - `/{ws}/docs` for the pinned tree;
  - `/{ws}/docs/{repo}/{path…}` for a file or folder.

  It shows when documents are on.
- **The left column** has two parts.
  - **Pinned** is the curated tree: repos, then pinned folders, then documents by title
    (D139).
    - A document with an unsaved draft has plan 13's draft mark.
    - One with an open review has a small pill with its PR number.
  - **Browse** lists each workspace repo, and expands into its folders one level at a time,
    by file name (D139).
    - Markdown files open in the editor. Other files open on GitHub.
    - A folder's menu pins or unpins it, for members allowed to change workspace settings.
- **The page.**
  - The editor runs full height at the issue description's width (760), on `PROSE`.
  - The outline of headings sits on the right, as the properties column does, and folds
    away the same way. Clicking an entry scrolls to it.
  - For a pinned document, the outline column also lists **Linked issues** (D141).
- **The header** shows the path, the participants' avatars (plan 13 §8), "Open on GitHub",
  and the review.
- **The review** reads "Draft PR #12", "In review #12", "Approved", "Checks failing", "Has
  conflicts", "Merged in #12" or "#12 was closed". Each links to the PR, and Circular never
  merges (D137).
- **The draft pill** is the same "Unsaved changes (⌘S)" pill in the bottom-right corner. Save
  commits to the review branch, opening it if needed.
- **The editor.** There's no separate title field: the first heading is the title. A page
  with no participants shows the static element until clicked, as a description does.
- **Unpinned files.** An unpinned Markdown file opens the same page, with a note that it
  isn't pinned (so it isn't searched), and a Pin folder action.

### 6.2 Commands (D140)

- **New document.** In the palette and the "+" menu on a pinned folder or a browsed folder,
  it asks for a title in the Inspector. It then creates `<folder>/<slug>.md` on a new review
  branch with a draft PR, and opens it with the caret after the heading.
- **Rename and Move** are in the palette and the context menus. Each commits on the
  document's review branch, opening one if needed. They are refused while the document has an
  unsaved draft.
- **Delete** asks once, then commits the deletion on the review branch. The document stays
  listed, struck through, until the PR merges.

Each command shows at once through the pending overlay, and rolls back on failure.

### 6.3 Links

- **Relative links** to Markdown files open them in Circular. Links to other repo files open
  on GitHub.
- **Issue references** (`#123`, `owner/repo#1`) open the issue.
- **Mentioned in.** An issue's page gains a **Mentioned in** section listing pinned
  documents that link to it (D141).

## 7. Search (D143)

Documents are searched both ways issues are (plan 06): by full text and by meaning, fused
into one ranking. An issue fits one embedding, since plan 06 cuts its text at bge-small's 512
tokens. A document is often far longer than that, so it is embedded in sections, and a
document ranks by its best section.

### 7.1 What's indexed

- **Pinned documents only,** as the default branch holds them. Drafts and review branches
  aren't indexed, so search shows what's published (D143).
- **Sections.** A document splits at its headings into sections. Each carries its heading
  path (`Sync › Webhooks › Retries`) and its byte range.
  - A section over 400 tokens splits again at paragraph boundaries, with a 50-token overlap.
  - Sections under 40 tokens merge into the next one.
  - Code fences are never split.
- **Embedding text.** Each section embeds as the document's title, its heading path, a blank
  line, then its text. A section deep in a document still carries what it's about.
- **Full text.** It covers the title (weight A), headings (B) and body (C), per section, so a
  text match also lands on a section.

### 7.2 Schema

The document text isn't in `objects` (§1), so the index keeps the section text it embedded.
It needs that text for snippets anyway.

```sql
CREATE TABLE search_sections (
  document   text NOT NULL,           -- the Document's id
  ordinal    int  NOT NULL,
  heading    text NOT NULL,           -- the heading path, for display and the jump
  range_lo   int  NOT NULL,           -- byte range in the file, LF-normalized
  range_hi   int  NOT NULL,
  body       text NOT NULL,
  tsv        tsvector NOT NULL,
  embedding  vector(384),             -- NULL until embedded, or with no model
  text_hash  bytea,
  model      text,
  blob       text NOT NULL,           -- the blob the sections came from
  PRIMARY KEY (document, ordinal));
CREATE INDEX search_sections_tsv ON search_sections USING gin (tsv);
CREATE INDEX search_sections_embedding ON search_sections USING hnsw (embedding vector_ip_ops);
```

- **Dirty marks.** `search_dirty` gains a `document` column beside `issue`, and exactly one is
  set. `Tx` marks a document dirty when it writes the `Document` object with a new blob, and
  deleting one deletes its sections.
- **Still derived.** The table can be rebuilt at will, like `search_docs`. A rebuild of
  documents rereads their blobs from GitHub with the installation token, since the mirror
  holds no text.

### 7.3 The indexer

The indexer takes dirty documents in the same loop as issues (plan 06 §3.3):

1. **Read the text.** Read the blob at `Document.blob`, skipping documents that are
   read-only (§3: binary or too large).
2. **Split and hash.** Split it into sections and hash each section's embedding text.
3. **Embed the changed sections.** A section whose hash and model match a stored row keeps
   its vector, matched by hash rather than ordinal, so inserting a section doesn't re-embed
   the rest. The others are embedded in plan 06's batches of 16.
4. **Replace the rows.** Replace the document's rows and delete its dirty mark in one
   transaction.

**Changing the model** reindexes documents with everything else (D34).

**Cost.** A 100 KB document is roughly 60 sections, under a second of CPU with bge-small.
Since unchanged sections keep their vectors, an ordinary save re-embeds one or two.

### 7.4 Searching

The search route (plan 06 §4) runs two more candidate queries when documents are on:

- **Full text:** sections by `ts_rank_cd`, top 200.
- **Vector:** sections nearest the query's embedding, top 200, at the same cosine floor of
  0.35.

**Ranking.**
- **Collapse.** Each list collapses to documents, keeping a document's best-ranked section.
  A document then appears in each list at most once, beside issues.
- **Fuse.** Fusion is plan 06's `Σ 1 / (60 + rank)` over all lists, so issues and documents
  rank against each other in one list.
- **Filters.** Query filters that only issues have, such as `status:`, `assignee:` and
  `label:`, exclude documents. A new `is:doc` filter keeps only documents, and `is:issue`
  only issues.

**The hit.** Wire changes:
- `SearchHit.issue` becomes `SearchHit.target: HitTarget`, with `HitTarget::Issue(IssueId)` or
  `HitTarget::Document { id, section }`.
- `SnippetSource` gains `Section { heading }`.
- The wire golden changes with them.

**Opening a result** opens the document's page scrolled to the section, with the matching
words highlighted as for issues.

**The palette** finds documents by title as it finds issues, and its "Search" row includes
document hits.

### 7.5 Links

The indexer also extracts each document's issue references and relative links into
`search_links (document, kind, target)`. That feeds §6.3's "Mentioned in" and "Linked
issues" without reading any text at view time.

## 8. Failure modes

| Failure | Behavior |
| --- | --- |
| The installation hasn't approved Contents or Pull requests | Docs stays off. Settings shows the missing permission and the approval link. Saving answers `docs_not_permitted`. |
| Push to the PR branch on GitHub during a session | Merged into the draft (§4.3). |
| Head moved during a save | Retry if the file didn't change; merge and answer `doc_changed` if it did. |
| The PR has conflicts | "Has conflicts" with the link. GitHub resolves them, and the next push to the branch is ingested. |
| The PR is merged or closed with a session open | §4.4. Nothing typed is lost. |
| The review branch was deleted on GitHub | The review is marked closed (§4.4), and the next save opens a new one. |
| File deleted on GitHub during a session | The draft stays. The page says "Deleted on GitHub", and Save re-creates the file on the review branch. |
| File renamed on the default branch during a session | The `Document` keeps its id. The session's target moves with it in one `Tx`, and its participants rejoin. |
| Binary or too large | Read-only page, with the reason. |
| A huge tree | Pinned folders are read one at a time, and the browser one level at a time. |
| A co-author with no `databaseId` | Their trailer is left out, since GitHub can't match it to them without one. They're still listed in the `Save`. |

## 9. Steps

Each step ships on its own.

1. **The editor at scale.** Write the §5 benchmark, set the budget, then build §5's fixes in
   order until it's met, in metor-gpui with tests. Descriptions benefit at once.
2. **The model and sync.**
   - The `Document` kind, `Workspace.docs`, `Doc.review` and the migration.
   - The app permissions and the new webhooks.
   - Pinned-folder reconciliation, blob reads and PR state.
   - The fake GitHub.
   - Settings to turn documents on and pin folders, including the approval prompt.
3. **Live files.**
   - Routing for any Markdown file in a workspace repo.
   - The `RepoFile` save arm, with the review branch, the PR and the head check.
   - Ingest from pushes to review branches.
   - Merged and closed reviews.
   - The writer check, size limits and line-ending style.
4. **The Docs section.** The pinned tree and the browser, the page and its outline, the
   review header, commands, links and draft marks.
5. **Search and links.** Sections, their full text and vectors, fused results that open at a
   section, `is:doc`, "Mentioned in" and "Linked issues".

## 10. Tests

- **Benchmarks** (`metor-gpui`, criterion): keystroke, Enter and paste at four sizes; the
  CRDT at 100,000 fragments. They're kept in CI as a regression check on the budget.
- **`db_docs_`:**
  - pinned-folder push diffs, including a rename by blob;
  - reconciliation repairs documents and reviews;
  - pinning and unpinning;
  - binary and oversize files;
  - CRLF, BOM and final-newline round trips.
- **`db_api_docs_`:**
  - browsing a tree;
  - reading a pinned and an unpinned file;
  - create opens a branch and a draft PR;
  - move and delete commit on the review branch;
  - routing refuses a file outside the workspace's repos.
- **`db_api_live_file_`:**
  - the first save opens a branch and draft PR as the presser;
  - the second save commits to it with co-author trailers;
  - a push to the branch on GitHub merges into the draft;
  - a moved head on the same file answers `doc_changed`;
  - merging the PR moves the session to the default branch and keeps unsaved text;
  - closing it leaves the closed PR's changes as the draft;
  - autosave commits as the latest contributor;
  - a reader can't type.
- **`db_api_search_docs_`** (the hash embedder, D95; one case on bge, as `db_api_search_bge`):
  - a document splits into sections at headings, with long ones split again and code fences
    kept whole;
  - a query that matches only a section's meaning finds it, ranked beside issues;
  - editing one section re-embeds only that section;
  - a document ranks once, by its best section;
  - `is:doc` and `is:issue` filter, and issue-only filters exclude documents;
  - unpinning a folder removes its sections;
  - a model change reindexes documents.
- **`db_ui_docs_`:**
  - the pinned tree and the browser;
  - a new document opens at its heading, with "Draft PR" in the header;
  - the pill saves;
  - a relative link opens the linked page;
  - "Mentioned in" on an issue.

## 11. Acceptance criteria

- A team turns on documents, approves the app's new permissions, and their repos' `docs/`
  folders show as the pinned tree. Any other Markdown file opens from the browser.
- Two people edit one document at once and see each other's carets. One saves, and GitHub
  has a draft PR whose commit names the presser, with the other as co-author.
- A push to that PR's branch while the page is open merges into the draft without losing
  anyone's text.
- Merging the PR on GitHub shows "Merged in #N", and the next save opens a new PR.
- Typing in a 100 KB document stays within the §5 budget in the browser.
- Search finds a pinned document by a phrase in its published text, and by a question that
  shares no words with it, opening at the section that answers it; and an issue lists the
  pinned documents that mention it.

## Gap-fills (flag any you disagree with)

1. **Turning documents on pins `docs/`** in each repo that has one. Nothing else is pinned by
   default.
2. **Titles come from the first heading.** There is no front matter and no separate title
   field.
3. **New files are named `<slug>.md`** from the title, with `-2`, `-3` and so on on a
   collision. Review branches are `circular/docs/<path-slug>`, suffixed the same way.
4. **One file per review.** Each document has its own branch and PR (D137), so a Save never
   carries other documents.
5. **Pinning is a workspace setting,** so it follows the settings permission (admins).
   Browsing and editing are for every member who is a writer on GitHub.
6. **The browser shows the default branch,** plus each document's review branch when it has
   one open. Other branches aren't browsable.
7. **The search index keeps document text.** `search_sections.body` stores what was embedded,
   since `objects` holds no document text. It stays derived: a rebuild rereads blobs from
   GitHub. This is the one place outside a live session that holds a file's text.
8. **Search hits change shape.** `SearchHit.issue` becomes `target: HitTarget`, which changes
   the wire golden and the CLI's search output (plan 12).

## Risks and open questions

- **The editor budget** is unknown until step 1 measures it. If wasm shaping is the cost and
  the line cache doesn't fix it, step 1 grows.
- **App permission upgrades** need an org owner. Until one approves, documents stay off for
  every workspace on that installation.
- **Many open PRs.** One PR per document (D137) means a busy team can have dozens of open
  documentation PRs. The pinned tree shows which documents have open reviews, but merging
  them is on GitHub. A later plan could add a "Reviews" list.
- **Stale reviews.** A review older than `[server.live] review_stale_days` (14) shows a
  warning on its page. Circular never closes a PR by itself.
- **Large monorepos.** Recursive tree reads are capped at 100,000 entries. Pinned folders are
  read one by one, and the browser one level at a time, so the cap only bounds a single huge
  folder.

## Implementation notes

### Step 1: the editor at scale (2026-12-13)

**Measuring.**
- **Where.** The benchmark is `editor::tests::editor_scale` in metor-gpui, an ignored test run
  with `--release -- --ignored --nocapture`, over `METOR_EDITOR_CORPUS`. It isn't criterion:
  it needs the editor's private `Layout`, and an ignored test reaches it without exporting
  anything.
- **Real shaping, natively.** It shapes text with `gpui_platform::bench_text_system()`
  (cosmic-text, no display). To make that possible, `Layout` now takes a `WindowTextSystem`
  rather than a `Window`.
- **No wasm numbers.** Nothing here runs wasm with a text system, so those are an estimate of
  2–3× native, to be checked in the browser once step 4 opens long documents.
- **Corpus.** The numbers below are from Circular's own plans and `DESIGN.md`, concatenated
  and cut to size.

**Per-keystroke cost, native, ms:**

| KB | Before: key | After: key | After: Enter | Parse (full) | First layout |
| --- | --- | --- | --- | --- | --- |
| 10 | 0.37 | 0.10 | 0.03 | 0.08 | 4.4 |
| 100 | 2.96 | 0.32 | 0.15 | 0.75 | 42 |
| 200 | 6.65 | 0.68 | 0.34 | 1.6 | 84 |
| 500 | 28.2 | 1.72 | 0.88 | 4.1 | 181 |

At 100 KB, 0.32 ms natively is within the 4 ms budget even at several times slower in wasm.

**What was built.** §5's fixes 1–3 were all needed to clear the estimate for wasm:

1. **The shaped-line cache.**
   - Rows hold their shapes in an `Rc<Shape>` keyed by the line's text, kind, quote, gutter
     and run styles. A new layout reuses the previous one's shapes when the font, colors,
     width and scale match.
   - Lines are matched first with the row at the same index and the row as far from the end,
     with no allocation. Only misses build a key and look it up.
   - Measure and prepaint share one layout through `Layout::cached`.
   - gpui's own line cache already avoided reshaping, so the gain was in the per-line work
     around it.
2. **Paint only what shows.** Text, quote bars, code backgrounds and inline code are painted
   for the rows inside the content mask. `rects` starts at the first row it touches.
3. **Re-parse only what changed: `Highlight::edited`.**
   - **The span.** It re-parses from the blank line before the change to the blank line
     after it.
   - **Where a span may end.** A boundary must be a blank line that isn't code, followed by
     a line starting a block afresh: not indented, and not a list marker, since a list
     continues across blank lines. The property test found the list case.
   - **When it parses whole.** A change to a line with a fence, `<` or `]:`, or a document
     holding an HTML block or a link reference definition, is parsed whole.
   - **The check.** The property test `edits_match_a_full_parse` applies 6,000 random edits
     and asserts each equals a full parse. A 40,000-edit run passed, with 36,120 taking the
     incremental path.

**Fix 4 wasn't needed.** `circular-types`' `text::tests::long_session` (ignored) times the
CRDT. At 100,000 fragments, a local edit costs 2.2 ms and a remote op 5.2 ms, which would
miss the budget. But plan 13 snapshots an epoch every `snapshot_ops` (5,000) ops, so a
session stays under about 15,000 fragments. At 10,000 the costs are 0.16 ms and 0.24 ms. The
B-tree waits until sessions outgrow snapshots.

**What's left of the first-open cost.** A first layout shapes every line: 42 ms at 100 KB
natively. That's paid once when a page opens. Shaping only visible lines would need row
heights without shaping, which wrapping prevents.

**Not in CI.** Both benchmarks are ignored tests, run by hand. §10's "kept in CI" waits for a
CI runner that can afford them.

### Steps 2–5: model, sync, live files, the Docs section, search (2026-12-13)

**Model and wire.**
- **Keys.** A file's live document is keyed `repo_file:{repo}:{path}` (`Target::key`), without
  the branch. The branch moves when a review opens or ends, and the key must not, so
  `Doc.review` records the review and `Doc.target.branch` the branch saves go to.
- **Settings.** `Workspace.docs` is `DocsConfig { enabled, repos: repo → pinned folders }`. A
  repo in the map with no folders is browsed but not mirrored. Turning documents on with an
  empty map fills it with the repos of the workspace's issues, and pins `docs` in each that
  has one (gap-fill 1).
- **`Document.changed_at`**, not `updated_at`, which the wire golden caught clashing with the
  envelope's own field.
- **`SearchHit`** flattens a `HitTarget` tagged `kind` (`issue` or `document`), and a document
  hit carries its `Section { headings, offset }`. `SnippetSource::Section` has no fields,
  since the headings are on the hit.
- **Codes.** 3021 `DocPathTaken`, 3022 `DocHasDraft`, 3023 `DocNotMarkdown` and 4016
  `DocsNotPermitted`.

**Sync.**
- **One refetch kind, `docs`, keyed by repo.** It reads the tree at the default branch's head,
  re-reads only blobs that changed, writes the `Document` mirror and its text in one `Tx`,
  deletes what's gone, then asks live to refresh any open review of the repo. Its signals:
  a push to the default branch or a `circular/docs/*` branch, and `pull_request`,
  `pull_request_review` and `check_suite` whose head ref starts with `circular/docs/`. The
  full sweep enqueues it per docs repo, and repos no workspace covers any longer drop their
  mirror.
- **`document_text` caches the text sync read**, so the indexer never reads blobs from
  GitHub. This differs from §7.2's "a rebuild rereads blobs": a rebuild reads the cache.
- **Live from sync.** `SyncEngine::attach_live` gives sync the `Live` it refreshes reviews
  through; `Live::spawn` attaches itself, and tests call it directly.

**Live files.**
- **Commits** use `createCommitOnBranch` with `expectedHeadOid`. On a stale head the commit is
  retried if the touched paths' blobs are unchanged; otherwise it answers `doc_changed` and
  the session takes the branch's text as plan 13's merge does.
- **Co-authors.** A trailer takes the numeric id from the avatar URL (`/u/<id>`) for GitHub's
  `<id>+login@users.noreply.github.com`, and falls back to `login@users.noreply.github.com`.
- **A merged or closed review** starts a new epoch on the default branch that keeps the draft,
  and tells the room with `DocClosed`.
- **The writer check** is GitHub's viewer permission on the repo, cached per user and repo.

**Search.**
- `search_sections.headings` is jsonb, and `search_dirty_docs` is its own table rather than a
  column on `search_dirty`. `Tx` marks a document dirty whenever it is written.
- `is:doc` with no words lists documents by title. Any filter but `is:` and `repo:` excludes
  documents (§7.4).
- **Mentions** are served as `GET …/issues/{id}/mentions`, answering document ids.

**The Docs section.**
- **`LiveText`** (`views/live_text.rs`) is the live text the issue view and the doc page share:
  join, edits, follow, presence, the press that toggles a task, keys, the draft pill. The
  workspace's live documents are keyed by `Target::key()`. An issue's offline draft keeps its
  old storage key, so drafts kept before this change still load.
- **metor-gpui** gained `Editor::on_link`, which lets the host claim a clicked link before it
  opens as a URL, and `Editor::point_of`, where an offset was drawn, which the outline scrolls
  by (metor 43ae528c).
- **Routes.** `/{ws}/docs/{owner}/{repo}/{path…}`, with each path segment percent-encoded.
  The plan's `/{ws}/docs/{repo}/…` became owner and repo, since repo names alone can collide
  across owners.
- **Prompts.** New document and Rename or move ask in the Inspector: a header row whose query
  offers one row, "Create “…”" or "Move to “…”". Delete asks once with a one-row menu.
- **Shown at once (D103), with limits.**
  - A move goes to the new path at once and back if it fails.
  - A new document shows dimmed in the pinned tree until the server answers, then opens
    editing after its heading.
  - A deleted file is struck through in the pinned tree. The mark lasts for the browser
    session only, since nothing on the server says a review deletes a file. A field for it
    on `Review` is a follow-up.
- **Linked issues** show for any open file, pinned or not. They are read from the text on the
  client with `Reference::all`, so they follow the draft as it is typed.
- **The outline** folds with the issue page's properties column, sharing its setting.
- **Pinning** is in the page's actions menu, a browsed folder's right-click menu and the
  unpinned note's "Pin folder". All three follow the settings permission (gap-fill 5).
  Settings has the on/off switch and the choice of docs repos.
- **Search in the GUI.** The list's search shows up to five document hits under the bar,
  each opening at its section. The palette lists pinned documents by title.

**Not done.**
- **Issue references in the editor** (`#123`) aren't links yet. The highlighter doesn't mark
  them, so they open through Linked issues. The highlighter work belongs in metor-gpui.
- **The approval prompt** for the app's new permissions isn't shown. A missing permission
  answers `DocsNotPermitted` (4016), which the GUI shows as a toast.
- **Tests.** `db_ui_docs_pages_links_saves_and_mentions` covers the pinned documents, a page,
  a relative link, editing and ⌘S into a draft PR, New document, and "Mentioned in". The
  browser's tree and the struck-through delete are only exercised by hand.
