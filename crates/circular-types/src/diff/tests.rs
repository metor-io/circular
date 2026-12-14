#![allow(
    clippy::single_range_in_vec_init,
    reason = "the expected values are lists of ranges"
)]

use proptest::prelude::*;

use super::*;

const OLD_RS: &str = r#"use std::fmt;

/// A point.
pub struct Point {
    x: i32,
    y: i32,
}

impl Point {
    pub fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }

    pub fn norm(&self) -> i32 {
        self.x.abs() + self.y.abs()
    }
}

impl fmt::Display for Point {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "({}, {})", self.x, self.y)
    }
}
"#;

const NEW_RS: &str = r#"use std::fmt;

/// A point in the plane.
pub struct Point {
    x: i32,
    y: i32,
}

impl Point {
    pub fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }

    pub fn origin() -> Self {
        Self::new(0, 0)
    }

    pub fn norm(&self) -> i32 {
        self.x.abs() + self.y.abs()
    }
}

impl fmt::Display for Point {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{}, {}>", self.x, self.y)
    }
}
"#;

/// A hunk as git prints its header with `-U0`.
fn header(hunk: &DiffHunk) -> String {
    let side = |range: &std::ops::Range<usize>| match range.len() {
        0 => format!("{},0", range.start),
        1 => format!("{}", range.start + 1),
        n => format!("{},{n}", range.start + 1),
    };
    format!("@@ -{} +{} @@", side(&hunk.old), side(&hunk.new))
}

fn diff(old: &str, new: &str, whitespace: Whitespace) -> LineDiff {
    let opts = DiffOptions {
        whitespace,
        ..DiffOptions::default()
    };
    LineDiff::new(&Text::new(old), &Text::new(new), &opts)
}

fn changes(diff: &LineDiff) -> Vec<(OpTag, std::ops::Range<usize>, std::ops::Range<usize>)> {
    diff.ops
        .iter()
        .filter(|op| op.is_change())
        .map(|op| (op.tag, op.old.clone(), op.new.clone()))
        .collect()
}

#[test]
fn histogram_matches_git() {
    // `git diff --no-index --histogram -U0` on the same pair.
    let diff = diff(OLD_RS, NEW_RS, Whitespace::Exact);
    let headers: Vec<String> = diff.hunks(0).iter().map(header).collect();
    assert_eq!(
        headers,
        ["@@ -3 +3 @@", "@@ -13,0 +14,4 @@", "@@ -21 +25 @@"]
    );
    assert_eq!(diff.stats(), (6, 2));

    // The same, through GitHub's patch parser.
    let git = "@@ -3 +3 @@ use std::fmt;\n-/// A point.\n+/// A point in the plane.\n\
               @@ -13,0 +14,4 @@ impl Point {\n@@ -21 +25 @@ impl fmt::Display for Point {\n";
    let parsed = Hunk::parse_patch(git);
    assert_eq!(parsed.len(), 3);
    assert_eq!(
        parsed[1],
        Hunk {
            old_start: 13,
            old_lines: 0,
            new_start: 14,
            new_lines: 4
        }
    );
}

#[test]
fn indent_heuristic_places_inserted_test() {
    let old = "#[test]\nfn a() {}\n\n#[test]\nfn c() {}\n";
    let new = "#[test]\nfn a() {}\n\n#[test]\nfn b() {}\n\n#[test]\nfn c() {}\n";
    let diff = diff(old, new, Whitespace::Exact);
    assert_eq!(changes(&diff), [(OpTag::Insert, 3..3, 3..6)]);
}

#[test]
fn hunks_merge_with_context() {
    let diff = diff(OLD_RS, NEW_RS, Whitespace::Exact);
    let hunks = diff.hunks(3);
    assert_eq!(hunks.len(), 3, "{hunks:?}");
    assert_eq!(hunks[0].old, 0..6);
    assert_eq!(hunks[0].new, 0..6);
}

