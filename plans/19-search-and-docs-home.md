# Plan 19: Instant search and the Docs home

Status: **decided, 2026-12-15.** The user settled the five decisions below (D184–D188) after
using the app: search should feel the same, and instant, on Issues, Pull requests and Docs, with
completion for filters; and the Docs screen was hard to use with deep trees. The rest of this
plan is how they were built; the gap-fills are choices made along the way.

- **Instant search (D184).** Every keystroke matches the replica at once; the server's search
  is asked with no delay, and its hits slot in below the local ones.
- **One bar (D185).** The Issues, Pull requests and Docs pages share one search bar, each over
  its own kind. The ⌘K palette searches all three with the same pieces.
- **Filter completion (D186).** The bar suggests filter keys as they're typed, then values the
  replica holds, in an Inspector under the caret.
- **A Docs home (D187)** with the bar on top and each pinned folder's documents by title.
- **A column browser (D188)** on the home's Browse tab, replacing the document page's tree.

**Inputs.** Plan 06 (the query language and the server's search), plan 07 (the shell and its
query bar), plan 14 (the Docs section), plans 17 and 18 (the Pull requests view, PR documents),
and the GUI rules in `CLAUDE.md`.

## Decisions

| # | Decision | Amends |
|---|----------|--------|
| D184 | **Local first, server merged, no debounce.** Each keystroke matches the words against the replica at once (titles, keys such as `ci#12`, document paths). The words go to the server with no delay; a request for words the field no longer holds is cancelled and its answer dropped. Server hits slot in after the local ones, which keep their places. | Plan 06 §5's debounce; plan 07's wait for the server |
| D185 | **One bar** on Issues, Pull requests and Docs: one filter language, one completion, one instant search, each page over its kind (`is:issue`, `is:pr`, `is:doc`). The palette searches all three together with the same pieces. | |
| D186 | **Completion of filters:** keys of the page's kind, then after `key:` the key's words and the replica's names, in metor's Inspector under the caret. Arrows move, Tab or Enter takes, Escape closes. Nothing on the page moves. | |
| D187 | **The Docs home** at `/{slug}/docs`: the bar, then a section per pinned folder listing its documents flat by title, with the path muted on the row. PR-only documents keep `In #N`. | Plan 14 §6.1's pinned tree |
| D188 | **Browse, a tab beside Pinned:** Finder's columns, repo › folder › … › file, scrolling sideways, walked with the arrows. The document page loses its tree; its header's path links back to the browser at each folder. | D139's repo browser; plan 14 §6.1 |

## 1. The search (`circular-ui::search`)

One `Search` entity per bar, and one for the palette while it is open. It holds a scope
(`Issues`, `Pulls`, `Docs` or `All`), the words, the replica's hits for them, and the server's
latest answer.

- **Words.** `search::words` takes the query's text terms (`Query::parse(..).text`), lowercased
  and unquoted. Text that doesn't parse, such as a filter half typed, searches as typed.
- **The local matcher** (`search::score`, pure). Every word must match: a word that is the
  candidate's key (`ci#12`, `#12`) scores 100; a word the title starts with scores 12 (first
  word only); a word that starts a word of the title or path scores 8; a word found anywhere in
  the title or path scores 2. `search::local` ranks the replica's issues (the workspace's
  items), pull requests and mirrored documents by score, then shorter title, then title.
- **The server.** `Search::set_text` recomputes the local hits and, when the words changed,
  replaces the request task at once: `GET …/search?q=<scope filter> <words>&limit=200`.
  Dropping the old task cancels its request; an answer whose words aren't the current ones is
  dropped. The answer brings the hits, one-line snippets and, for documents, the section offset.
- **Merging** (`search::merge`, pure). The local hits in their order, then the server's that
  aren't among them, in its order. The server's last answer stays until the next one arrives,
  so the rows below the local hits don't blink on every key.
- **The replica changing** re-matches the local hits while there are words.

## 2. The bar (`views::query::QueryBar`)

The bar keeps what it was: the field, the query parsed and resolved per keystroke with errors
underlined, and the Display button. What changed:

- `QueryBar::with_scope(workspace, q, placeholder, scope, home)`; `new` (issues) and `pulls`
  keep their signatures, so the list, board, timeline and Pull requests pages are unchanged.
- **Results at once.** `results` (issues, in search order), `pull_hits` (a set, since the Pull
  requests view keeps its own order) and `doc_hits` are `Some` as soon as there are words,
  from the merged hits. The list's Results group, the board and the timeline read `results`;
  the Pull requests view reads `pull_hits` as before.
