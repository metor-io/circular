# Circular

A Linear-style front end for GitHub issues. GitHub stays the database: issues, sub-issues,
dependencies and a GitHub Project (v2) hold the work, and a TOML block hidden in an HTML comment at
the end of each issue body holds what GitHub can't type. A server syncs GitHub into Postgres and
serves gpui clients (web and native). Read `DESIGN.md` for the idea and `plans/` for how it is
built.

## Working with the user

- **The user makes the consequential design decisions.** `plans/00-overview.md` holds the
  binding decision log (D1…). Check it before proposing anything. When a choice it doesn't settle
  has real consequences (wire formats, schema, config keys, UX direction, durability), ask with
  options and a recommendation rather than deciding inline. Record small choices you make
  yourself in the relevant plan's gap-fills or implementation notes.
- **Large chunks, few test runs.** Iterate with `cargo check`; run tests, clippy and builds once
  per chunk of work, not after every edit.
- **Commits** end with a `Co-Authored-By:` trailer. Never push without being asked.

## Layout

| Crate | What it is |
| --- | --- |
| `circular-types` | Model types, the metadata block codec, the field-change log rules, the `CIR-NNNN` registry. The query language (`query`), shared by the replica and the server. Builds for wasm. |
| `circular-auth` | Session keys, biscuit minting and the policy, AES-GCM sealing of stored tokens, PKCE. Adapted from metor-ci-auth. |
| `circular-github` | The GitHub App client: JWT and installation tokens, GraphQL and REST with rate limits, sync's queries, aliased mutation batches, webhook verification. `FakeGitHub` behind the `testing` feature. |
| `circular-server` | `db` (schema, migrations, the write transaction `Tx`), `sync` (webhook inbox, refetch queue, writers, reconciliation, team sync, setup, and writes to GitHub: inline edits, the write-job queue, status sync), `auth` (sign-in, sessions, membership, user tokens), `http` (the axum API), `hub` (the watch hub, adapted from metor-ci), `replica` (what a workspace snapshot holds) and `search` (the index of issue text and vectors, the indexer, hybrid queries). |
| `circular-client` | The typed HTTP client, the reconnecting workspace `Watch`, `Replica`, the pure reducer the GUI wraps, and `Pending`, the optimistic overlay beside it. Builds for wasm. |
| `circular-ui` | The GUI (plan 07): a platform-neutral gpui app on metor-gpui. `app` (the root view, routing, key dispatch), `workspace` (the live replica and pending overlay, edits), `layout` (the list's pure grouping), `board` (the board's pure core: cells, placement, navigation), `timeline` (the timeline's and charts' pure core: rows, brackets, links, the scheduling graph), `keys` (every binding), `views` (list, board, timeline and charts, issue view, docs, create, palette, settings, setup; `live_text` is the live Markdown the issue view and docs share). Web only for now (D100). Builds for wasm. |
| `circular-web` | The wasm entry point and `index.html`; `just web` builds it into `dist/`, which `circular --features web` embeds. |
| `circular` | The binary: `serve`, `migrate` and `auth init`. |

Plans 01–08 built these. Later plans add cycles, the timeline and the rest of the CLI (D50).

## Commands

Everything runs inside `nix develop`. It provides the toolchain (stable 1.100, with the wasm32
target), Postgres 17 with pgvector, just and cargo-nextest. Nix only sees files git knows about,
so `git add` new files before building through the flake.

```sh
just db-up          # dev Postgres on 127.0.0.1:54339, data in .dev/pg (DATABASE_URL is set by the shell)
just test           # cargo nextest run --workspace (needs db-up)
just check          # clippy -D warnings, plus a wasm32 check of circular-types, circular-client, circular-ui and circular-web
just gen-errors     # after adding error codes: updates codes.lock and docs/errors.md
just migrate        # runs `circular migrate` (up by default)
just web            # the web GUI bundle into dist/ (wasm-bindgen, wasm-opt, hashed names, br/gz)
just build-web      # the release binary with the GUI embedded
just web-dev        # a quick GUI build into dist-dev/: no LTO, wasm-opt or compression
just dev            # serves .dev/demo with the GUI read from dist-dev/ (`serve --web-dir`)
cargo nextest run -E 'test(/^live_/)'   # live GitHub suite; skips unless CIRCULAR_LIVE_* are set (plan 02 §8.2)
```

The dev shell sets `CIRCULAR_MODEL_DIR` to the pinned bge-small model (D93), which
`db_api_search_bge` uses. Other tests use the hash embedder (D95). It also sets
`CC_wasm32_unknown_unknown` to an unwrapped clang: the editor's syntax grammars are C (plan 15).

Postgres tests use `#[sqlx::test(migrations = false)]` and call `db::migrate`. Their names start
with `db_`, which `.config/nextest.toml` limits to 4 at a time; `db_api_` tests run one at a time.
`tests/support` serves the real API over `FakeGitHub` for the `api`, `writes` and `search`
suites; write tests run queued jobs with `SyncEngine::drain_jobs`, and search tests index with
`Search::index_now`. The `ui` suite drives the GUI (`circular_ui::app::Root`) in a gpui `TestAppContext` against
that server: `db_ui_` tests run one at a time, wait with `Ui::wait` (which also advances gpui's
test clock, so timers fire), and use `platform`'s in-memory history and storage off the web.