#[test]
fn whitespace_modes_keep_line_numbers() {
    let old = "fn a() {\n    x( 1 );\n}\n";
    let new = "fn a() {\n        x( 1 );   \n}\nfn b() {}\n";
    assert_eq!(
        changes(&diff(old, new, Whitespace::Exact)),
        [(OpTag::Replace, 1..2, 1..2), (OpTag::Insert, 3..3, 3..4)]
    );
    assert_eq!(
        changes(&diff(old, new, Whitespace::IgnoreChange)),
        [(OpTag::Insert, 3..3, 3..4)]
    );

    let squeezed = "fn a() {\n    x(1);\n}\nfn b() {}\n";
    assert_eq!(
        changes(&diff(old, squeezed, Whitespace::IgnoreChange)),
        [(OpTag::Replace, 1..2, 1..2), (OpTag::Insert, 3..3, 3..4)]
    );
    assert_eq!(
        changes(&diff(old, squeezed, Whitespace::IgnoreAll)),
        [(OpTag::Insert, 3..3, 3..4)]
    );

    // Ignored lines still show as context with their own numbers.
    let rows = DiffRows::new(&diff(old, squeezed, Whitespace::IgnoreAll), &[], &[], 3);
    let added: Vec<_> = rows
        .rows
        .iter()
        .filter_map(|row| match row {
            Row::Line(line) if line.kind == LineKind::Added => line.new,
            _ => None,
        })
        .collect();
    assert_eq!(added, [3]);
}

#[test]
fn text_lines_and_endings() {
    let text = Text::new("a\r\nb\nc");
    assert_eq!(text.len(), 3);
    assert_eq!(text.as_str(), "a\nb\nc");
    assert_eq!(text.lines().collect::<Vec<_>>(), ["a", "b", "c"]);
    assert_eq!(
        (text.ending(0), text.ending(1), text.ending(2)),
        (Ending::CrLf, Ending::Lf, Ending::None)
    );
    assert!(!text.ends_with_newline());
    assert_eq!(text.line_with_ending(0), "a\n");

    // A lone CR doesn't end a line, as in git.
    let text = Text::new("a\rb\n");
    assert_eq!(text.len(), 1);
    assert_eq!(text.line(0), "a\u{240D}b");

    assert!(Text::new("").is_empty());
    assert_eq!(Text::new("\n").len(), 1);

    // Line endings alone aren't a change.
    assert!(diff("a\nb\n", "a\r\nb\r\n", Whitespace::Exact).is_empty());
}

#[test]
fn inline_highlights_changed_words() {
    let old = Text::new("let count = 1;\n");
    let new = Text::new("let amount = 1;\n");
    let diff = LineDiff::new(&old, &new, &DiffOptions::default());
    let inline = diff.inline(&old, &new);
    assert_eq!(
        inline,
        [
            InlineChange {
                side: Side::Left,
                line: 0,
                ranges: vec![4..9]
            },
            InlineChange {
                side: Side::Right,
                line: 0,
                ranges: vec![4..10]
            },
        ]
    );
}

#[test]
fn inline_cutoffs() {
    let run = |old: &str, new: &str| {
        let (old, new) = (Text::new(old), Text::new(new));
        LineDiff::new(&old, &new, &DiffOptions::default()).inline(&old, &new)
    };
    // Rewritten: under the similarity cutoff.
    assert!(
        run(
            "let count = compute(a, b);\n",
            "return Err(Error::Missing);\n"
        )
        .is_empty()
    );

    // A line over the length cutoff.
    let long_old = format!("{}\n", "word ".repeat(250));
    let long_new = format!("{}x\n", "word ".repeat(250));
    assert!(run(&long_old, &long_new).is_empty());

    // A block over the line cutoff.
    let block_old: String = (0..201).map(|i| format!("value {i}\n")).collect();
    let block_new: String = (0..201).map(|i| format!("value {i}!\n")).collect();
    assert!(run(&block_old, &block_new).is_empty());
    let block_old: String = (0..200).map(|i| format!("value {i}\n")).collect();
    let block_new: String = (0..200).map(|i| format!("value {i}!\n")).collect();
    assert_eq!(run(&block_old, &block_new).len(), 200);
}

