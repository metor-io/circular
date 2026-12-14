# Plan 15: Rich blocks (mini plan)

Plan 15 teaches the Markdown editor three blocks that documents lean on: fenced code with
syntax highlighting, tables, and Mermaid diagrams. It is a short plan: one spike, three
features, and four decisions, which the user settled on 2026-12-14 as D144–D147.

- **All of it lives in metor-gpui (D133).** The issue description and the doc page share one
  `Editor`, so both get every feature. Circular itself barely changes.
- **The files stay GitHub's Markdown.** GitHub renders fenced code, tables and ```` ```mermaid ````
  blocks itself, so nothing here adds syntax, and a document reads the same on github.com.
- **Nothing runs JavaScript.** Highlighting and diagrams are Rust, built into the wasm, and
  work the same in the native client later (D100).

**Numbering.** It follows plan 14. Its decisions are D144–D147 in `00-overview.md`.

## Where things stand

- **The editor draws source, styled in place (D122).** Markers are always shown, dimmed;
  nothing is hidden or revealed at the caret. `markdown::Highlight` splits the text into
  lines with a `LineKind` (`Text`, `Heading`, `Code`, `Table`, `Rule`) and runs with a
  `Style` (a handful of bools). `editor::Layout` shapes one row per source line and caches
  shapes keyed by text, kind and run styles (plan 14, step 1).
- **Code blocks** are monospace on a background, in one color.
- **Tables** are their source lines, monospace (D138 a), so columns line up only when the
  author padded them.
- **Mermaid** is a code block like any other.
- **D138 (b)** deferred "tables as grids and images" to a later plan, because they need
  *block widgets*: rows that aren't lines of text. This plan builds that mechanism for
  diagrams, and images can use it later.
- **metor-gpui already has `graph::GraphView`,** a layered left-to-right DAG layout and
  painter. It is close to a flowchart, but Mermaid has 20+ diagram kinds, so we render through
  a Mermaid crate rather than map each kind onto it.

## What to build on

**Syntax highlighting: arborium** (fasterthanlime, `bearcove/arborium`, 2.18.2,
MIT/Apache-2.0).
- It is tree-sitter with about 110 bundled grammars, one cargo feature per language
  (`lang-rust`, …).
- `arborium::advanced` parses a string and returns `Span { start, end, capture, pattern_index }`,
  with byte ranges and a capture name such as `keyword` or `string.special`. That is exactly
  what `Highlight` needs. Overlapping spans are ours to resolve, by `pattern_index`.
