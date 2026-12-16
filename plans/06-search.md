# Plan 06: Search

Plan 06 adds search over a workspace's issues:

- a query language of structured filters and free text, parsed and evaluated in
  `circular-types`, so the GUI and the server agree on what a query means (D14, D94)
- a full-text index over titles, bodies and comments in Postgres (D96)
- one bge-small vector per issue, computed in-process with candle and stored with pgvector
  (D13, D34, D35, D93)
- hybrid ranking: full-text and vector results fused with reciprocal rank fusion (D14)
- `GET …/search`, its client method, and a container image that carries the model (D93)

The search box, palette and filter chips are GUI work for plan 07. The CLI's `search` command
comes in plan 12.

## 1. Overview

```text
 Tx writes an issue or comment ──▶ search_dirty (same transaction)
                                         │ indexer, debounced
                                         ▼
                      search_docs: tsvector (title A, body B, comments C)
                                   embedding vector(384), text hash, model

 client: parse "is:open label:bug flaky login"
         filters ──▶ evaluated on the replica at once (D94)
         text    ──▶ GET /workspaces/{ws}/search?q=…
                                         │
          server: parse, FTS top 200 ∪ vector top 200 (this workspace's items)
                  apply filters, fuse (RRF), snippets ──▶ ranked hits
```

- **The index is derived data, not objects.** `search_docs` is keyed by issue id and rebuilt
  from `objects` at will. It sends no events and never reaches clients.
- **Issues are indexed once, searched per workspace.** An issue can sit in several workspaces
  (D55). Its document is shared; every query joins the workspace's `project_item` rows, so a
  search sees exactly what the workspace's members see (D29).
- **The text in the index is Circular's own copy** of what sync stored. Nothing leaves the
  server (D13).

## 2. The query language (`circular-types::query`)

A query is whitespace-separated terms. A term is a filter `key:value`, a negated filter
`-key:value`, or text. Values may be quoted (`label:"good first issue"`). Commas mean any of
(`label:bug,ui`). Repeating a key means all of (`label:bug label:ui`).

| Key | Values | Matches |
| --- | --- | --- |
| `status:` | an option name, or a category (`backlog`, `unstarted`, `started`, `done`, `canceled`) | the item's status |
| `is:` | `open`, `closed`, `blocked`, `blocking`, `parent`, `child`, `stale` (no update in 30 days) | issue state and relations |
| `assignee:` | a login, `@me`, `none` | any assignee |
| `author:` | a login, `@me` | the author |
| `repo:` | `name` or `owner/name` | the repo |
| `label:` | a label name, `none` | any label |
| `milestone:` | a title, `none` | the milestone |
| `priority:` | `urgent`, `high`, `medium`, `low`, `none`; `>=high`, `<medium` | the priority |
| `estimate:` | a number or T-shirt size, `none`; `>3`, `<=5` | the estimate |
| `cycle:` | `current`, `next`, `previous`, an iteration title, `none` | the iteration |
| `start:`, `target:` | `2027-01-31`, `today`, `<2027-02-01`, `>=today`, `none` | the date |
| `has:` | `estimate`, `start`, `target`, `cycle`, `parent`, `predecessors`, `assignee`, `label` | the field is set |
| `parent:` | `repo#12`, `owner/repo#12` | the parent |
| `type:` | an issue type name | the issue type |

- **Text** is every term that isn't a filter. `repo#123`, `owner/repo#123` and `#123` as text
  also match that issue exactly, and an exact match ranks first.
- **Errors.** An unknown key, an unknown option or a malformed value is a `QueryError` with the
  term's byte range, so the GUI can underline it. The server answers `query_invalid` (422).
  Text that only looks like a filter (`http://…`, `a:b` with an unknown key and a non-word
  value) stays text.

```rust
pub struct Query {
    pub filters: Vec<Filter>,       // all must hold
    pub text: String,               // the remaining terms, joined by spaces
    pub refs: Vec<IssueRef>,        // exact issue references found in the text
}

pub struct Filter { pub negated: bool, pub any_of: Vec<Predicate> }

impl Query {
    pub fn parse(s: &str) -> Result<Self, QueryError>;
    /// Resolves names against the workspace: option names, logins, labels, iterations.
    pub fn resolve(&self, ctx: &Context) -> Result<Resolved, QueryError>;
}

impl Resolved {
    pub fn matches(&self, issue: &IssueHead, item: &ProjectItem, ctx: &Context) -> bool;
}
```

