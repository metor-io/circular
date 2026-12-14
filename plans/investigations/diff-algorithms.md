# Investigation: diff algorithms for pull-request review

Status: research for a decision, 2026-12-14. Nothing here is decided. It feeds the PR-review
plan: how to compute line diffs, intra-line highlights, moved code and interdiffs between PR
revisions, in the client (wasm32 and native) and on the server.

## Summary

- **Line diffs: histogram with git's indent heuristic.** On 89 real file revisions from this
  repository and three large `wgpu`/`naga` files it matches git's own output almost exactly, and
  it stays sane on lockfiles and concatenated sources, where Myers drifts badly. Patience is
  similar in quality and less robust.
- **Crate: `similar` 3.3, one module shared by client and server.** It has histogram, git's
  indent heuristic, whitespace-insensitive modes, word and character diffs, intra-line
  refinement, a three-way merge and a block-move detector (`EditScript`), all pure Rust, three
  dependencies and building for wasm32. It is 3–5× slower than `gix-imara-diff` but still in
  milliseconds: 55 ms for a 120,000-line file in V8. Two traps: its default `Myers` is poor on
  some inputs, and any API that takes a time deadline panics on `wasm32-unknown-unknown`. Wrap
  it so neither can be reached. `gix-imara-diff` is the faster fallback if profiling ever needs it.
- **Intra-line: word-level refinement of each changed block, with a similarity cutoff.** Use the
  syntax highlighter's tokens or Unicode words, then do semantic cleanup. Skip refinement on
  very long lines and on blocks that are mostly rewritten.
- **Structural (AST) diffs: later, not now.** difftastic is binary-only with no library API. It
  spent 3–5.6 s on 5–9k-line Rust files before falling back to a line diff. diffsitter doesn't
  build for wasm. Token-aware intra-line highlighting gets most of the benefit for little cost.
- **Moved code: `similar::EditScript`** (BDiff, 2025). It found a moved 41-line function in
  0.3 ms and took 3 ms on a 5.8k-line revision. Show moves as dimmed blocks marked "moved from
  line N", behind a toggle, as git's `--color-moved=dimmed-zebra` does.
- **Interdiffs: per file, "rebase the old revision, then diff".** If the PR base didn't move,
  diff the old head blob against the new head blob. If it moved, three-way-merge the old
  revision's change onto the new base and diff that against the new head. On a conflict, fall
  back to the head-to-head diff, with Gerrit-style "due to rebase" marks. Commit-pairing
  range-diff is only needed for commit-by-commit review.
- **Compute diffs from blobs rather than GitHub's `patch` strings.** `patch` is missing for
  large and binary files, and the files list stops at 3,000. Highlighting and "expand context"
  need the whole file anyway. GitHub's hunk headers still matter in one place: GitHub only
  accepts line comments on lines inside its own diff, so keep them as the map of commentable
  lines.

## 1. Algorithms

### Line-level LCS family