- **Completion.** On each render with focus, `complete::suggest(text, caret, scope, vocab)`
  gives the suggestions for the term the caret ends. Open, they are an Inspector in its new
  completion mode (metor-gpui `Inspector::set_completion`): passive, no search field of its
  own, never focused, anchored at the caret as the term began. Typing in the same term changes
  its rows in place; a new term opens a new one; no suggestions, a selection, or losing focus
  closes it. Up and Down go to the menu; Tab takes the selection; Enter takes a value, or a key
  the arrows chose; Escape closes it until the text or caret moves. A click on a row takes it.
- **Taking a suggestion** rewrites the term's range (`Suggestion::apply`): a key becomes
  `label:` with the caret after the colon, which opens the values; a value is quoted when it
  has spaces or commas and followed by one space.

## 3. Completion (`circular-ui::complete`, pure)

- **Keys** by scope (`complete::applies`): issues have `status is assignee author repo label
  milestone priority estimate cycle start target has parent type involves`; pull requests have
  `is assignee author repo label milestone state draft review reviewer reviewed-by involves
  checks queue stack viewed`; documents have `repo`; the palette all. A word of letters that
  starts a key's name suggests it.
- **Values.** `Key::keywords` (in `circular_types::query`, beside the parser that reads them)
  holds each key's fixed words; `is:` narrows to the page's kind. `Vocab::of(replica)` holds the
  names: statuses, labels with their colors, logins, repos (`owner/name` when names clash),
  milestones, iteration titles and issue types. Values that start with the typed prefix come
  first; failing any, values that contain it. A comparison (`>=`) and earlier alternatives of
  the same filter (`label:bug,`) are kept, and a value already taken in it isn't offered again.
  A value typed in full that is the only match closes the menu.

## 4. The palette

The palette's rows before typing are its commands. The first section header is the provider
(`InspectorRow::query_rows`): once something is typed it answers with the jump row (a pasted
GitHub link or `repo#12`), the commands whose labels hold the text, the search's Issues, Pull
requests and Documents (up to 50 each, local first), then looser fuzzy matches of commands.
`query_revision` follows the search's revision, so the server's hits re-ask the rows when they
arrive. A document hit from the server opens at its section.

## 5. The Docs home (`views::docs`, `views::docs::home`)

**Routes.** `Route::Docs { ws, at, q }`:

- `/{slug}/docs[?q=]` is the home on Pinned;
- `/{slug}/docs/{owner}/{repo}[/{folder…}]` is the home on Browse, at that folder (the repo's
  root when none);
- `/{slug}/docs/{owner}/{repo}/{file.md}[?pr=]` is the document, as before.

`q` is the bar's text and is written for the home's routes; typing replaces the route.

**The page.** The header is the Issues and Pull requests pages': "Docs", then a `Pinned |
Browse` selector, and New document on the right. Then the bar, its note, and the body: the
search's results while the bar has words, else the tab.

- **Pinned.** A section per docs repo's pinned folder, labelled `docs/` (the repo's name for
  its root, `repo › docs/` when there are several docs repos), listing every document below it
  flat, by title, with its path below the folder muted on the row. A document under nested
  pinned folders lists under the deepest. Documents only open PRs have list by file name with
  their `In #N` pill (D180); unsaved drafts carry their mark; deletions in a PR are struck
  through; documents being created show muted at once. The bar's filters (`repo:`) apply.
- **Results.** The search's documents, local first, filtered by the bar, each with its full
  path and the server's snippet.
- **Browse.** Columns: the docs repos, then the repo's root and each folder down to the
  selection, each its own column, as wide as its entries (200–320). Folders list first. The
  selection and its ancestors are lit. A click on a folder selects it and opens its column; on
  a Markdown file opens it; on another file opens it on GitHub. A right-click on a folder
  offers a new document in it and pinning it, as the old browser did. The row of columns
  scrolls sideways and follows the selection.
- **Keys** (`keys::Scope::Docs`): `/` the bar, `1` and `2` the tabs, `J`/`K` or the arrows
  through the rows, Enter opens. On Browse, Up and Down move in the selection's column, Right
  goes into a folder, Left out to its parent, Enter opens a file. A folder chosen by key goes
  in the route (replacing it), so the URL and the document header's links agree.

**The document page** has no tree. Its header starts `Docs › owner/repo › docs › design ›
sync.md`: Docs opens the home, the repo and each folder open the browser there.

## 6. metor-gpui