- **It is built for wasm32-unknown-unknown:** `arborium-sysroot` supplies the libc headers
  and stubs, and dlmalloc the allocator. The C parsers still compile with `cc`, so the nix
  shell needs a clang that targets wasm (today's flake has none).
- **Size:** generated parsers are large. We pick a short language list, never
  `all-languages`.
- **Themes:** its 32 themes are for ANSI output. We map capture names to our own theme's
  colors instead.

**Mermaid: merman** (`Latias94/merman`, 0.12.4, 2026-12-12, MIT/Apache-2.0).
- It is a Rust port tracking mermaid@12, covering 34 diagram families, each behind a
  `diagram-*` feature, with `lean-*` builds and a choice of layout engine.
- **Two outputs matter:**
  - an SVG string, which gpui's `img()` draws through usvg/resvg in full color, text
    included as paths;
  - a **DrawList**: shapes, paths and text runs, meant for GPU UIs. The docs name gpui.
- Zed adopted it in May 2026 through the SVG path.
- **Caveats:**
  - It is pre-1.0 and moves fast.
  - Its default features pull in ELK, which is EPL-2.0. Use the dagre layout and leave ELK
    out.
  - Its wasm build is likely, since it ships a browser package, but not yet confirmed for
    our target.

**Alternatives considered:**
- **Highlighting:** syntect, which is heavier, regex-based and has older grammars.
- **Mermaid:**
  - mermaid-rs-renderer (23 types, has a scene output, early development);
  - mmdflux (four types);
  - calling mermaid.js in the host page (exact output, but web-only, async, and it adds JS to
    the bundle).

## Decisions

The user took every recommendation on 2026-12-14. The options are kept for the record.

**1. Tables. D144: (a).**
- (a) **Aligned source (recommended).**
  - Every `|` stays, dimmed, but `Layout` places each cell at its column's x. A column is as
    wide as its widest cell, in the body font, with inline Markdown styled.
  - The delimiter row (`|---|:--:|`) draws as a thin rule and sets each column's alignment.
  - Tab and Shift-Tab move between cells. Enter in the last row starts a new row with the
    right number of pipes.
  - The bytes are untouched (no auto-padding), so diffs stay clean.
  - It keeps D122, amended only in that markers keep their *order* but not their exact
    offset.
- (b) Render a real grid while the caret is outside the table, and its source while it's
  inside, as Obsidian's live preview does. This amends D122, and the table jumps in size as
  the caret enters.
- (c) A grid edited cell by cell, as Notion does. This is the largest option: it needs its
  own cursor model across cells, and collaborators' carets inside cells.

**2. Mermaid in the editor. D145: (b).**
- (a) **The diagram under its source, always.** The source is never hidden, and the diagram
  updates a moment after typing stops. It is simple and keeps D122, but long diagrams make
  long pages.
- (b) **The diagram in place of its source while the caret is outside the block
  (recommended).**
  - Clicking the diagram, or arrowing into it, opens the source with the diagram still
    showing under it.
  - Reading is the common case for a diagram, and 30 lines of `A --> B` above every picture
    is noise.
  - It amends D122 for Mermaid blocks only.
  - "Entering an editor moves nothing" still holds for the page. Only the block grows while
    its source is open.
- (c) A preview toggle on the block's corner, per viewer.

**3. How diagrams are drawn. D146: (a).**
- (a) **merman's DrawList, replayed with gpui's paths, quads and shaped text
  (recommended).**
  - Colors come from our theme, with dark mode for free.
  - Text uses our fonts, measured by gpui, and stays crisp at any zoom.
  - The painter is about 200 lines.
- (b) merman's SVG into `img()`.
  - Fastest to ship, and the same path as Zed.
  - But it is rasterized, so it re-renders on zoom and theme change. Colors need SVG
    post-processing, and text must come from the fonts usvg can see (the bundled Plex and
    Lilex).
- (c) mermaid.js in the page, with the SVG back into `img()`. Exact output, but web-only.

**4. Languages and the size budget. D147: as recommended.**
- Today's dev bundle is 45 MB of unoptimized wasm, and release is far smaller. Every grammar
  and diagram kind adds to it.
- **Recommended:**
  - **Languages:** Rust, TOML, JSON, YAML, Bash, Python, TypeScript/JavaScript, C/C++,
    SQL, Nix, Diff and Markdown.
  - **Diagrams:** flowchart, sequence, class, state, ER and gantt.
  - **Budget:** together they must add at most 3 MB to the release wasm after brotli, or we
    trim.
  - Others render as plain code until asked for.
  - The spike measures before anything is fixed.

## Gap-fills

- **Theme colors.**
  - metor's `Theme` gains a small syntax palette: `keyword`, `string`, `comment`,
    `function`, `type`, `number`, `constant`, `operator` and `punctuation`, for light and
    dark.
  - Capture names map by prefix (`string.special` → `string`). Unmapped captures use the code
    text color.
- **The fence's info string picks the language** (```` ```rust ````, also `rs`, `sh` and the
  like). There is no guessing: an unknown or missing language stays plain.
- **Highlighting is cached per block,** keyed by language and the block's text, so typing
  outside a code block never re-parses one. Typing inside one re-parses only that block
  (`Highlight::edited` already narrows a change to its blocks).
- **Mermaid re-renders 250 ms after the last keystroke.** A parse error keeps the last good
  diagram, dimmed, with the error under it in `SMALL` text.
- **Diagrams are cached** by their source and the theme, so scrolling and collaborators'
  edits elsewhere never re-lay them out.