`Context` borrows what resolution and matching need: the workspace, users, labels,
milestones, repos, the caller's user id for `@me`, today's date, and a way to look up other
issues (for `is:blocked`, which needs the blocker's state). `circular-client::Replica` and the
server both build one; the client from its tables, the server from the workspace's snapshot
query (plan 04's `replica::read`), cached per request.

## 3. The index

### 3.1 Schema

```sql
CREATE TABLE search_docs (
  issue       text PRIMARY KEY,
  tsv         tsvector NOT NULL,
  embedding   vector(384),           -- NULL until embedded, or with no model
  text_hash   bytea,                 -- hash of the embedded text, to skip unchanged issues
  model       text,                  -- which model made the embedding
  indexed_at  timestamptz NOT NULL DEFAULT now());
CREATE INDEX search_docs_tsv ON search_docs USING gin (tsv);
CREATE INDEX search_docs_embedding ON search_docs USING hnsw (embedding vector_ip_ops);

CREATE TABLE search_dirty (
  issue  text PRIMARY KEY,
  since  timestamptz NOT NULL DEFAULT now());
```

The migration runs `CREATE EXTENSION IF NOT EXISTS vector`.

### 3.2 Marking issues dirty

`Tx` marks an issue dirty in the same transaction whenever it inserts, updates or deletes an
`issue` or a `comment` (`INSERT … ON CONFLICT DO NOTHING`). That keeps the rule "`Tx` is the
only writer" whole, and an issue can't change without being reindexed. Deleting an issue
deletes its document.

### 3.3 The indexer

One background task in `circular-server::search`, started by `AppState::run`:

1. Take up to 32 dirty issues whose `since` is at least 2 seconds old (`FOR UPDATE SKIP
   LOCKED`), so a burst of edits is indexed once.
2. Rebuild each `tsv` in SQL from the stored objects:
   `setweight(to_tsvector('english', title), 'A') || setweight(…body…, 'B') ||
   setweight(…all comments…, 'C')`. The body is the prose, without the metadata block.
3. Build the embedding text (D35): the title, a blank line, the prose, then the newest
   comments, cut at the tokenizer's 512 tokens. If its hash matches `text_hash` and `model`
   is the current one, keep the vector. Otherwise embed the batch on a blocking thread.
4. Write the rows and delete the dirty marks, in one transaction.

On startup, if the configured model differs from the one stored in rows, every issue is
marked dirty: changing models means a full reindex (D34). A first start marks every issue
dirty the same way. The indexer takes the wake-up `NOTIFY` that `Tx::commit` already sends, and
polls every 5 seconds besides.

### 3.4 Embedding

```rust
pub enum Embedder {
    /// bge-small-en-v1.5 through candle-transformers' BERT: CLS pooling, L2-normalized.
    Bge(Box<BgeModel>),
    /// A deterministic stand-in for tests (D95): token hashes into 384 buckets, normalized.
    Hash,
}

impl Embedder {
    pub fn load(dir: &Path) -> Result<Self>;                   // model_dir
    pub fn embed(&self, texts: &[&str]) -> Result<Vec<[f32; 384]>>;
    pub fn name(&self) -> &str;                                 // stored in `model`
}
```

- Inference runs on CPU in `spawn_blocking`, batches of 16, with candle's thread count from
  `[server.search] threads` (default: half the cores).
- Queries get bge's retrieval prefix ("Represent this sentence for searching relevant
  passages: "); documents don't.
- Vectors are normalized, so the inner product is the cosine. `vector_ip_ops` and `<#>` use it.

## 4. Searching

`GET /api/v1/workspaces/{ws}/search?q=…&limit=50`, operation `read`:

1. Parse and resolve the query. Errors are `query_invalid` with the term's range in `details`.
2. **No text:** evaluate the filters over the workspace's items and return them in board
   order. This is the CLI's list path; the GUI filters locally instead.
3. **Text:** run two candidate queries, each limited to the workspace's items:
   - full text: `websearch_to_tsquery('english', text)`, ranked by `ts_rank_cd`, top 200
   - vector: the query's embedding, nearest 200 by `<#>`, keeping those with cosine ≥ 0.35
     (skipped without a model)
4. Drop candidates the filters reject, then fuse: `score = Σ 1 / (60 + rank)` over the lists
   each issue appears in. Exact references (`repo#123`) go first.
5. Snippets: for each of the first `limit` hits, `ts_headline` over whichever of title, prose
   or a comment matched best, with highlight ranges as byte offsets, not markup.

```rust
pub struct SearchResults { pub hits: Vec<SearchHit>, pub semantic: bool }
pub struct SearchHit {
    pub issue: IssueId,
    pub score: f64,
    pub matched: MatchedBy,                  // Text | Meaning | Both | Reference
    pub snippet: Option<Snippet>,
}
pub struct Snippet {
    pub source: SnippetSource,               // Title | Body | Comment { id }
    pub text: String,
    pub highlights: Vec<Range<u32>>,
}
```

Hits carry ids, not objects: the client already holds every head in its replica. `semantic`
tells the GUI whether meaning-based results were possible, so it can say so when they weren't.

## 5. Client (`circular-client`)

- `Client::search(ws, q, limit) -> SearchResults`.
- `Replica::context(me, today) -> Context`, and `Replica::filter(&Resolved) -> impl Iterator`
  over items in board order, for instant local filtering.
- The GUI pattern (plan 07): filter locally on every keystroke; when the query has text, debounce
  and ask the server, then show the server's order with the local filters still applied, so a
  change that arrives on the stream in between drops out at once. *Amended by D184 (plan 19): no debounce; local title matches show at once and the server's hits slot in below them.*

## 6. Configuration and deployment

```toml
[server.search]
model_dir = "/share/circular/bge-small-en-v1.5"   # optional (D93)
threads = 4                                        # optional
```

- **Nix.** The flake gains `packages.bge-small`: the three files fetched from Hugging Face at a
  pinned revision with fixed hashes. The dev shell exports `CIRCULAR_MODEL_DIR` pointing at it,
  which the real-model test reads.
- **Container.** `packages.container`, a `dockerTools.buildLayeredImage` holding the
  `circular` binary, CA certificates and the model at `/share/circular/bge-small-en-v1.5`, with
  `circular serve` as its command. The config file is mounted at run time. Now `packages.server-image`
  (`circular-server:dev`), built by `nix/images.nix` in metor-ci's form: it runs as
  65534:65534, exposes 8080, and reads its config from `/etc/circular/circular.toml`
  (`CIRCULAR_CONFIG`).

## 7. Codes

| Code | Name | HTTP | When |
| --- | --- | --- | --- |
| 1017 | `query_invalid` | 422 | A query term doesn't parse or names nothing in the workspace. |
| 3014 | `model_invalid` | – | `model_dir` is set but its files are missing or don't load. The server doesn't start. |

## 8. Tests

**Unit (`circular-types`):**
- the parser: every key, quoting, commas, negation, ranges, error ranges, and text that only
  looks like a filter
- `matches` as a table over a small workspace: each key, `@me`, `none`, `is:blocked`,
  `cycle:current`, dates against a fixed today
- the client and server agree: one table of queries run through `Replica::filter` and through
  the server's filter-only path returns the same ids

**Server (`db_search_*`, with the hash embedder):**
- marking dirty: an issue edit, a comment, a delete, and nothing for an item-only change
- the indexer: debounce, the hash skip, a model change reindexing everything
- full text: title outranks body outranks comment; stemming; a comment-only match has a
  comment snippet
- fusion: an issue found by both lists ranks above one found by either; filters drop
  candidates; exact references come first; another workspace's issues never appear
- `query_invalid` with its range; no model means `semantic: false` and full-text results

**Real model (`db_search_bge`):** runs only when `CIRCULAR_MODEL_DIR` holds the files. Checks
the vector of a known sentence against a pinned prefix of values, and that "login fails" finds
an issue titled "Can't sign in" with no shared words.

## 9. Implementation steps

1. `circular-types::query`: parser, resolution, `matches`, `Context`; codes; unit tests.
2. Migration, `Tx` dirty marking, and the `Embedder` with the hash stub.
3. The indexer: tsvector, embedding text, batching, model-change reindex.
4. candle's BERT for bge-small, `model_dir` config, `model_invalid`.
5. `GET …/search`: candidates, filters, RRF, snippets.
6. Client: `search`, `Replica::context` and `filter`.
7. Nix: the pinned model package, the dev shell variable, the container image.
8. Tests, then docs (implementation notes, CLAUDE.md).

## 10. Acceptance criteria

- A query means the same thing in the GUI's local filter and on the server.
- Every issue and comment change reaches the index within a few seconds, with no extra
  writers: `Tx` marks, the indexer rebuilds.
- With the model, a search finds issues by meaning as well as by words; without it, full-text
  search works and the response says semantic search is off.
- A search never returns an issue outside the workspace.
- The container image runs `circular serve` with the model in place.
- `just check` and `just test` pass.

## Gap-fills (flag any you disagree with)

1. **The `english` text search configuration** for every part. Identifiers like `snake_case`
   names still match as words; exact code search isn't a goal.
2. **Candidate lists of 200, RRF's k of 60, and a 0.35 cosine floor** (now per model, with meaning lists at half weight: D192) for vector candidates, so
   a query with no meaningful neighbours doesn't fill the list with noise.
3. **Snippets are byte ranges, not markup,** so the GUI styles them with its own theme.
4. **`is:stale` means no GitHub update in 30 days.**
5. **Dirty marking happens in `Tx`,** not in sync's writers, so no future writer can skip it.
6. **The filter-only server path returns board order,** like the list view, capped by `limit`
   with a cursor of the last position.
7. **No search history or saved searches.** Saved views (D9) cover that later.
8. **The container image is part of this plan** because it is where `model_dir` lives (D93).

## Implementation notes

1. **The query language** is `circular_types::query`. `Query::parse` keeps every term that
   isn't a filter as text, quotes included, and collects `#12`, `repo#12` and `owner/repo#12`
   among them as `refs`. A `word:value` term with an unknown key is an error unless its value
   is empty or starts with `/`, so URLs and prose colons stay text. `Context` borrows the
   replica's tables (`query::Map<T>` is the replica's `Table<T>`), so the client and server
   pass the same maps. `is:blocked` means a blocker that is open or not in the replica.
   Relative cycles (`current`, `next`, `previous`) that don't exist match nothing instead of
   failing. Name lookups ignore case. A short reference must name one workspace issue.
2. **`StatusCategory::ALL` and `as_str`** were added for `status:<category>`.
3. **Dirty marking** is `Tx::mark_search`, called by `insert`, `update` and `delete` for issues
   and comments. The migration marks every stored issue dirty, so an existing database is
   indexed on first start.
4. **The indexer** (`search::Search::run`) polls every second for issues dirty at least 2s,
   32 at a time. It removes a dirty mark only if it hasn't moved since it was claimed, so an
   edit during indexing is indexed again. An issue whose embedded text hashes the same keeps
   its vector; only its `tsv` is rewritten. `index_now` ignores the debounce, for tests.
   Documents of deleted issues go in the same round.
5. **The embedder** loads `model.safetensors` with a buffered read, not a memory map, since the
   crate has no `unsafe`. The tokenizer uses `fancy-regex` instead of the C oniguruma.
   `[server.search] threads` was left out: candle's CPU kernels already honour
   `RAYON_NUM_THREADS`, so an environment variable does the job.
6. **Snippet highlights are `[start, end]` pairs**, not `Range<u32>`, which serde writes as
   `{"start", "end"}` objects.
7. **`MatchedBy::Filter`** marks hits from a filter-only query. A reference's score is 1.0,
   above any fused score (at most 2/61).
8. **Filter-only paging** is `after=<position>`, the last hit's board position (gap-fill 6).
9. **Text results apply the filters before fusion,** so ranks count only issues that pass.
   Snippets come from one SQL query that ranks title, prose and each comment per issue and
   keeps the best, with `ts_headline` markers turned into byte ranges.
10. **Tests.** `circular-types/tests/query.rs` covers parsing and every key over a small world.
    `circular-server/tests/search.rs` runs over the API with the hash embedder:
    text, stemming, comment snippets, filters, references, meaning-only hits, reindexing,
    model changes, no model, and `db_api_search_bge` with the real model when
    `CIRCULAR_MODEL_DIR` is set. The dev shell sets it, so the real model runs in `just test`.
    `api_wire.rs` pins `SearchResults`.
11. **Nix.** `packages.bge-small` (revision `5c38ec7c`), `packages.circular`, and on Linux
    `packages.container`. The container hasn't been built or run yet.
12. **The replica remembers deletions.** `db_api_watch` failed under load: a snapshot's version
    can trail what it read, so a resumed watch replays changes the snapshot already shows, and
    applying a replayed create after its delete brought the object back. `Replica` now keeps a
    tombstone (type, id, seq) per delete and ignores creates, updates and fills at or below it;
    a newer create clears it. Issues dropped because their item left the workspace aren't
    tombstoned, since a new item brings them back. Tombstones last as long as the replica.
