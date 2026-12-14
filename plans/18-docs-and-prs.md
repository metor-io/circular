# Plan 18: Documents and pull requests

Status: **decided, 2026-12-14.** The user settled the four decisions below (D179–D182). The
rest of this plan is how they were built; the gap-fills are choices made along the way.

Plan 14 put documents in repos and sent every change through a PR, but it treated the PR as a
side effect of saving: the first save opened it, the page edited the published text, and PRs
opened on GitHub were invisible. Plan 16 then synced PRs as objects. This plan makes the PR
the place a document is edited, and shows the Docs section every PR that touches documents.

- **Edit opens a PR first (D179).** The published text is static. Edit, or typing, asks for a
  PR title and opens a branch and draft PR before the editor opens, on the PR's text.
- **PR documents show (D180).** Files any open PR adds under a pinned folder list in the
  pinned tree with an `In #12` pill, and published documents an open PR changes get one too.
- **A switcher (D181).** The page shows the published text and lists the open PRs that have
  the file; picking one shows, and lets you edit, that PR's text. The route holds it as
  `?pr=12`.
- **Merging from the PR page (D182).** The document's PR state links to Circular's PR page.

**Inputs.** Plans 13 (live editing), 14 (documents, D135–D143), 16 (PR sync, D149–D163) and
17 (the PR page, D164–D178), and the GUI rules in `CLAUDE.md`.

## Decisions

| # | Decision | Amends |
|---|----------|--------|
| D179 | **Edit opens a PR first.** The document reads static until Edit or typing. With no open Circular PR for it, an Inspector asks the title (default `Docs: <title>`), and Circular creates the branch and draft PR as the user, then opens the editor on the PR's text. With one, Edit goes straight into it. One PR per document. A new document opens its PR first, as before (D140). Nothing autosaves to the default branch and nothing is edited without a PR. | D137's "the first save opens the PR" |
| D180 | **Documents from any open PR show in the Docs section.** New Markdown files an open PR adds inside pinned folders, whether Circular, GitHub or a local push opened it, list in the pinned tree with an `In #12` pill. Published documents an open PR changes get the same pill. | D139's "the pinned tree is the mirror" |
| D181 | **Published text with a switcher.** A document opens as the default branch has it. The header lists its open PRs (`2 open PRs ▾`, an Inspector); picking one shows that PR's text, editable live on its branch if the user can push. A document only PRs have opens on the first of them. The route captures the PR: `?pr=12`. | plan 14 §6.1's page |
| D182 | **Merging from the PR page.** The document's PR state links to `/{slug}/pull/{owner}/{repo}/{n}`. The document page has no merge button. | D137's "merging only on GitHub" |

## 1. Model

**A live document per branch.** `Target::RepoFile { repo, branch, path }` already held the
branch, but its key, `repo_file:{repo}:{path}`, didn't, so a file had one live document that
moved between branches as reviews opened and ended. Now the key is
`repo_file:{repo}:{branch}:{path}`: each PR's copy of a file is its own document, with its own
session and draft, and two PRs that change one file never share a draft. Migration 13 rekeys
stored `doc` objects and their events, and its down step keeps the newest document per file.

**`Doc.review` is gone** (plan 16 gap-fill 5). A document's PRs are the synced `PullRequest`
objects: the open ones whose revision changes the file, or whose head branch has a live
document of it. `live::Review` and `live::ReviewState` went with it; the header's state comes
from `PullHead`.

**`PullHead.docs`.** Each PR head carries the Markdown files its current revision changes,
`Vec<DocChange { path, status }>`, written with the revision (`DocChange::of`) and kept, like
`revision`, when a refetch rewrites the head. It is empty, and omitted on the wire, for PRs
that touch no documents. `PullHead::edits_docs` is true when it isn't, or when the head is a
`circular/docs/` branch, which a PR Circular just opened is before its first save.

**API.**

- `POST /workspaces/{ws}/docs/pull` (`OpenDocPull { repo, path, title }`) opens the document's
  PR, or answers the open one Circular already has for it, as `DocPull { pull, number,
  branch }`.
- `GET …/repos/{repo}/files?path=&pr=` reads a file as published, or as PR `pr` has it.
  `FileRead.pull` says which.
- `DocumentChanged` (create, move, delete) gains `pull: DocPull`, the PR the change went to.
- `CIR-3027 doc_needs_pull` (409): a document is edited only inside a PR.

## 2. Server