#[test]
fn inline_with_caller_tokens() {
    let old = Text::new("let total = foo.bar_baz + offset;\n");
    let new = Text::new("let total = foo.bar_qux + offset;\n");
    let diff = LineDiff::new(&old, &new, &DiffOptions::default());
    // One token per character: only the changed characters highlight.
    let inline = diff.inline_with(&old, &new, |_, _, line| {
        line.char_indices()
            .map(|(at, c)| at..at + c.len_utf8())
            .collect()
    });
    assert_eq!(inline[0].ranges, [20..23]);
    // Default words treat `bar_baz` as one word.
    assert_eq!(diff.inline(&old, &new)[0].ranges, [16..23]);
}

fn function(name: &str) -> String {
    format!(
        "fn {name}(input: &str) -> usize {{\n    let trimmed = input.trim();\n    let parts = trimmed.split(',');\n    parts.count()\n}}\n"
    )
}

#[test]
fn moves_find_a_moved_function() {
    let filler: String = (0..30)
        .map(|i| format!("const C{i}: u32 = {i};\n"))
        .collect();
    let old = format!("{}\n{filler}", function("count_parts"));
    let new = format!("{filler}\n{}", function("count_parts"));
    let (old, new) = (Text::new(&old), Text::new(&new));
    let diff = LineDiff::new(&old, &new, &DiffOptions::default());
    let moves = diff.moves(&old, &new);
    assert_eq!(moves.len(), 1, "{moves:?}");
    assert!(moves[0].old.len() >= 5);
    assert_eq!(moves[0].old.start, 0);
    assert_eq!(moves[0].new.start, 31);
    assert_eq!(moves[0].indent, 0);

    // The rows link both ends.
    let file = FileDiff::with_diff(diff, &old, &new, 3);
    let moved: Vec<_> = file
        .rows
        .rows
        .iter()
        .filter_map(|row| match row {
            Row::Line(line) => line.moved,
            Row::Gap(_) => None,
        })
        .collect();
    assert!(moved.contains(&Moved::To(31)));
    assert!(moved.contains(&Moved::From(0)));

    // A tiny block isn't a move.
    let old = Text::new("a\nb\nx1\nx2\nx3\nx4\nx5\n");
    let new = Text::new("x1\nx2\nx3\nx4\nx5\na\nb\n");
    let diff = LineDiff::new(&old, &new, &DiffOptions::default());
    assert!(diff.moves(&old, &new).is_empty());
}

#[test]
fn binary_detection() {
    assert!(is_binary(b"PNG\0\x01"));
    assert!(!is_binary(b"plain text\n"));
    let mut late = vec![b'a'; BINARY_SNIFF_BYTES];
    late.push(0);
    assert!(!is_binary(&late));
}

#[test]
fn fold_thresholds() {
    assert_eq!(Fold::new(10, Some(10), false, false), Fold::Open);
    assert_eq!(Fold::new(10, Some(10), true, false), Fold::Binary);
    assert_eq!(
        Fold::new(COLLAPSE_BYTES + 1, None, false, false),
        Fold::Large
    );
    assert_eq!(
        Fold::new(10, Some(COLLAPSE_LINES + 1), false, false),
        Fold::Large
    );
    assert_eq!(Fold::new(10, Some(10), false, true), Fold::Generated);
    assert_eq!(Fold::new(READ_BYTES + 1, None, true, true), Fold::TooLarge);
}