`Inspector::set_completion`, `confirm_selected` and `selected_label` on
`sphw/circular-widgets`: a completion inspector draws no input bar, takes no focus and doesn't
track it, and a row's mouse-down doesn't focus it, so the host's field keeps the keys.

## 7. Tests

- Unit: `search` (words, scores, merging), `complete` (keys by page, values from a vocab,
  applying a suggestion mid-text, nothing inside a word), `views::docs::home` (deepest pinned
  folder, paths below a folder, the browser's column chain), the route round-trips `?q=` on the
  home and the browser.
- `tests/ui.rs`
  - `db_ui_search_is_instant_and_completes_filters`: setting `Seco` gives `[i2]` in the same
    update, before the server has answered; `body` has no local hits and gets both issues from
    the server; `/`, `lab`, Tab, `b`, Enter writes `label:bug `, filters the list and puts it
    in the route; the palette finds `Firs`.
  - `db_ui_docs_home_lists_pinned_documents_and_browses`: Pinned lists `Alpha` (`a.md`) and
    `Sync design` (`design/sync.md`) under `docs/`; the bar finds `sync` at once and
    `webhooks` from the server; `2` goes to Browse at the repo; Right, Down, Right, Right and
    Enter walk to `docs/design/sync.md` and open it, the route following each folder; the
    folder's URL opens the browser again and `1` goes back to Pinned.
  - The docs tests that built routes take `q`.

## Gap-fills (flag any you disagree with)

1. **Merging keeps local hits on top**, in local order, and appends server-only hits in the
   server's order. A local hit the server ranks first doesn't move up: stability over rank.
2. **The server's previous answer stays while the next is in flight,** rather than clearing on
   each key. Its rows may briefly not match the newest words; they're below the local hits and
   replaced when the answer arrives.
3. **Only the words go to the server,** with the page's `is:` filter. The page applies the
   other filters to what comes back, as it does locally, so a half-typed filter never makes the
   server answer `query_invalid`. The cost: the server's 200 best for the words may miss
   matches a filter would have narrowed to.
4. **Key suggestions start after one letter,** and Enter doesn't take a key until the arrows
   chose it: a word like `st` stays a word to search when Enter sends the keys to the page.
   Tab always takes.
5. **The completion menu stays where it opened** while its term is typed, rather than following
   the caret, and anchors at the caret's last painted place.
6. **The palette with nothing typed lists only commands.** Before, it listed every issue, pull
   request and document; now they come from the search once something is typed.
7. **Places on Pinned read below the pinned folder** (`design/sync.md` under `docs/`); results,
   which mix folders, show the full path.
8. **Browse goes to the last folder browsed,** else the first docs repo's root; there's no
   empty Browse route. The repos column is always first, so another repo is one click away.
9. **The docs tree settings are gone** (`docs_tree_width`, `docs_tree_collapsed`); saved
   settings that have them load as before, since unknown keys are ignored.
10. **Results on the Docs home list mirrored documents only**: the server indexes the default
    branch, and PR-only documents are on Pinned with their pill.

## Implementation notes

**2026-12-15.** Built in one pass.

- `circular-types`: `Key::all`, `Key::keywords`.
- `circular-ui`: `search.rs` and `complete.rs` (new); `views/query.rs` (the bar on `Search`,
  completion); `views/palette.rs` (the provider); `views/docs.rs` (no tree; the header's path;
  the bar) and `views/docs/home.rs` (new: Pinned, results, the browser and its keys);
  `route.rs` (`Docs.q`, `Route::docs`); `keys.rs` (`Scope::Docs`); `settings.rs` (tree settings
  removed); `views/list.rs` (`ListView::bar`).
- metor-gpui `a398f676` on `sphw/circular-widgets`: the completion inspector.

**Left for later.**

- The local matcher reads titles, keys and paths only; issue bodies the replica holds for open
  views aren't matched locally, so body words wait for the server.
- Completion of `parent:` (an issue key) and dates beyond `today`.

**After the first browser pass.**

- The suggestions open just below the bar, their rows' text in line with the start of the term
  they complete (metor-gpui's `TextField::position_for_offset`), not at the caret.
- Words holding `:` are half-typed filters: the replica still matches them, but they don't go to
  the server, which refuses them. A failed search shows in the muted line under the bar, never as
  a toast, and the query's own error there is muted; the field marks its range in red.
- `circular serve` falls back to `CIRCULAR_MODEL_DIR` when the config names no `model_dir`, as
  `database_url` falls back to `DATABASE_URL`. The dev shell sets it, so `just dev` searches by
  meaning. Tests build `Search` directly and keep the hash embedder (D95).