**The edit gate.** `Live::file_start`, which starts a session, refuses the default branch with
`doc_needs_pull`, so no session, draft or autosave runs there. `write_file` refuses it too, and
refuses a branch whose PR has ended: the draft stays, but saving it needs a new PR.

**Opening the PR** (`Live::open_pull`). A free `circular/docs/<path>` branch from the default
branch's head, an empty commit (`Start editing <path>`, since GitHub opens no PR between
identical branches), and a draft PR titled as asked, with the body
``Edited in Circular. `<path>`.``, all as the user. It then creates the resting `doc` for
(repo, branch, path), which ties the PR to the document before any revision changes the file.
The handler refetches the new PR through sync with source `circular` and the user as actor, so
the response and the replica have it at once (D103). An open Circular PR for the path is
answered instead of opening a second.

**Create, move and delete** commit on the document's Circular PR, opening one when there is
none, and return the `DocPull`. A new document's PR is its own.

**Reading** with `?pr=` reads the PR head: by branch for a same-repo open PR, and by its head
commit for a fork's or an ended one.

**The browser** lists files only open PRs have: those a PR's `docs` adds, and those with a live
document on an open PR's head branch.

**Sync coverage (D180).** `Workspace::pull_repos` is a workspace's review repos and, when
documents are on, its docs repos, each with its days kept after a PR ends (14 for docs repos).
`ReviewScope`, the hourly and daily PR passes, and the bootstrap all use it, and the bootstrap
runs when the docs settings change as well as the review settings. So a docs repo's PRs sync
even when it isn't a review repo.

**The replica.** `pulls_in!` adds a third clause: a PR of one of the workspace's enabled docs
repos that edits documents (non-empty `docs`, or a `circular/docs/` head), open or ended within
14 days. The watch hub's join test matches it with `DocsConfig::includes`. A docs repo's code
PRs are synced but stay out of the replica unless it is also a review repo or they close one of
the workspace's issues.

## 3. Client

- `Client::read_file(ws, repo, path, pr)` and `Client::open_doc_pull`.
- `Replica::doc_pulls(repo, path)`: the open PRs that change the file or edit it on their
  branch, by number. `Replica::pull_numbered(repo, n)`.
- `Replica::pull_documents(&DocsConfig) -> Vec<PullDocument>`: files only open PRs have, under
  pinned folders and not mirrored, each with the PRs that have it.

## 4. GUI

**Route.** `DocPath.pr: Option<u64>`, written and read as `?pr=12`. A page is (repo, path,
pr); changing any of them opens a new page.

**The published page.** Static: a press doesn't open the editor or toggle a task, the spelling
menu offers only "Add to the dictionary", and no live document is joined. Edit (the header's
button, `E`, or typing a printable key) runs D179's flow:

1. With an open PR on a `circular/docs/` branch for the file, go to `?pr=n` and edit there.
2. Otherwise an Inspector prompt, anchored at the click or centered for a key, headed "Open a
   pull request to edit", with the query `Docs: <title>` and one row, `Open pull request “…”`.
3. Picking it sends `open_doc_pull`; the Edit button reads "Opening a pull request…" at once
   (D103), and on the answer the page goes to `?pr=n` and opens the editor at the end.

**A PR's page.** Reads the PR's text, joins its live document, and edits in place as before.
Editing a PR that has ended says so and doesn't open the editor.

**The header.** Beside the participants: the PR's state when one is shown (`Draft PR #12`,
`In review #12`, `Approved`, `Checks failing`, `Has conflicts`, `Merged in #12`,
`#12 was closed`), which opens Circular's PR page (D182); the switcher (`1 open PR ▾`,
`2 open PRs ▾`, or `#12 ▾` on a PR), whose Inspector lists Published and each open PR, the
shown one checked; and Edit, always drawn for an editable file so nothing moves, dimmed while
editing.

**The pinned tree.** Each mirrored document carries a pill when open PRs have it: `In #12`, or
`In 2 PRs`. After them come the files only PRs have, by file name (the mirror holds titles only
for published files), with their pill; they open on their first PR. An unsaved draft on any
branch marks the row. `DocsView::listed` gives tests the rows and pills.

**A document only PRs have** opened without `?pr=` (a pasted link, a stale bookmark) fails to
read on the default branch and replaces its route with its first PR.

## 5. Tests