#[test]
fn rows_collapse_and_expand() {
    let old: String = (0..20).map(|i| format!("line {i}\n")).collect();
    let new = old.replace("line 10\n", "line ten\n");
    let (old, new) = (Text::new(&old), Text::new(&new));
    let mut file = FileDiff::new(&old, &new, &DiffOptions::default());
    let rows = &file.rows.rows;
    // Gap, 3 context, removed, added, 3 context, gap.
    assert_eq!(rows.len(), 10);
    assert_eq!(
        rows[0],
        Row::Gap(Gap {
            old: 0..7,
            new: 0..7
        })
    );
    assert_eq!(
        rows[9],
        Row::Gap(Gap {
            old: 14..20,
            new: 14..20
        })
    );
    let Row::Line(removed) = &rows[4] else {
        panic!()
    };
    assert_eq!(
        (removed.kind, removed.old, removed.new),
        (LineKind::Removed, Some(10), None)
    );
    assert_eq!(removed.inline, [5..7]);

    assert!(file.rows.expand(0, Expand::End(2)));
    assert_eq!(
        file.rows.rows[0],
        Row::Gap(Gap {
            old: 0..5,
            new: 0..5
        })
    );
    assert!(file.rows.expand(0, Expand::Start(2)));
    assert_eq!(
        file.rows.rows[2],
        Row::Gap(Gap {
            old: 2..5,
            new: 2..5
        })
    );
    assert!(file.rows.expand(2, Expand::All));
    assert!(!file.rows.expand(2, Expand::All));
    assert!(matches!(file.rows.rows[0], Row::Line(_)));
    assert_eq!(file.rows.rows.len(), 16);

    // An unchanged file is one gap.
    let same = FileDiff::new(&old, &old, &DiffOptions::default());
    assert_eq!(
        same.rows.rows,
        [Row::Gap(Gap {
            old: 0..20,
            new: 0..20
        })]
    );
}

fn sides<'a>(
    old_base: &'a str,
    old_head: &'a str,
    new_base: &'a str,
    new_head: &'a str,
) -> Sides<'a> {
    Sides {
        old_base: Some(old_base),
        old_head: Some(old_head),
        new_base: Some(new_base),
        new_head: Some(new_head),
    }
}

#[test]
fn interdiff_head_to_head() {
    let base = "a\nb\nc\n";
    let interdiff = Interdiff::new(
        &sides(base, "a\nB\nc\n", base, "a\nB2\nc\n"),
        &DiffOptions::default(),
    );
    assert_eq!(interdiff.mode, InterdiffMode::HeadToHead);
    assert_eq!(interdiff.left, "a\nB\nc\n");
    assert_eq!(changes(&interdiff.diff), [(OpTag::Replace, 1..2, 1..2)]);
}

#[test]
fn interdiff_rebased_hides_upstream() {
    let old_base = "one\ntwo\nthree\nfour\nfive\n";
    let old_head = "one\nTWO\nthree\nfour\nfive\n";
    let new_base = "one\ntwo\nthree\nfour\nfive\nsix\n";
    // Same change, rebased, plus one new edit by the author.
    let new_head = "one\nTWO\nthree\nfour!\nfive\nsix\n";
    let interdiff = Interdiff::new(
        &sides(old_base, old_head, new_base, new_head),
        &DiffOptions::default(),
    );
    assert_eq!(interdiff.mode, InterdiffMode::Rebased);
    assert_eq!(interdiff.left, "one\nTWO\nthree\nfour\nfive\nsix\n");
    assert_eq!(changes(&interdiff.diff), [(OpTag::Replace, 3..4, 3..4)]);
}

#[test]
fn interdiff_conflict_falls_back_with_marks() {
    let old_base = "a\nb\nc\n";
    let old_head = "a\nB-author\nc\n";
    let new_base = "a\nB-upstream\nc\nd-upstream\n";
    let new_head = "a\nB-author2\nc\nd-upstream\n";
    let interdiff = Interdiff::new(
        &sides(old_base, old_head, new_base, new_head),
        &DiffOptions::default(),
    );
    assert_eq!(interdiff.mode, InterdiffMode::RebaseConflict);
    assert_eq!(interdiff.left, old_head);
    assert_eq!(interdiff.rebase, [3..4]);

    let (left, right) = (Text::new(&interdiff.left), Text::new(new_head));
    let mut file = FileDiff::with_diff(interdiff.diff.clone(), &left, &right, 3);
    file.rows.mark_rebase(&interdiff.rebase);
    let marked: Vec<_> = file
        .rows
        .rows
        .iter()
        .filter_map(|row| match row {
            Row::Line(line) if line.rebase => line.new,
            _ => None,
        })
        .collect();
    assert_eq!(marked, [3]);
}