- **The read-only `markdown::Markdown` view** (metor-ci's) gets highlighting and diagrams
  too, since it shares the parse.
- **Search is unchanged.** Code and Mermaid source are indexed as text, as now.

## Steps

1. **Spike, about a day.**
   - Add clang (with the wasm32 target) to the flake.
   - Build arborium with the language list, and merman with the diagram list, the dagre
     layout and no ELK, for wasm32-unknown-unknown.
   - **Measure:**
     - the release wasm size, brotli'd, against the budget;
     - highlighting a 2 KB Rust block;
     - laying out a 40-node flowchart in wasm.
   - Read merman's DrawList API and confirm it can carry our fonts' measurements.
   - **Go or no-go** on both crates before anything else.
2. **Syntax highlighting.**
   - `Highlight` gains code runs: `Style` gets a `token: Option<Token>`, a small enum, so row
     keys and the shape cache keep working.
   - Add the theme's syntax palette.
   - Add a property test: highlighting edits matches a full highlight, as for Markdown.
3. **Block widgets in the editor.**
   - A `Row` may be a block of a given height with a paint function, anchored to a source
     range.
   - The caret skips over it, and clicks on it go to its handler.
   - Hidden source (decision 2 b) is a range of lines laid out at zero height while the caret
     is outside it.
4. **Tables,** per decision 1.
5. **Mermaid,** per decisions 2 and 3, on block widgets.
6. **Circular.**
   - Bump the metor-gpui pin.
   - Extend the UI doc test with a document holding a Rust block, a table and a flowchart.
     It checks the editor's rows: tokens present, a diagram block laid out, and table cells
     at column positions.
   - A browser pass for alignment, measured as the GUI rules ask.

## Risks

- **merman is young.** If it breaks or stalls, decision 3 (c), mermaid.js in the page, is
  the fallback for the web, behind the same block widget.
- **The wasm toolchain.** The C grammars need clang in the nix shell. If that fights the
  flake, highlighting can drop to a pure-Rust highlighter at lower quality.
- **Large tables.**
  - Column widths depend on every row, so an edit in one cell can move every other.
  - Widths are measured once per table per edit, from the shape cache.
  - Tables over 200 rows fall back to today's monospace source.
- **Collaborators' carets** inside a hidden Mermaid source (decision 2 b) have no place to
  draw. They show as a flag on the diagram's corner.

## Implementation notes

### Steps 1–6 (2026-12-14)

**The spike.**
- **Toolchain.** Both crates build for wasm32-unknown-unknown.
  - The C grammars need a clang that targets wasm. The flake sets
    `CC_wasm32_unknown_unknown` to `llvmPackages.clang-unwrapped`, and `AR_wasm32_unknown_unknown`
    to its `llvm-ar`, in the dev shell and in every crane build.
  - The clang must be unwrapped: Nix's cc-wrapper adds hardening flags, such as
    `-fzero-call-used-regs`, that clang rejects for wasm32.
- **Native times:**
  - Highlighting a 2 KB Rust block takes 0.4 ms. A language's first block takes about 45 ms
    more while its grammar compiles.
  - A 40-node flowchart lays out in 0.8 ms, and the first diagram in about 14 ms.
  - Nothing was timed in a browser.
- **Size: release wasm after brotli.**
  - The bundle is 5.5 MB with the features off and 8.0 MB with them on, so they add 2.5 MB,
    within D147's 3 MB.
  - **SQL and Markdown were cut to meet it.** In the spike, SQL's grammar alone was 19.5 MB
    of objects before optimization, and the first list came to 3.56 MB.
  - **The languages are** Rust, TOML, JSON, YAML, Bash, Python, TypeScript, JavaScript, C,
    C++, Nix and Diff.

**Diagrams (D145, D146).**
- **Kinds.** merman's DrawList covers flowchart, sequence, class, state and ER diagrams. Gantt
  has no DrawList, so it stays code, and D147's sixth kind is dropped.
- **merman's settings.** The DrawList only takes Mermaid's classic look with the dagre layout,
  plain-text labels and straight edges. metor-gpui sets these in a site configuration, with the
  `base` theme's variables taken from the palette:
  - nodes on `bg_elevated`, with `text_tertiary` borders;
  - lines in `text_secondary`;
  - labels in `text_primary`, in the editor's font at 12 px.
- **Arrowheads** come from `with_expand_markers`, which turns them into ordinary paths.
- **Labels are measured with gpui's advances** (`TextSystem::advance`, summed per character).
  Kerning is ignored, which leaves labels a little room.
- **Rendering.** A diagram is laid out on the UI thread when its block is first laid out.
  After that it is laid out again only once its source has rested for 250 ms. Meanwhile the
  editor repaints each frame and shows the old drawing, dimmed.
- **Broken source** keeps the last good drawing, dimmed, with merman's first error line under
  it in `error_accent` at 11 px. Diagrams are kept per editor, in text order. Inserting a
  diagram above reuses any drawing whose source matches exactly.
- **The block.**
  - A closed block takes its fence's lines' place, and the hidden rows take no height.
  - A click or arrow key into the diagram puts the caret at the fence's start, which opens it.
  - An open block sits under the closing fence, and a click on it puts the caret at the
    fence's end.
  - Idle, every block is closed.

**Tables (D144).**
- **Layout.**
  - Cells use the body font, no longer monospace.
  - Each column is as wide as its widest shaped cell, pipe to pipe, and alignment comes from
    the delimiter row.
  - **The delimiter row is drawn as its dimmed dashes, not a rule.** D122 still shows every
    marker.
  - **A table wider than the editor wraps** (the user chose this after the first pass, which
    fell back to source for any wide table):
    - Narrow columns keep their width, and the wide ones split what is left evenly.
    - Their cells wrap within it, and a row is as tall as its tallest cell.
    - Pipes repeat down a tall row, drawn only, so the columns stay ruled.
    - A cell that wraps is drawn left-aligned whatever its column's alignment.
  - A table keeps its source's spacing when it is inside a list or quote, longer than 200
    rows, or so wide that a shared column would be under 4 ems.
  - **↑ and ↓ step past a tall row** when the caret's cell has no line above or below in it.
- **Clicks** pick the offset whose drawn x is nearest. gpui's `closest_index_for_x` returns the
  line's end past the last glyph, and shapers give a trailing space no glyph.
- **Keys.**
  - Tab and ⇧Tab move between cells, skipping the delimiter row, and are left to the host past
    either end.
  - Enter anywhere in the last row adds a row with as many cells. Enter in an empty last row
    removes it.

**Highlighting.**
- `Style.token` is set from arborium's spans: wider spans first, then narrower ones over them,
  with the later pattern winning a tie. Capture names map through arborium-theme's
  `capture_to_slot`.
- **Each theme derives its syntax colors** from its categorical `line_colors`:
  - keywords purple, strings green, functions blue, types cyan, numbers and constants orange;
  - comments `text_tertiary`, operators and punctuation `text_secondary`;
  - diff additions `control_active`, deletions `error_accent`.

  `Theme.syntax` overrides the derived colors.
- **Results are cached per thread** by language and code, up to 512 blocks. `Highlight::edited`
  re-parses a code block only when its span is re-parsed.
- **Not highlighted:** fences inside a list item or quote, whose code interleaves with their
  markers, are neither highlighted nor drawn as diagrams.
- **The read-only `markdown::Markdown` view** highlights code too. `Block::Code` became
  `Block::Code { language, code }`, an API change for metor-ci. That view draws no diagrams.

**Not done.**
- **No browser pass.** This session has no browser, so alignment and diagram colors haven't
  been measured from a screenshot as the GUI rules ask.
- **Collaborators' carets inside a closed diagram** draw at the diagram's top, not as a flag
  on its corner.

**Tests.**
- **metor-gpui** (all pass, with and without the features):
  - `syntax::tests` and `highlight::tests::fences_record_their_language_and_code`;
  - the 6,000-edit property test, now with highlighted code;
  - `editor::tests::table_*` (segments, aligned columns, offsets round-trip) and
    `tab_and_enter_move_through_and_grow_tables`;
  - `diagrams_stand_in_for_their_source_until_the_caret_enters`, which covers closed, open, and
    broken-then-rested.
- **Circular:** `db_ui_docs_page_draws_code_tables_and_diagrams` opens a page with all three
  blocks and checks the reader's fences and tokens.

### After the first pass (2026-12-14)

**Docs tree.**
- Its right edge drags its width, from 180 to 520 px.
- A toggle at the left of the page bar folds it away.
- Both the width and whether it's folded are kept with the other settings, as the main
  sidebar's are.

**Code blocks** are padded above and below by their 8 px left inset, and wrap that far short
of the right edge.

**Spell checking (D148).**
- **Where it lives.**
  - metor-gpui's `spell` module holds the `Spelling` global. Feature `spell` reads the bundled
    en_US dictionary with spellbook.
  - Circular turns spelling on from `Settings::install`, with `spell_check` and the
    `dictionary` of added words.
  - It adds 0.2 MB of brotli'd wasm.
  - Reading the dictionary takes about 5 ms native (release) and one suggestion about 4 ms.
    Neither was timed in a browser.
- **What is checked.**
  - Each line's misspellings are found when the line is shaped, so only changed lines are
    checked again. Adding a word re-checks everything.
  - Skipped:
    - code, links, markers and a list's or quote's gutter;
    - any whitespace-separated chunk containing a digit or one of `_ / \ @ # = < > { } | ~ $
      % ^ & * + `` ` ``, or a `.` or `:` between letters, or `::`;
    - acronyms, camelCase and single letters.
  - The word being typed isn't underlined until the caret leaves it.
- **Fixing a word.**
  - A right-click opens an Inspector at the click, with up to six suggestions and then "Add
    'word' to the dictionary".
  - A fix is one edit to the live draft, through `LiveText::replace`, which task boxes now
    share. It does nothing if the word has changed since the menu opened.
- **Settings.** The account page's "Writing" section has the switch and, once there are added
  words, a "Clear" button.
- **Technical words.** The en_US dictionary (SCOWL size 60) lacks jargon such as config,
  async and enum, and rarer words such as designator. SCOWL's large list doesn't have them
  either.
  - **The list.** metor-gpui loads 3,273 more words, from `assets/dictionaries/technical.txt`:
    - cspell-dicts' software terms, tools and protocols (MIT, license alongside), as plain
      lowercase or capitalized words;
    - a list written for metor: software, flight software, aerospace, electronics and robotics
      terms. These carry en_US affix flags (S, D, G) so plurals and verb forms check, with
      doubled consonants such as "unwrapped" spelled out.
  - **Behavior.**
    - A capitalized name, such as Kubernetes, isn't accepted in lowercase.
    - Loading the list takes no measurable time.
  - **Size.** The list adds 31 KB raw.