**Hunt–McIlroy** ([1976](https://www.cs.dartmouth.edu/~doug/diff.pdf)) is the original Unix
`diff`. It finds the longest common subsequence by matching lines that occur in both files. It
is fast when few lines match each other and degrades towards O(n² log n) when many lines repeat,
such as braces and blank lines. Its output is minimal but not tuned for readability. `similar`
exposes it as `Algorithm::Hunt`. The classic dynamic-programming LCS (`Algorithm::Lcs`) is
O(nm) in time and space and is only usable on small inputs.

**Myers** ([1986](http://www.xmailserver.org/diff2.pdf)) is greedy O(ND): N is the input size
and D the edit distance. Its linear-space variant splits at the middle snake. It is git's,
GNU diff's and GitHub's default. Its output is a shortest edit script, but the shortest script
is often not the most readable. It happily matches unrelated `}` and blank lines, which splits
one logical change into interleaved fragments. The worst case is two large, unrelated inputs
built from a small alphabet (D ≈ N). GNU diff and git cap the search cost and then split the
problem heuristically, so "Myers" in practice is non-minimal. `git diff --minimal` turns the cap
off. In our run it took 2.9 s on the braces case below, against 0.16 s for default Myers.

**Patience** ([Bram Cohen](https://bramcohen.livejournal.com/73318.html)) first matches lines
that occur exactly once in both files. It takes their longest increasing subsequence as anchors
and recurses between them. Unique lines are usually meaningful, such as signatures and
statements, so it rarely aligns on noise. Where a region has no unique lines it must fall back
to another algorithm, usually Myers, and inherits that algorithm's behaviour.

**Histogram** was written by Shawn Pearce for JGit and ported to git in 1.7.7
([JGit source](https://archive.eclipse.org/jgit/site/6.4.0.202211300538-r/org.eclipse.jgit.coverage/jacoco-aggregate/org.eclipse.jgit/org.eclipse.jgit.diff/HistogramDiff.java.html)).
It extends patience to "low-occurrence" lines. It anchors on the rarest common line in each
region and falls back to Myers only when even the rarest line is too common. It is usually
faster than Myers and reads like patience.
[Nugroho et al. (EMSE 2020)](https://arxiv.org/abs/1902.02467) compared Myers and histogram on
real commits and found histogram's diffs better in 62.6% of the files where they differ, Myers'
in 16.9%. They recommend histogram. Git's default is still Myers, and GitHub documents no
algorithm.

**Minimal vs heuristic.** For review, readability matters more than a minimal edit count. A
heuristic that bounds work is mandatory anyway: a reviewer's browser must not hang on a
generated file. The important property is that the bound is on **work**, not **time**. A
wall-clock deadline (dmp's 1 s default, `similar`'s `timeout`) makes output depend on machine
speed. The client and server could then disagree, and the same diff could render differently on
two visits. Git, `imara-diff` and `similar` with no deadline bound by cost and are deterministic.

### Slider and hunk-placement heuristics

An insertion or deletion is a "slider" when it can shift up or down without changing the edit
script, for example a block added between two blocks that both end in `}`. git's old
"compaction heuristic" slid hunks to end at a blank line. Michael Haggerty's **indent heuristic**
(git 2.11, the default since 2.14) scores each position by the blank lines and indentation
around the split points. It was tuned against human-labelled sliders in
[diff-slider-tools](https://github.com/mhagger/diff-slider-tools), and Haggerty reported
non-ideal placements about a third as often as plain git diff. It is cheap. `similar` 3.3
(`indent_heuristic(true)`) and `imara-diff` (`postprocess_lines`) both implement it.

Real example from this repository (`app.rs` at commit 29 of our corpus). Without the heuristic,
the new route splits an existing `go(` call:

```
             go("i", "Issues", Route::issues(slug.clone())),
             go(
+                "b",
+                "Board",
+                Route::Board { ... },
+            ),
+            go(
                 "m",
```

With it, the whole new call is added:

```
             go("i", "Issues", Route::issues(slug.clone())),
+            go(
+                "b",
+                "Board",
+                Route::Board { ... },
+            ),
             go(
```

**Anchored diffs** (`git diff --anchored=<text>`, `similar`'s `anchor`) force lines that start
with a prefix and occur once on each side to stay matched. They are useful for user-pinned
alignment, not as a default.

### Whitespace-insensitive diffs

git's `-b` treats runs of whitespace as equal and `-w` ignores all whitespace. Both compare
lines under a normalised key but still show the real text. This matters for review because a
re-indented block otherwise shows as fully rewritten. `similar` 3.2+ has `WhitespaceMode`
(`-b`/`-w`). With `imara-diff` you intern normalised lines yourself. When the mode is on,
comments must still anchor to real line numbers, which works naturally because only equality
changes.

### Intra-line (word and character) refinement

The line diff says which lines changed. A second pass inside each changed block says what
changed within the lines. Common designs:

- **Pairwise line refinement** (GitHub, Gerrit, `similar::iter_inline_changes`). Inside a
  replaced block, diff the old and new text as **words** and emphasise changed words on each
  line. Word tokens read better than characters, because a character diff of `count` → `amount`
  matches `ount` across unrelated words.
- **diff-match-patch** ([Google](https://github.com/google/diff-match-patch); Rust ports
  `dissimilar`, `dmp`, `diff-match-patch-rs`). A character Myers with prefix and suffix
  trimming, then **semantic cleanup**: small equalities between edits are folded into the edits,
  and boundaries slide to word and line breaks. Good quality on prose and short lines.
- **Cutoffs.** Refinement is noise when a block is mostly rewritten, so tools skip it below a
  similarity ratio (around 0.5). They also skip it on very long lines such as minified files,
  because character diffs are O(ND) in characters.
- **Syntax-aware tokens.** If the highlighter already splits the line into tokens (identifiers,
  literals, punctuation), diffing those tokens gives difftastic-like word highlights for the cost
  of a word diff. Circular already runs arborium (tree-sitter) on code blocks (plan 15).

### Structural (syntax-tree) diffs

- **difftastic** ([manual](https://difftastic.wilfred.me.uk/diffing.html)) parses both sides
  with tree-sitter and finds the lowest-cost path through a graph of position pairs with
  Dijkstra. Its output is excellent on small to medium changes: it ignores reformatting and
  matches delimiters.
  - Cost: the graph grows with the product of the two trees. difftastic gives up past
    `DFT_GRAPH_LIMIT` (3,000,000 vertices) or 1 MB per side and prints a line diff instead.
  - Its own ["tricky cases"](https://difftastic.wilfred.me.uk/tricky_cases.html) page lists
    sliders, replacements that match unrelated outer structure, and hidden blank-line changes.
  - It is a CLI that writes terminal text. It has no library API: the crate has only a `difft`
    binary target, and [PR #231](https://github.com/Wilfred/difftastic/pull/231) to add one was
    never merged. Community forks (`difftastic-lib`, `baz-difftastic`, GPL) wrap it.
- **GumTree** ([Falleri et al. 2014](https://hal.science/hal-01054552)) matches tree nodes top
  down by hash, then bottom up by similarity. It produces an edit script of insert, delete,
  update and **move** (Chawathe). It is good at moves and research-grade elsewhere. In Rust,
  `cinereus` from bearcove (also arborium's authors) implements GumTree plus Chawathe, still at
  3.0.0-rc.
- **diffsitter** diffs the leaves of tree-sitter trees with a plain LCS. That is cheaper than
  difftastic but loses most structure. It is aimed at the CLI too.

For review, structural diffs win on reformatting-heavy changes and lose on predictability. The
output can't be mapped one-to-one onto GitHub's line-based comments, and pathological inputs cost
seconds.

### Moved-code detection

- **git `--color-moved`**
  ([docs](https://git-scm.com/docs/git-diff#Documentation/git-diff.txt---color-movedltmodegt)).
  It looks up every deleted line among the added lines by hash and greedily grows blocks. Blocks
  of at least 20 alphanumeric characters count as moved. `zebra` alternates colours between
  adjacent blocks, `dimmed-zebra` dims the uninteresting middle of a block, and
  `--color-moved-ws=allow-indentation-change` accepts blocks that moved and were re-indented
  uniformly. It only recolours: hunk structure is unchanged.
- **Phabricator** shows a "moved from line N" marker in the gutter of a moved block. That is the
  same idea with a link back.
- **BDiff** ([arXiv:2510.21094](https://arxiv.org/abs/2510.21094)), implemented in `similar`
  3.3 as `EditScript`. It turns a line diff into deletes, inserts, in-place **updates**,
  **split/merged lines** and block **moves** and **copies**, including re-indented moves. It
  pairs lines by content and context similarity and removes crossing pairs.

### Huge files and pathological inputs

What hurts, worst first:

- many repeated tokens with little real similarity (braces and blank lines, lockfiles);
- character diffs of very long lines;
- rendering. A 100,000-line diff renders as 100,000 rows, whatever the algorithm costs.

The usual guards:

- **Bound work.** Use histogram, plus cost limits inside Myers.
- **Cap automatic rendering.** GitHub auto-loads 400 lines or 20 KB per file and refuses
  beyond 20,000 lines or 500 KB of diff
  ([limits](https://docs.github.com/en/repositories/creating-and-managing-repositories/repository-limits)).
- **Skip intra-line refinement on long lines and big blocks.**
- **Detect binary files** by a NUL byte.
- **Collapse generated files** (`linguist-generated`, lockfiles) by default.

### Interdiffs between revisions

After a push, a reviewer wants to see what changed since they last looked. There are three
models:

1. **Head-to-head.** Diff the old head tree against the new head tree. This is exact and simple
   when the base didn't move. After a rebase it also shows every upstream change pulled in, which
   swamps the real change. GitHub's "compare" link after a force-push does this.
2. **Diff of diffs.** This is `git range-diff` ([docs](https://git-scm.com/docs/git-range-diff)).
   - For a commit series, it pairs old and new commits. The cost of a pair is the size of the
     diff of their diffs. Unmatched commits cost their size times a creation factor (60% by
     default). The assignment is solved with Jonker–Volgenant, O(n³).
   - For each matched pair it prints the diff of the two patches.
   - It is robust to rebases. It is hard to read in a GUI ("`+-`" lines), can't show the result
     with highlighting, and git calls its output unstable porcelain.
3. **Rebase-aware head-to-head** (Gerrit). Diff old head against new head, then diff old base
   against new base. Hunks explained by the base change are marked `due_to_rebase` and can be
   hidden ([Gerrit change](https://gerrit.googlesource.com/gerrit/+/2f62486149a11cdeaf204f8a0cc28703ee305d86)).
   When in doubt, for example where a base hunk overlaps a real hunk, Gerrit leaves it unmarked.
   A variant used by mailing-list tools is to **re-apply the old change onto the new base**: a
   three-way merge of `old_base → old_head` onto `new_base`, then diff that against `new_head`.
   The result reads as a normal diff and shows only what the author changed.

## 2. Rust crates

Metadata is from the crates.io API on 2026-12-14. "Recent" means downloads in the last 90 days.

| Crate | Algorithms | License | Latest | Downloads (all / recent) | wasm32-unknown-unknown | Normal deps (wasm tree) | Notes |
| --- | --- | --- | --- | --- | --- | --- | --- |
| [`similar`](https://github.com/mitsuhiko/similar) 3.3.0 | Myers (heuristic), RawMyers, Patience, Histogram, Hunt, LCS; words, chars, graphemes, inline; indent heuristic; whitespace modes; anchors; 3-way merge; `EditScript` moves | Apache-2.0 | 2026-12-12 | 285M / 88M | **builds**; deadline APIs **panic at runtime** unless `wasm32_web_time` | 3 (bstr, unicode-segmentation) | Used by insta, cranelift, askama. Very active; 3.x changed output twice |
| [`imara-diff`](https://github.com/pascalkuthe/imara-diff) 0.2.0 | Myers (git-like heuristics), Histogram; indent heuristic; unified printer | Apache-2.0 | 2025-06-14 | 38M / 6.9M | builds | 5 (hashbrown, memchr) | Upstream idle 18 months. Used by Helix, deno, difftastic |
| [`gix-imara-diff`](https://github.com/GitoxideLabs/gitoxide) 0.3.4 | as imara-diff, plus `latin_word_diff`, minimal Myers | Apache-2.0 | 2026-11-22 | 8.3M / 5.5M | builds | 6 (adds bstr) | gitoxide's maintained fork; 10 releases in 2026. Fixed upstream's slow case (575 → 111 ms below) |
| [`gix-diff`](https://github.com/GitoxideLabs/gitoxide) 0.71.0 | tree/index/blob diffs over gix objects (blob diffs via gix-imara-diff) | MIT/Apache-2.0 | 2026-11-22 | 63M / 16M | builds with `blob,sha1` (fails with no hash feature) | 210 | Only worth it with a local git object store |
| [`dissimilar`](https://github.com/dtolnay/dissimilar) 1.0.11 | char Myers + diff-match-patch semantic cleanup | Apache-2.0 | 2026-03-15 | 75M / 15M | builds | 0 | One function. **No deadline**: 17 s on a 100 KB random pair. Used by trybuild, expect-test, rust-analyzer |
| [`dmp`](https://github.com/surrealdb/dmp) 0.2.3 | diff-match-patch (diff, match, patch) | MIT | 2025-04-09 | 2.6M / 0.7M | builds | 32 (trice → web-sys) | Wall-clock timeout; 17.7 s on the random pair (timeout ineffective there) |
| [`diff-match-patch-rs`](https://github.com/AnubhabB/diff-match-patch-rs) 0.5.1 | diff-match-patch, byte or char mode | MIT/Apache-2.0 | 2025-07-12 | 0.2M / 0.05M | builds (chrono on wasm) | 30 | 1 s wall-clock default, so nondeterministic on big inputs |
| `diffs` 0.5.1 | Myers, patience, replace (trait-driven) | MIT/Apache-2.0 | 2023-03-10 | 0.7M | builds | 0 | Unmaintained; no repository link |
| `diff` 0.1.13 | DP LCS (O(nm)) | MIT/Apache-2.0 | 2022-06-29 | 271M | builds | 0 | Test-assert use only |
| [`diffy`](https://github.com/bmwill/diffy) 0.5.2 | Myers, patches, 3-way merge | MIT/Apache-2.0 | 2026-08-31 | 23M | (not tested) | — | Patch apply and merge focus |
| `similar-asserts` 2.0.0 | `similar` for `assert_eq!` output | Apache-2.0 | 2026-04-01 | 44M | — | — | Test helper, not relevant |
| [`difftastic`](https://github.com/wilfred/difftastic) 0.72.0 | Dijkstra over tree-sitter trees | MIT | 2026-10-29 | 0.19M | n/a | — | **Binary-only crate, no lib target** |
| [`diffsitter`](https://github.com/afnanenayet/diffsitter) 0.9.0 | LCS over tree-sitter leaves | MIT | 2025-04-26 | 53K | **fails** (uuid needs an RNG feature; static C grammars) | 163 | Has `libdiffsitter`, but CLI-shaped |
| [`cinereus`](https://github.com/bearcove/hotmeal) 2.0.3 / 3.0.0-rc | GumTree + Chawathe edit scripts on generic trees | MIT/Apache-2.0 | 2026-06-10 | 7K | (not tested; pure Rust: indextree, rapidhash) | 3 | Candidate for a future structural mode |
| [`git2`](https://github.com/rust-lang/git2-rs) 0.21.0 | libgit2 xdiff (Myers, patience, histogram, minimal) | MIT/Apache-2.0 | 2026-12-05 | 134M | **fails** (libgit2-sys C build) | — | C dependency; server-only at best |

"wasm32" means `cargo check --target wasm32-unknown-unknown` in the dev shell, which has
clang for C. Dependency counts are lines of `cargo tree -e normal --target wasm32-unknown-unknown`.

## 3. Benchmarks

### Setup

- Throwaway crate at `/tmp/claude-1000/s/825800404248/scratchpad/diffbench`, release build,
  Rust 1.100. AMD Ryzen AI Max+ 395. Each time is the best of 3–10 runs, measured in-process.
- Each line-diff run includes tokenising and interning, plus the indent post-pass where marked.
- **Corpus:**
  - `circ`: 86 consecutive revision pairs of six large files from this repository's history
    (`issue.rs`, `app.rs`, `tests/ui.rs`, `timeline.rs`, `board.rs`, `http/mod.rs`; up to 1.7k
    lines).
  - `big`: three files from the cargo registry, naga and wgpu-core 30 → 31: `msl/writer.rs`
    (8.6k lines), `device/resource.rs` (5.5k lines, about 3k changed) and `hlsl/writer.rs`.
  - Two real stress cases: Circular's `Cargo.lock` from its first to its current revision
    (3.3k → 11k lines), and every `.rs` file of naga 30 and 31 concatenated (119k → 125k lines,
    4.7 MB).
  - Synthetic worst cases:
    - `braces`: two independent random sequences of 50k lines drawn from six brace and blank
      lines;
    - `disjoint`: 100k unique lines against 100k other unique lines;
    - `minified`: one 700 KB line with about 200 small edits;
    - `random`: two unrelated 100 KB strings over a four-letter alphabet.

### Line diff time (native, ms)

| Input | similar Myers | similar Histogram + indent | similar Patience | imara Myers + indent | imara Histogram + indent | gix-imara Histogram + indent | `git diff` (process) |
| --- | --- | --- | --- | --- | --- | --- | --- |
| msl (8.6k) | 2.1 | 3.6 | 2.6 | 0.71 | 0.69 | — | — |
| resource (5.8k, heavy) | 2.6 | 3.4 | 1.8 | 1.3 | 0.62 | 0.42 | — |
| Cargo.lock | 10.0 | 6.6 | 1.1 | 3.0 | 0.47 | 0.44 | 5 (histogram) |
| naga concatenated (125k) | 160 | 65 | 132 | 11.7 | 11.3 | 10.2 | 47 (histogram) |
| braces (50k) | 125 | 124 | 126 | 574 | 578 | 112 | 119 (histogram) |
| disjoint (100k) | 15 | 4.4 | 15 | 2.5 | 2.2 | 2.9 | — |

The same code compiled to `wasm32-unknown-unknown` (LTO, opt-level 3), run in Node 24 (V8),
best of 5:

| Input | gix-imara Histogram + indent | similar Histogram + indent |
| --- | --- | --- |
| resource | 0.70 ms | 2.25 ms |
| naga concatenated | 16.5 ms | 54.7 ms |
| braces | 131 ms | — |
| resource, all inline (word) changes, `similar` | — | 3.6 ms |

The client can compute any realistic diff within a frame or two. Computation is not the
bottleneck; rendering huge diffs is.

### Output size: a quality warning about `similar`'s Myers

Total changed lines (deleted and added) on the stress inputs. Smaller is better when the changes
are equivalent.

| Input | git myers | git histogram | similar Myers | similar RawMyers | similar Patience | similar Histogram | imara Histogram |
| --- | --- | --- | --- | --- | --- | --- | --- |
| naga concatenated | 2,425 / 8,784 | 2,448 / 8,807 | **53,484 / 59,843** | 2,423 | **34,137 / 40,496** | 2,446 / 8,805 | 2,448 / 8,807 |
| Cargo.lock | 1,609 / 9,507 | 59 / 7,957 | 1,853 / 9,751 | 56 (120 ms) | 56 / 7,954 | 57 / 7,955 | 59 / 7,957 |

`similar` 3.3's default `Algorithm::Myers` uses git-style bounded splits, added in 3.2. On the
concatenated naga sources it reports 22× more changed lines than git, and Patience inherits this
through its Myers fallback. `RawMyers` and Histogram are fine. Neither Myers is acceptable on
lockfiles: histogram cuts the deleted lines there from about 1,600 to 59. This argues for
histogram everywhere, and for never exposing `similar`'s Myers or Patience. It is worth
reporting upstream.

### Agreement with git (slider placement)

The 89 pairs are `circ` plus msl, resource and hlsl. Hunks are change groups with zero context,
compared with `git diff -U0` (git 2.54, indent heuristic on by default). Git's two algorithms
disagree with each other on 6 of the 89 files.

| Engine | Hunks | Changed lines | Hunks equal to git histogram | Files identical to git histogram |
| --- | --- | --- | --- | --- |
| git histogram (reference) | 1,114 | 11,151 | — | — |
| similar Myers | 1,129 | 11,141 | 1,051 | 73 |
| similar Histogram | 1,121 | 11,143 | 1,075 | 76 |
| similar Histogram + indent | 1,115 | 11,143 | 1,089 | 84 |
| imara Histogram, no heuristic | 1,116 | 11,143 | 1,105 | 82 |
| **imara Histogram + indent** | 1,116 | 11,143 | **1,112** | **88** |
| imara Myers + indent (vs git myers) | 1,122 | 11,143 | 1,100 of 1,120 (git myers) | 83 (git myers) |

The indent heuristic is worth about 8 files in 89 for either crate. `imara-diff` tracks git
almost exactly. `similar`'s histogram differs from git's on a few anchors, which is still
reasonable output.

### Intra-line and character diffs (native, ms)

| Input | dissimilar | similar chars | similar Unicode words | dmp + semantic | diff-match-patch-rs |
| --- | --- | --- | --- | --- | --- |
| minified 700 KB line, ~200 edits | 12.8 | 67.6 | 24.8 | 25.0 | 18.6 |
| random 100 KB pair (worst case) | **17,118** | 273 | 0.4 | **17,718** | 1,000 (timed out) |

Per replaced block in `resource` (196 blocks): `similar::iter_all_inline_changes` took 2.1 ms,
`similar` Unicode-word diffs per block 4.2 ms, and `dissimilar` per block 19 ms. `dissimilar`'s
quality on prose is the best of these, but it has no bound, so it must only ever see short
inputs.

### Move detection (`similar::EditScript`, native)

| Input | Time | Result |
| --- | --- | --- |
| `issue.rs` with a 41-line function moved 500 lines down | 0.30 ms | 1 action: "move 41 lines from line 400 to line 901" |
| resource (5.8k) | 3.1 ms | 19 moves (97 lines), 15 copies, 240 updates |
| Cargo.lock | 2.8 ms | 0 moves, 299 copies, 401 updates (noise: lockfile entries look alike) |
| naga concatenated | 31 ms | 70 moves (515 lines), 130 copies |

Moves are precise. "Copies" and small updates are noisy on repetitive files, so show moves only,
above a minimum size, and skip generated files.

### Structural diff (difftastic 0.72 CLI, via `nix shell nixpkgs#difftastic`)

| Input | Wall time | Result |
| --- | --- | --- |
| `app.rs` revision (1.3k lines) | 47 ms | structural |
| another `circ` revision | 77 ms | structural |
| msl (8.6k) | 2.9 s | "Text (exceeded DFT_GRAPH_LIMIT)" |
| resource (5.8k) | 3.1 s | same fallback |
| hlsl (5.5k) | 5.6 s | same fallback |

## 4. Recommendations

### Line diffs

**Use histogram with the indent heuristic everywhere.** Use no time deadlines, so the client and
server produce identical, reproducible diffs. Two options:

- **A. `similar` 3.3 alone (recommended).** One pure-Rust dependency with three crates of its
  own. It covers line diffs (`Histogram` + `indent_heuristic`), whitespace modes, word and
  inline refinement, `EditScript` moves and `TextMerge` for rebased interdiffs. It is 3–5×
  slower than imara, which is still about 55 ms in wasm for a 125k-line file. Wrap it in one
  module, in `circular-types` so both sides share it (as D116 does for the scheduler), that:
  - only ever selects `Algorithm::Histogram`;
  - only calls the `*_deadline(None)` variants of inline APIs, because the plain ones take a
    500 ms deadline and `std::time::Instant::now()` panics on wasm32-unknown-unknown (seen in
    our wasm run);
  - never sets `timeout`.
- **B. `gix-imara-diff` for lines, plus small local code for the rest.** It is fastest and
  closest to git (88/89 files), and its histogram is cost-bounded. Intra-line, moves and the
  three-way merge would need `similar` or our own code anyway. Choose this if profiling shows
  line diffs matter, for example server-side interdiffs over thousands of files.

`git2` is out (C, no wasm). `gix-diff` is only worth it if the server ever keeps git object
stores, and it brings 210 crates.

### Intra-line highlights

- Within each replaced block, refine at **token** granularity. Prefer the arborium tokens the
  renderer already has; fall back to `similar`'s Unicode words.
- Then apply semantic cleanup: merge equalities shorter than about 2 tokens into the edits.
- Skip refinement when:
  - the block's similarity ratio is below about 0.5;
  - a line is longer than about 1,000 characters;
  - a block is longer than about 200 lines.
- Character granularity only within a changed word pair, and only for short words.
- Avoid `dissimilar` and the dmp ports on untrusted input sizes: they are unbounded or bounded by
  wall clock.

### Structural diffs

**Later.** No crate is usable as a library in wasm today. The best one (difftastic) costs seconds
on ordinary large files, and structural output doesn't map onto GitHub's line comments.
Token-aware intra-line highlighting plus whitespace-insensitive mode gets most of the review
value. Revisit with `cinereus` (GumTree on arborium trees) as an optional "structural" view for
small files.

### Moved code

Run `similar::EditScript` on the histogram diff. Render `Move` actions of at least about 3
lines (or 20 alphanumeric characters, git's rule) as dimmed blocks with a "moved from/to
line N" link. Treat re-indented moves as moves. Ignore `Copy` and small `Update` actions in the
first version. Put it behind a "show moves" toggle, on by default, and skip generated files.

### Huge and pathological files

The thresholds are suggestions and need a decision:

- Detect binary by NUL in the first 8 KB.
- Collapse files over about 1 MB or 20k lines, or marked `linguist-generated` or lockfiles,
  behind "Load diff".
- Above about 2k changed lines in a file, render progressively or virtualise rows.
- Apply the intra-line cutoffs above.

The diff itself is never the problem: the worst case measured is 131 ms in wasm.

### Interdiffs between PR revisions

Per file, given `old_base`, `old_head`, `new_base` and `new_head` blobs:

1. If `old_base == new_base` (no rebase), diff `old_head` against `new_head`. It is exact.
2. Otherwise compute `old_head'`, the three-way merge of `old_base → old_head` onto `new_base`
   (`similar::TextMerge`), and diff it against `new_head`. This shows only what the author
   changed, as a normal readable diff.
3. If the merge conflicts in a file, fall back to `old_head` against `new_head`. Mark hunks
   that `old_base → new_base` explains as "due to rebase" (Gerrit's approach) and dim or hide
   them.
4. Commit-pairing range-diff (Jonker–Volgenant over diff-of-diff costs) is only needed for
   commit-by-commit review of stacked series. Leave it for later.

This is pure code over blobs, so it can run on the client (lazily, per opened file) or on the
server. The server's job is to remember each revision: on every `synchronize` /
`HeadRefForcePushedEvent` it records head SHA and base SHA, so old revisions stay addressable
after a force-push.

### GitHub's `patch` strings vs our own diffs

**Compute from blobs.** GitHub's per-file `patch`
([list PR files](https://docs.github.com/en/rest/pulls/pulls#list-pull-requests-files)) has
these limits:

- it is omitted for binary and large files, and the list stops at 3,000 files;
- compare endpoints list at most 300 files
  ([compare](https://docs.github.com/en/rest/commits/commits#compare-two-commits));
- the `.diff` media type times out on big PRs;
- it has only 3 lines of context, which is not enough to syntax-highlight correctly or expand
  context;
- it doesn't exist for interdiffs.

Blobs come in batched GraphQL `object(expression:)` reads (the client already has aliased
batches) or the REST blob API.

**Keep GitHub's hunk ranges as the map of commentable lines.** A review comment's `line` and
`side` must fall inside GitHub's diff of that file
([review comments](https://docs.github.com/en/rest/pulls/comments)). GitHub most likely uses
git's default Myers, but this is not documented. Our histogram hunks will rarely differ from
GitHub's: git's two algorithms disagree on 6 of 89 files here, and usually by a line or two,
which GitHub's 3 context lines absorb. Parse the `@@` headers of `patch` when present, allow line
comments there, and offer file-level comments (`subject_type: file`) elsewhere. This needs a
spike against the live API before it is relied on.

## 5. Decisions for the user

1. **Crate:** `similar` alone (A, recommended) or `gix-imara-diff` for lines plus `similar` for
   the rest (B).
2. **Where diffs run:** in the client from blobs the server serves (recommended), or on the
   server with results shipped. Diffs are fast enough for the client and keep the wire format to
   blobs. Server-side interdiffs are still possible with the same module.
3. **Blob storage:** does the server cache fetched blobs, and old revisions' blobs, in Postgres
   as derived data like `search_docs`, or fetch through to GitHub every time? The storage rules
   say the store holds only what GitHub holds, and blobs are within that, but this is a new kind
   of bulk data.
4. **Thresholds:** large-file collapse, intra-line cutoffs and move minimum size.
5. **Interdiff model:** rebase-and-diff with Gerrit-style fallback (recommended), or plain
   head-to-head only for a first version.

## Sources

- Myers, "An O(ND) Difference Algorithm and Its Variations" (1986): http://www.xmailserver.org/diff2.pdf
- Hunt & McIlroy, "An Algorithm for Differential File Comparison" (1976): https://www.cs.dartmouth.edu/~doug/diff.pdf
- Bram Cohen on patience diff: https://bramcohen.livejournal.com/73318.html
- JGit `HistogramDiff`: https://archive.eclipse.org/jgit/site/6.4.0.202211300538-r/org.eclipse.jgit.coverage/jacoco-aggregate/org.eclipse.jgit/org.eclipse.jgit.diff/HistogramDiff.java.html
- Nugroho, Hata, Matsumoto, "How different are different diff algorithms in Git?" (EMSE 2020): https://arxiv.org/abs/1902.02467
- Haggerty, diff-slider-tools and the indent heuristic: https://github.com/mhagger/diff-slider-tools
- git diff options (`--color-moved`, `--indent-heuristic`, `--anchored`, `-b`/`-w`, `--word-diff`): https://git-scm.com/docs/git-diff
- git range-diff: https://git-scm.com/docs/git-range-diff
- difftastic manual: https://difftastic.wilfred.me.uk/diffing.html, https://difftastic.wilfred.me.uk/tricky_cases.html; library PR: https://github.com/Wilfred/difftastic/pull/231
- Falleri et al., "Fine-grained and Accurate Source Code Differencing" (GumTree, 2014): https://hal.science/hal-01054552
- Lu Yao et al., "BDiff: Block-aware and Accurate Text-based Code Differencing": https://arxiv.org/abs/2510.21094
- Google diff-match-patch: https://github.com/google/diff-match-patch
- Gerrit, marking hunks due to rebase: https://gerrit.googlesource.com/gerrit/+/2f62486149a11cdeaf204f8a0cc28703ee305d86
- GitHub repository diff limits: https://docs.github.com/en/repositories/creating-and-managing-repositories/repository-limits
- GitHub REST, list PR files: https://docs.github.com/en/rest/pulls/pulls#list-pull-requests-files
- GitHub REST, compare commits: https://docs.github.com/en/rest/commits/commits#compare-two-commits
- GitHub REST, PR review comments: https://docs.github.com/en/rest/pulls/comments
- Crates: https://crates.io/crates/similar, https://crates.io/crates/imara-diff, https://crates.io/crates/gix-imara-diff, https://crates.io/crates/gix-diff, https://crates.io/crates/dissimilar, https://crates.io/crates/dmp, https://crates.io/crates/diff-match-patch-rs, https://crates.io/crates/difftastic, https://crates.io/crates/diffsitter, https://crates.io/crates/cinereus, https://crates.io/crates/git2