#[test]
fn interdiff_added_and_removed_files() {
    let opts = DiffOptions::default();
    let added = Interdiff::new(
        &Sides {
            new_head: Some("x\ny\n"),
            ..Sides::default()
        },
        &opts,
    );
    assert_eq!(added.mode, InterdiffMode::HeadToHead);
    assert_eq!(changes(&added.diff), [(OpTag::Insert, 0..0, 0..2)]);

    let removed = Interdiff::new(
        &Sides {
            old_base: Some("x\n"),
            old_head: Some("x\ny\n"),
            new_base: Some("x\n"),
            new_head: None,
        },
        &opts,
    );
    assert_eq!(changes(&removed.diff), [(OpTag::Delete, 0..2, 0..0)]);

    // Added in the old revision, with the base gaining the file upstream too.
    let both = Interdiff::new(
        &Sides {
            old_base: None,
            old_head: Some("mine\n"),
            new_base: Some("theirs\n"),
            new_head: Some("theirs\n"),
        },
        &opts,
    );
    assert_eq!(both.mode, InterdiffMode::RebaseConflict);
}

/// A base edit: replace `len` lines at `at` with `with` new lines.
#[derive(Clone, Debug)]
struct Edit {
    at: usize,
    len: usize,
    with: usize,
}

fn apply(lines: &[String], edits: &[Edit], tag: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut at = 0;
    for (n, edit) in edits.iter().enumerate() {
        out.extend_from_slice(&lines[at..edit.at]);
        out.extend((0..edit.with).map(|k| format!("{tag} {n}.{k}")));
        at = edit.at + edit.len;
    }
    out.extend_from_slice(&lines[at..]);
    out
}