## Code style

- **Rust Style Guide and API Guidelines.** No free-standing constructor functions: use `new`,
  `with_*`, `From`/`TryFrom`, or `Default`. Free functions that are really methods belong on the
  type. Take `&str`/`&[T]`/`impl AsRef<Path>`. Implement standard traits where they fit.
- **Simple and data-oriented.** No single-impl traits, forwarding wrappers, or unvaried generics.
  Prefer enums for closed sets, plain data over hidden state, and early returns over nesting.
- **Comments read like std docs.** Start with a one-line summary. Explain why, not what. No
  filler words, changelog comments or arrow shorthand. Every public item in a library crate gets
  a doc comment that says something useful. A decision reference (`D38`) is fine when it points
  to the rationale.
- **Errors** use thiserror plus miette, and every variant has its own globally registered code,
  `CIR-NNNN` (`circular_types::codes`). Use `coded_diagnostic!`, not `#[diagnostic(code(..))]`.
  Ranges: 1xxx validation, 2xxx auth, 3xxx server and database, 4xxx GitHub and sync, 50xx
  client, 51xx–52xx CLI and config. Never renumber, remove or reuse a code. Messages are
  lowercase with no trailing period.
- **GUI shapes are metor's (D102).** Rounded rectangles only, never circles or pill-shaped
  (`rounded_full`) ends, including chips, buttons, badges, avatars and swatches. Use
  metor-gpui's sizes: `CONTROL_HEIGHT` (28) for buttons, `CONTROL_HEIGHT - 4.0` for chips,
  `CONTROL_RADIUS` (4) for controls, `PILL_RADIUS` (3) for pills and 6 for cards and popups.
  Colors come from the theme. Circles drawn as data, such as the sub-issue progress ring,
  are the exception.
- **Text sizes come from the type scale** in `views::common`: `TEXT` (12, metor's
  `LABEL_SIZE`, set on the root), `SMALL` (11), `HEADING` (14) and `TITLE` (20). Never a
  literal. A `TextField` that edits larger text takes the same size with `font_size`.
- **Wire stability:** `crates/circular-types/tests/wire.rs` pins every kind's JSON. If one
  changes unexpectedly, something broke.

## GUI design rules

Learned from browser passes on plan 07. They bind all GUI work, with the shape and type rules
above.

- **Edit in place, as Linear.** A title or description edits where it is shown. There is no
  box or hint line, and the size, line height, wrapping and placeholder text match what is
  shown. Entering or leaving an editor must not move anything on the page.
- **Leaving an editor keeps what was typed.** A click elsewhere, Escape or ⌘Enter saves. Enter
  starts a new line in prose and saves a one-line field. There are no discard prompts.
- **A caret only while focused.** Idle fields draw with `TextField::static_element`.
- **Every menu is metor's `Inspector`.** One opened by a click is anchored at the click, and
  one opened by a key is centered. It closes, fading, where it was.
- **Writes show at once (D103).** Nothing waits on GitHub before it appears.
- **Fit to content, not fixed widths.** A column is as wide as its widest entry, with no dead
  gaps. Group headers span the row. Hierarchy shows as Linear's: a nested row is indented
  whole, with its connector.
- **Check alignment by measuring.** Centered text and badges must look centered. Measure a
  screenshot rather than trusting the layout code.
- **Share widgets with metor-ci.** Use metor-gpui's widgets and style them as metor-ci does,
  like the `selector`'s track and knob. Fix a shared widget in metor-gpui (the
  `sphw/circular-widgets` branch), not with a local workaround, and keep that branch a
  superset of the metor-gpui rev metor-ci pins.

## Storage rules

- Everything is an object in one `objects` table (D53, D59), keyed by GitHub node id for mirrored
  kinds and by `prefix_ULID` for Circular's own (plan 01 §2).
- `Tx` is the only writer of `objects`, `events` and `field_events`, and the only caller of
  `nextval`. It assigns the xid before the first `nextval`; the watch horizon depends on it.
- `session` and `user_token` are private: their events carry no payload, enforced by a CHECK.
- `pull_viewer` is the third class: payload-bearing but owner-routed (D150). The hub sends a
  viewer only to its owner's streams, for pull requests in their replica; search never indexes
  it; its deletes carry no payload, so the hub routes them by the ids it sent.
- Writes to GitHub never store what they sent: they refetch through sync's writers with source
  `circular` and the acting user (plan 05 §1), so the store holds only what GitHub holds.
  The one exception is a move's position key, stored once GitHub accepts the move (D111).
- `search_docs` and `search_dirty` are derived from `objects` and can be rebuilt at will. `Tx`
  marks an issue dirty whenever it or one of its comments is written.
- The metadata codec must keep `MetaState::split(join(p, m)) == (p, Valid(m))`. A proptest runs
  10,000 cases of it.