- `tests/docs.rs`
  - `db_api_docs_edit_opens_a_pull_request_first`: joining the published text is
    `doc_needs_pull`; `open_doc_pull` opens a branch and a draft PR as the user with nothing on
    the default branch; the replica lists the PR for the file; a second Edit gets the same PR;
    saves commit on its branch; a GitHub push merges into the draft; once merged the mirror
    has the text, the draft's save is refused, and the next Edit opens a new PR.
  - `db_api_docs_from_any_pull_request`: in a docs repo that isn't a review repo, a GitHub PR
    adding `docs/guide.md` and one changing `docs/a.md` enter the replica and a code-only PR
    doesn't; `pull_documents` lists the guide with `[12]`; `doc_pulls` gives `[13]` for
    `a.md`; the browser lists the guide; reads give the published text, #13's and #12's.
  - `db_api_docs_create_move_and_delete`: as before, through `DocumentChanged.pull`.
- `tests/ui.rs`
  - `db_ui_docs_pages_links_saves_and_mentions`: `E` on the published page opens the title
    prompt and edits nothing; Enter opens the PR, goes to `?pr=n` and opens the editor; typing,
    Escape and ⌘S save on the PR's branch, leaving `main` alone.
  - `db_ui_docs_pull_request_documents_in_the_tree`: a GitHub PR's new file lists by name with
    `[12]` and the changed one with `[13]`; `?pr=13` shows #13's text; the new file opened
    without `?pr` goes to #12.
  - `db_ui_docs_spelling_fixes_and_learns_words`: a fix on the published text does nothing; on
    the PR's text it applies.
- Unit: the route round-trips `?pr=`; `pull_status` reads as §4 says; the wire golden pins
  `PullHead.docs` and the per-branch doc key.

## Gap-fills (flag any you disagree with)

1. **One live document per branch,** keyed with the branch, rather than one per file that
   follows the open review. Two PRs editing a file would otherwise share one draft.
2. **The new PR's empty commit.** GitHub refuses a PR with no commits, so opening one commits
   `Start editing <path>` with no changes. It shows in the PR's history.
3. **A Circular PR is one on a `circular/docs/` branch.** Edit joins only those; GitHub PRs
   are reached through the switcher. A document with two Circular PRs (one opened before this
   plan, say) joins the lowest-numbered.
4. **Docs repos' PRs sync with 14 days after ending,** the review default, and their code PRs
   are stored but kept out of the replica. The cost is a PR pass per docs repo; a docs-only
   repo with heavy code traffic would pay for PRs nobody sees.
5. **Files only PRs have are listed by file name,** not title: the mirror covers the default
   branch only, and reading each PR's file for its heading costs a request per file.
6. **Typing on the published page opens the PR prompt** and drops the key; it doesn't seed the
   draft.
7. **Moves and deletes still need no prior Edit:** they open the document's PR themselves, as
   D140 did.

## Implementation notes

**2026-12-14.** Built in one pass.

- `circular-types`: `Target::key` with the branch and `Target::branch`; `Doc.review`,
  `live::Review` and `ReviewState` removed; `PullHead.docs`, `DocChange`, `edits_docs`,
  `changes_doc`, `head_in_repo`; `DocsConfig::includes`; `Workspace::pull_repos`; the API types
  above; `CIR-3027`.
- `circular-github`: the fake keeps one store of PRs (`FakePr`); `createPullRequest` refuses a
  PR with no commits as GitHub does, and `push_file` moves the open PRs headed at its branch.
  The files module's PR query, which only `Doc.review` used, is gone.
- `circular-server`: `live/files.rs` (the gate, `open_pull`, commands returning
  `DocCommitted`), `http/files.rs` (`?pr=`, `POST …/docs/pull`), `sync/pulls.rs` and
  `sync/revisions.rs` (`pull_repos`, `docs`), `replica.rs` and `hub/stream.rs` (the docs
  clause), migration `m20261214_000013_doc_branches`.
- `circular-ui`: `route.rs` (`?pr=`), `views/docs.rs` (the flow, header, switcher and tree),
  `workspace.rs` (`open_doc_pull`).

**Left for later.**

- A draft whose PR ended can't be saved; carrying it into a new PR would need a rebase of the
  draft onto the default branch. Today the save says to press Edit, which opens a new PR on
  the published text, so the old draft's unsaved edits stay only in the old document.
- Sessions running on the default branch before this plan can no longer save. Migration 13
  keeps them; they read as stale drafts.
- A PR's page that nobody has joined re-reads when the PR's object changes, not on every push
  to its branch; joined pages follow pushes live as before.