/// Edits at sorted, non-touching positions in `0..len`, each tagged by owner.
fn edits(len: usize) -> impl Strategy<Value = Vec<(bool, Edit)>> {
    prop::collection::vec((any::<bool>(), 0..len, 0usize..3, 0usize..3), 1..6).prop_map(
        move |raw| {
            let mut raw = raw;
            raw.sort_by_key(|(_, at, _, _)| *at);
            let mut out: Vec<(bool, Edit)> = Vec::new();
            let mut next_free = 0;
            for (mine, at, len_, with) in raw {
                // At least one untouched line between edits, so the merge has an anchor.
                let at = at.max(next_free);
                let len_ = len_.min(len.saturating_sub(at));
                if at >= len || (len_ == 0 && with == 0) {
                    continue;
                }
                out.push((
                    mine,
                    Edit {
                        at,
                        len: len_,
                        with,
                    },
                ));
                next_free = at + len_ + 1;
            }
            out
        },
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// An unchanged pull request rebased onto a base with disjoint edits has an empty interdiff.
    #[test]
    fn interdiff_of_pure_rebase_is_empty(len in 4usize..40, edits in edits(40)) {
        let base: Vec<String> = (0..len).map(|i| format!("line {i}")).collect();
        let edits: Vec<(bool, Edit)> = edits.into_iter().filter(|(_, e)| e.at + e.len <= len && e.at < len).collect();
        let mine: Vec<Edit> = edits.iter().filter(|(m, _)| *m).map(|(_, e)| e.clone()).collect();
        let upstream: Vec<Edit> = edits.iter().filter(|(m, _)| !*m).map(|(_, e)| e.clone()).collect();
        prop_assume!(!upstream.is_empty());

        let join = |lines: Vec<String>| lines.iter().map(|l| format!("{l}\n")).collect::<String>();
        let old_base = join(base.clone());
        let old_head = join(apply(&base, &mine, "mine"));
        let new_base = join(apply(&base, &upstream, "upstream"));
        // Both edit sets on the original base, in position order.
        let mut all: Vec<(bool, Edit)> = edits.clone();
        all.sort_by_key(|(_, e)| e.at);
        let mut new_head = Vec::new();
        let mut at = 0;
        let (mut n_mine, mut n_up) = (0, 0);
        for (is_mine, edit) in &all {
            new_head.extend_from_slice(&base[at..edit.at]);
            let (tag, n) = if *is_mine { ("mine", &mut n_mine) } else { ("upstream", &mut n_up) };
            new_head.extend((0..edit.with).map(|k| format!("{tag} {n}.{k}")));
            *n += 1;
            at = edit.at + edit.len;
        }
        new_head.extend_from_slice(&base[at..]);
        let new_head = join(new_head);

        let interdiff = Interdiff::new(
            &sides(&old_base, &old_head, &new_base, &new_head),
            &DiffOptions::default(),
        );
        prop_assert_eq!(interdiff.mode, InterdiffMode::Rebased);
        prop_assert_eq!(&interdiff.left, &new_head);
        prop_assert!(interdiff.diff.is_empty());
    }
}

#[test]
fn commentable_from_hunks() {
    let patch = "@@ -10,4 +10,6 @@ fn a() {\n context\n-old\n+new\n+new\n context\n@@ -40,0 +43,2 @@\n+x\n+y\n";
    let hunks = Hunk::parse_patch(patch);
    let commentable = Commentable::new(Some(&hunks));
    assert!(commentable.line(Side::Right, 10));
    assert!(commentable.line(Side::Right, 15));
    assert!(!commentable.line(Side::Right, 16));
    assert!(commentable.line(Side::Left, 13));
    assert!(!commentable.line(Side::Left, 14));
    assert!(commentable.line(Side::Right, 44));
    assert!(
        !commentable.line(Side::Left, 40),
        "the second hunk has no old lines"
    );
    assert!(commentable.range(Side::Right, 11, 14));
    assert!(
        !commentable.range(Side::Right, 14, 43),
        "a range must lie in one hunk"
    );
    assert!(!commentable.range(Side::Right, 12, 11));

    let none = Commentable::new(None);
    assert!(none.is_file_only());
    assert!(!none.line(Side::Right, 1));

    assert_eq!(
        Hunk::parse_header("@@ -1 +1,0 @@"),
        Some(Hunk {
            old_start: 1,
            old_lines: 1,
            new_start: 1,
            new_lines: 0
        })
    );
    assert_eq!(Hunk::parse_header("@@ nonsense @@"), None);
}

#[test]
fn wire_shapes() {
    assert_eq!(serde_json::to_string(&Side::Right).unwrap(), "\"right\"");
    assert_eq!(
        serde_json::to_string(&FileStatus::Renamed).unwrap(),
        "\"renamed\""
    );
    assert_eq!(
        serde_json::to_string(&Whitespace::IgnoreChange).unwrap(),
        "\"ignore_change\""
    );
    let hunk: Hunk =
        serde_json::from_str(r#"{"old_start":1,"old_lines":2,"new_start":3,"new_lines":4}"#)
            .unwrap();
    assert_eq!(hunk.new_lines, 4);
}

fn thread(start: u32, line: u32, body: &str) -> SuggestionThread<'_> {
    SuggestionThread {
        start,
        line,
        side: Side::Right,
        outdated: false,
        body,
    }
}

#[test]
fn suggestion_parse() {
    let body = "Try this:\n```suggestion\nlet x = 2;\n```\nand\n~~~~ suggestion\n\n~~~~\n```rust\nno\n```\n";
    let parsed = Suggestion::parse(body);
    assert_eq!(
        parsed,
        [
            Suggestion {
                text: "let x = 2;\n".into()
            },
            Suggestion { text: "\n".into() }
        ]
    );
    assert_eq!(
        Suggestion::parse("```suggestion\n```"),
        [Suggestion {
            text: String::new()
        }]
    );
    assert_eq!(
        Suggestion::parse("```suggestion\r\na\r\nb\r\n```\r\n")[0].text,
        "a\nb\n"
    );
    assert!(Suggestion::parse("no fences").is_empty());
}

#[test]
fn suggestion_apply() {
    let head = "one\ntwo\nthree\nfour\n";
    let applied = Suggestion::apply(
        head,
        &[
            thread(4, 4, "```suggestion\nFOUR\n```"),
            thread(1, 2, "```suggestion\nuno\ndos\ndos-bis\n```"),
        ],
    )
    .unwrap();
    assert_eq!(applied, "uno\ndos\ndos-bis\nthree\nFOUR\n");

    // An empty suggestion deletes; CRLF and a missing final newline are kept.
    assert_eq!(
        Suggestion::apply("a\r\nb\r\nc", &[thread(2, 2, "```suggestion\n```")]).unwrap(),
        "a\r\nc"
    );
    assert_eq!(
        Suggestion::apply("a\r\nb\r\nc", &[thread(3, 3, "```suggestion\nC\nD\n```")]).unwrap(),
        "a\r\nb\r\nC\nD"
    );
    assert_eq!(
        Suggestion::apply("a\r\nb\r\n", &[thread(1, 1, "```suggestion\nx\ny\n```")]).unwrap(),
        "x\r\ny\r\nb\r\n"
    );
}

#[test]
fn suggestion_refusals() {
    let head = "one\ntwo\nthree\n";
    let fence = "```suggestion\nx\n```";
    let err = Suggestion::apply(head, &[thread(1, 2, fence), thread(2, 3, fence)]).unwrap_err();
    assert_eq!(
        err,
        SuggestionError::Overlap {
            first: 0,
            second: 1
        }
    );
    assert_eq!(
        crate::codes::Coded::code(&err),
        crate::codes::Code::SuggestionInvalid
    );

    let outdated = SuggestionThread {
        outdated: true,
        ..thread(1, 1, fence)
    };
    let err = Suggestion::apply(head, &[outdated]).unwrap_err();
    assert_eq!(err, SuggestionError::Outdated { thread: 0 });
    assert_eq!(
        crate::codes::Coded::code(&err),
        crate::codes::Code::ThreadOutdated
    );

    let left = SuggestionThread {
        side: Side::Left,
        ..thread(1, 1, fence)
    };
    assert_eq!(
        Suggestion::apply(head, &[left]),
        Err(SuggestionError::LeftSide { thread: 0 })
    );
    assert_eq!(
        Suggestion::apply(head, &[thread(1, 1, "just words")]),
        Err(SuggestionError::Missing { thread: 0 })
    );
    assert_eq!(
        Suggestion::apply(head, &[thread(1, 1, &format!("{fence}\n{fence}"))]),
        Err(SuggestionError::Multiple { thread: 0 })
    );
    assert!(matches!(
        Suggestion::apply(head, &[thread(3, 4, fence)]),
        Err(SuggestionError::OutOfRange { thread: 0, .. })
    ));

    // Every refusal has its own code.
    let codes: std::collections::BTreeSet<_> = [
        SuggestionError::Missing { thread: 0 },
        SuggestionError::Multiple { thread: 0 },
        SuggestionError::LeftSide { thread: 0 },
        SuggestionError::Outdated { thread: 0 },
        SuggestionError::OutOfRange { thread: 0, start: 1, end: 2, lines: 1 },
        SuggestionError::Overlap { first: 0, second: 1 },
    ]
    .iter()
    .map(crate::codes::Coded::code)
    .collect();
    assert_eq!(codes.len(), 6);
}

#[test]
fn generated_files() {
    let attrs = "# generated code\n/gen/** linguist-generated\n*.pb.go linguist-generated=true\nschema.json -diff\n\
                 Cargo.lock -linguist-generated\nvendor/[a-c]*.js linguist-generated\n";
    let generated = Generated::new(attrs);
    assert!(generated.is_generated("gen/api/client.rs"));
    assert!(generated.is_generated("services/x/api.pb.go"));
    assert!(generated.is_generated("schema.json"));
    assert!(generated.is_generated("deep/dir/schema.json"));
    assert!(generated.is_generated("web/package-lock.json"));
    assert!(generated.is_generated("static/app.min.js"));
    assert!(generated.is_generated("flake.lock"));
    assert!(generated.is_generated("vendor/b-lib.js"));
    assert!(!generated.is_generated("vendor/d-lib.js"));
    assert!(
        !generated.is_generated("Cargo.lock"),
        "unset by .gitattributes"
    );
    assert!(
        !generated.is_generated("src/gen/main.rs"),
        "/gen is anchored at the root"
    );
    assert!(!generated.is_generated("src/main.rs"));

    let plain = Generated::new("");
    assert!(plain.is_generated("Cargo.lock"));
    assert!(plain.is_generated("crates/x/Cargo.lock"));
    assert!(!plain.is_generated("Cargo.toml"));
}
