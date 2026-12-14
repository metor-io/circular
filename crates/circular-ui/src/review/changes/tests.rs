use circular_types::diff::{DiffOptions, FileDiff};
use circular_types::pull::ReviewSummary;
use serde_json::json;

use super::*;

fn me() -> UserId {
    UserId::new("U_me").unwrap()
}

fn file(path: &str, status: &str, base: Option<&str>, head: Option<&str>) -> serde_json::Value {
    json!({
        "path": path, "status": status, "base_blob": base, "head_blob": head,
        "additions": 1, "deletions": 1, "size": 10, "binary": false, "generated": false,
    })
}

fn revision(ordinal: u32, head: &str, merge_base: &str, files: Vec<serde_json::Value>) -> PullRevision {
    serde_json::from_value(json!({
        "pull": "PR_1", "ordinal": ordinal, "head": head, "base_tip": merge_base,
        "merge_base": merge_base, "kind": "push", "observed_at": "2026-12-01T00:00:00Z",
        "files": files,
    }))
    .unwrap()
}

fn pull(reviews: Vec<ReviewSummary>) -> PullHead {
    let mut p: PullHead = serde_json::from_value(json!({
        "repo": "R_1", "number": 1, "title": "t", "state": "open", "draft": false,
        "base": {"name": "main", "oid": "b"}, "head": {"name": "topic", "oid": "h3"},
        "changed_files": 1, "additions": 1, "deletions": 1, "mergeable": "mergeable",
        "comment_count": 0, "github_created_at": "2026-12-01T00:00:00Z",
        "github_updated_at": "2026-12-01T00:00:00Z",
    }))
    .unwrap();
    p.latest_reviews = reviews;
    p
}

fn reviewed(commit: &str) -> ReviewSummary {
    serde_json::from_value(json!({
        "review": "PRR_1", "author": "U_me", "state": "approved", "commit": commit,
        "submitted_at": "2026-12-02T00:00:00Z",
    }))
    .unwrap()
}

fn thread(path: &str, subject: serde_json::Value, outdated: bool) -> ReviewThread {
    serde_json::from_value(json!({
        "pull": "PR_1", "path": path, "subject": subject, "original": subject,
        "outdated": outdated, "resolved": false, "comments": [],
    }))
    .unwrap()
}

fn right(line: u32) -> serde_json::Value {
    json!({"on": "line", "side": "right", "line": line})
}

fn three() -> Vec<PullRevision> {
    vec![
        revision(1, "h1", "m", vec![file("a.rs", "modified", Some("a0"), Some("a1"))]),
        revision(2, "h2", "m", vec![file("a.rs", "modified", Some("a0"), Some("a2"))]),
        revision(
            3,
            "h3",
            "m",
            vec![file("a.rs", "modified", Some("a0"), Some("a2")), file("b.rs", "added", None, Some("b3"))],
        ),
    ]
}

#[test]
fn the_default_range_starts_at_your_review() {
    let revs = three();
    let refs: Vec<&PullRevision> = revs.iter().collect();
    // No review: every change.
    let all = RevRange::default_for(&refs, &pull(vec![]), &me()).unwrap();
    assert_eq!(all, RevRange { from: Rev::Base, to: 3 });
    // Reviewed v2: since then.
    let since = RevRange::default_for(&refs, &pull(vec![reviewed("h2")]), &me()).unwrap();
    assert_eq!(since, RevRange { from: Rev::V(2), to: 3 });
    assert_eq!(since.label(Some(since), 3), "Since your review (v2 → v3)");
    assert_eq!(all.label(Some(since), 3), "All changes");
    // Reviewed the head, or a commit no revision has: every change.
    assert_eq!(RevRange::default_for(&refs, &pull(vec![reviewed("h3")]), &me()), Some(all));
    assert_eq!(RevRange::default_for(&refs, &pull(vec![reviewed("gone")]), &me()), Some(all));
    assert_eq!(RevRange::default_for(&[], &pull(vec![]), &me()), None);

    // The route's ends win when they make sense.
    let at = |from, to| ChangesAt { from, to, ..ChangesAt::default() };
    let p = pull(vec![reviewed("h2")]);
    assert_eq!(RevRange::resolve(&at(None, None), &refs, &p, &me()), Some(since));
    assert_eq!(RevRange::resolve(&at(Some(Rev::Base), None), &refs, &p, &me()), Some(all));
    assert_eq!(
        RevRange::resolve(&at(Some(Rev::V(1)), Some(Rev::V(2))), &refs, &p, &me()),
        Some(RevRange { from: Rev::V(1), to: 2 })
    );
    // A from at or past to, or an unknown revision, falls back.
    assert_eq!(
        RevRange::resolve(&at(None, Some(Rev::V(2))), &refs, &p, &me()),
        Some(RevRange { from: Rev::Base, to: 2 })
    );
    assert_eq!(RevRange::resolve(&at(Some(Rev::V(9)), Some(Rev::V(7))), &refs, &p, &me()), Some(since));

    // Strip positions: base is 0.
    assert_eq!(since.positions(&refs), (2, 3));
    assert_eq!(RevRange::from_positions(&refs, (0, 2)), Some(RevRange { from: Rev::Base, to: 2 }));
    assert_eq!(RevRange::from_positions(&refs, (1, 0)), None);
}

#[test]
fn range_files_follow_the_tree_and_interdiffs_take_four_blobs() {
    let revs = [
        revision(1, "h1", "m", vec![file("z.rs", "modified", Some("z0"), Some("z1")), file("src/a.rs", "modified", Some("a0"), Some("a1"))]),
        revision(
            2,
            "h2",
            "m",
            vec![
                file("z.rs", "modified", Some("z0"), Some("z1")),
                file("src/a.rs", "modified", Some("a0"), Some("a2")),
                file("src/new.rs", "added", None, Some("n2")),
            ],
        ),
    ];
    let refs: Vec<&PullRevision> = revs.iter().collect();
    let files = range_files(&refs, RevRange { from: Rev::Base, to: 2 });
    let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
    // Folders first, as the tree shows them.
    assert_eq!(paths, ["src/a.rs", "src/new.rs", "z.rs"]);
    assert_eq!(
        files[1].sides,
        Sides::Plain { left: None, right: Some(BlobRef::Oid("n2".into())) }
    );
    assert_eq!(files[0].stats, Some((1, 1)));

    let inter = range_files(&refs, RevRange { from: Rev::V(1), to: 2 });
    let oid = |s: &str| Some(BlobRef::Oid(s.into()));
    assert_eq!(
        inter[0].sides,
        Sides::Inter { old_base: oid("a0"), old_head: oid("a1"), new_base: oid("a0"), new_head: oid("a2") }
    );
    assert!(!inter[0].unchanged);
    // Only in v2: v1 stood at the merge base, which the bases share.
    assert_eq!(inter[1].sides, Sides::Inter { old_base: None, old_head: None, new_base: None, new_head: oid("n2") });
    // The same blobs in both: unchanged, listed dimmed.
    assert!(inter[2].unchanged);
    assert_eq!(inter[0].stats, None);

    // Different merge bases: a file one revision lacks is read at its merge base.
    let moved = [
        revision(1, "h1", "m1", vec![file("a.rs", "modified", Some("a0"), Some("a1"))]),
        revision(2, "h2", "m2", vec![file("b.rs", "modified", Some("b0"), Some("b2"))]),
    ];
    let refs: Vec<&PullRevision> = moved.iter().collect();
    let inter = range_files(&refs, RevRange { from: Rev::V(1), to: 2 });
    let at = |commit: &str, path: &str| Some(BlobRef::At { commit: commit.into(), path: path.into() });
    assert_eq!(
        inter[0].sides,
        Sides::Inter { old_base: oid("a0"), old_head: oid("a1"), new_base: at("m2", "a.rs"), new_head: at("m2", "a.rs") }
    );
    assert_eq!(
        inter[1].sides,
        Sides::Inter { old_base: at("m1", "b.rs"), old_head: at("m1", "b.rs"), new_base: oid("b0"), new_head: oid("b2") }
    );
}

/// The rows as short strings: `H path`, `N text [action]`, `F hidden`, `+12`, `-3`, ` 4`
/// (context, by its new number), `T thread`.
fn show(rows: &[DiffRow], refs: &[RowRef]) -> Vec<String> {
    rows.iter()
        .zip(refs)
        .map(|(row, r)| match (row, r) {
            (DiffRow::File(h), _) => format!("H {}{}", h.path, if h.folded { " folded" } else { "" }),
            (DiffRow::Notice(n), _) => match &n.action {
                Some(a) => format!("N {} [{a}]", n.text),
                None => format!("N {}", n.text),
            },
            (DiffRow::Fold(f), _) => format!("F {}", f.hidden),
            (DiffRow::Line(l), _) => match l.kind {
                view::LineKind::Added => format!("+{}", l.new.unwrap()),
                view::LineKind::Removed => format!("-{}", l.old.unwrap()),
                view::LineKind::Context => format!(" {}", l.new.unwrap()),
            },
            (DiffRow::Block { .. }, RowRef::Thread { thread, .. }) => format!("T {thread}"),
            (DiffRow::Block { .. }, RowRef::Composer(_)) => "C".to_owned(),
            (DiffRow::Block { .. }, _) => "B".to_owned(),
        })
        .collect()
}

fn plain(path: &str, status: FileStatus) -> RangeFile {
    RangeFile {
        path: path.into(),
        previous_path: None,
        status,
        sides: Sides::Plain { left: None, right: None },
        stats: None,
        size: 10,
        binary: false,
        generated: false,
        unchanged: false,
        hunks: None,
    }
}

/// Builds a file's rows from two texts with `threads`.
fn rows_of(
    file: &RangeFile,
    old: &str,
    new: &str,
    threads: &[(ThreadId, &ReviewThread)],
    interdiff: bool,
    right_is_head: bool,
    aside_open: bool,
) -> Vec<String> {
    let (old, new) = (Text::new(old), Text::new(new));
    let diff = FileDiff::new(&old, &new, &DiffOptions::default());
    let (a, d) = diff.diff.stats();
    let input = FileInput {
        index: 0,
        header: file.header(Some((a, d)), false),
        body: Body::Diff(Shown {
            rows: &diff.rows,
            old: SideText { text: &old, spans: None },
            new: SideText { text: &new, spans: None },
            moves: true,
            empty: diff.diff.is_empty().then_some("Renamed without changes"),
            note: None,
        }),
        threads,
        interdiff,
        right_is_head,
        aside_open,
        composer: None,
        commentable: None,
    };
    let (rows, refs) = file_rows(&input);
    assert_eq!(rows.len(), refs.len());
    show(&rows, &refs)
}

fn numbered(n: usize) -> String {
    (1..=n).map(|i| format!("line {i}\n")).collect()
}

#[test]
fn rows_for_each_kind_of_file() {
    let added = plain("new.rs", FileStatus::Added);
    assert_eq!(rows_of(&added, "", "a\nb\n", &[], false, true, false), ["H new.rs", "+1", "+2"]);
    let removed = plain("old.rs", FileStatus::Removed);
    assert_eq!(rows_of(&removed, "a\nb\n", "", &[], false, true, false), ["H old.rs", "-1", "-2"]);

    // A rename without changes says so.
    let mut renamed = plain("b.rs", FileStatus::Renamed);
    renamed.previous_path = Some("a.rs".into());
    assert_eq!(renamed.header(None, false).old_path.as_deref(), Some("a.rs"));
    assert_eq!(rows_of(&renamed, "x\n", "x\n", &[], false, true, false), ["H b.rs", "N Renamed without changes"]);

    // Context beyond three lines folds, with its scope on the fold before the next hunk.
    let old = format!("fn outer() {{\n{}", numbered(20));
    let new = old.replace("line 12\n", "line twelve\n");
    let rows = rows_of(&plain("m.rs", FileStatus::Modified), &old, &new, &[], false, true, false);
    assert_eq!(rows, ["H m.rs", "F 9", " 10", " 11", " 12", "-13", "+13", " 14", " 15", " 16", "F 5"]);

    // Files that aren't diffed: binary and too large say why, large and generated offer the
    // diff, and a folded file is its header.
    let body_rows = |file: &RangeFile, body: Body, folded: bool| {
        let input = FileInput {
            index: 0,
            header: file.header(None, folded),
            body,
            threads: &[],
            interdiff: false,
            right_is_head: true,
            aside_open: false,
            composer: None,
            commentable: None,
        };
        let (rows, refs) = file_rows(&input);
        show(&rows, &refs)
    };
    let mut bin = plain("logo.png", FileStatus::Added);
    bin.binary = true;
    assert_eq!(bin.fold(None), Fold::Binary);
    assert_eq!(bin.header(None, false).tag.as_deref(), Some("binary"));
    assert_eq!(body_rows(&bin, Body::Folded(Fold::Binary, None), false), ["H logo.png", "N Binary file not shown"]);
    let mut lock = plain("Cargo.lock", FileStatus::Modified);
    lock.generated = true;
    assert_eq!(lock.fold(None), Fold::Generated);
    assert_eq!(body_rows(&lock, Body::Folded(Fold::Generated, None), false), ["H Cargo.lock", "N Generated [Load diff]"]);
    let mut big = plain("big.rs", FileStatus::Modified);
    assert_eq!(big.fold(Some(24_000)), Fold::Large);
    big.size = 20 * 1024 * 1024;
    assert_eq!(big.fold(None), Fold::TooLarge);
    assert_eq!(
        body_rows(&big, Body::Folded(Fold::Large, Some(24_000)), false),
        ["H big.rs", "N Large diff · 24,000 lines [Load diff]"]
    );
    assert_eq!(
        body_rows(&big, Body::Folded(Fold::TooLarge, None), false),
        ["H big.rs", "N Over 10 MiB: comment on the file only"]
    );
    assert_eq!(body_rows(&big, Body::Loading, false), ["H big.rs", "N Loading…"]);
    assert_eq!(body_rows(&big, Body::Failed("gone"), false), ["H big.rs", "N Couldn't read the file: gone [Retry]"]);
    assert_eq!(body_rows(&big, Body::Loading, true), ["H big.rs folded"]);
}

#[test]
fn threads_sit_where_they_were_written() {
    let id = |s: &str| ThreadId::new(s).unwrap();
    let old = numbered(10);
    let new = old.replace("line 5\n", "line five\n");
    let f = plain("m.rs", FileStatus::Modified);

    // On a right line, after it; on a range, after its last line.
    let on = thread("m.rs", right(5), false);
    let range = thread("m.rs", json!({"on": "line", "side": "right", "line": 7, "start": {"side": "right", "line": 6}}), false);
    let left = thread("m.rs", json!({"on": "line", "side": "left", "line": 5}), false);
    let whole = thread("m.rs", json!({"on": "file"}), false);
    let threads = [(id("T_on"), &on), (id("T_range"), &range), (id("T_left"), &left), (id("T_file"), &whole)];
    let rows = rows_of(&f, &old, &new, &threads, false, true, false);
    assert_eq!(
        rows,
        ["H m.rs", "T T_file", "F 1", " 2", " 3", " 4", "-5", "T T_left", "+5", "T T_on", " 6", " 7", "T T_range", " 8", "F 2"]
    );

    // Outdated threads, and lines the diff doesn't show, gather in a fold under the header.
    let outdated = thread("m.rs", right(5), true);
    let hidden = thread("m.rs", right(1), false);
    let threads = [(id("T_old"), &outdated), (id("T_hidden"), &hidden)];
    let rows = rows_of(&f, &old, &new, &threads, false, true, false);
    assert_eq!(rows[..2], ["H m.rs".to_owned(), "N Outdated · 1, not on the lines shown · 1 [Show]".to_owned()]);
    let rows = rows_of(&f, &old, &new, &threads, false, true, true);
    assert_eq!(rows[..4], ["H m.rs", "N Outdated · 1, not on the lines shown · 1 [Hide]", "T T_old", "T T_hidden"]);

    // An interdiff ending at the head places right-side threads, never left-side ones, which
    // anchor to the merge base.
    let threads = [(id("T_on"), &on), (id("T_left"), &left)];
    let rows = rows_of(&f, &old, &new, &threads, true, true, false);
    assert!(rows.contains(&"T T_on".to_owned()));
    assert!(rows.contains(&"N Not on the lines shown · 1 [Show]".to_owned()));
    // One that ends before the head places none.
    let rows = rows_of(&f, &old, &new, &threads, true, false, false);
    assert!(rows.contains(&"N Not on the lines shown · 2 [Show]".to_owned()));
    assert_eq!(Place::of(&on, true, false), Place::Aside);
    assert_eq!(Place::of(&on, false, true), Place::Line { side: Side::Right, line: 4 });
}

#[test]
fn keys_move_by_change_file_and_thread() {
    let id = |s: &str| ThreadId::new(s).unwrap();
    let old = numbered(30);
    let new = old.replace("line 5\n", "line five\n").replace("line 25\n", "line 25b\n");
    let (o, n) = (Text::new(&old), Text::new(&new));
    let diff = FileDiff::new(&o, &n, &DiffOptions::default());
    let t = thread("a.rs", right(25), false);
    let threads = [(id("T_a"), &t)];
    let mut rows = Vec::new();
    let mut refs = Vec::new();
    for (index, path) in ["a.rs", "b.rs"].into_iter().enumerate() {
        let input = FileInput {
            index,
            header: plain(path, FileStatus::Modified).header(None, false),
            body: Body::Diff(Shown {
                rows: &diff.rows,
                old: SideText { text: &o, spans: None },
                new: SideText { text: &n, spans: None },
                moves: false,
                empty: None,
                note: None,
            }),
            threads: if index == 0 { &threads } else { &[] },
            interdiff: false,
            right_is_head: true,
            aside_open: false,
            composer: None,
            commentable: None,
        };
        let (r, f) = file_rows(&input);
        rows.extend(r);
        refs.extend(f);
    }
    let shown = show(&rows, &refs);
    let at = |s: &str, from: usize| shown.iter().skip(from).position(|r| r == s).map(|p| p + from);
    let first = at("-5", 0).unwrap();
    let second = at("-25", 0).unwrap();
    let third = at("-5", second).unwrap();
    // J from nowhere is the first change; J and K step across files.
    assert_eq!(next_change(&rows, None, true), Some(first));
    assert_eq!(next_change(&rows, Some(first), true), Some(second));
    assert_eq!(next_change(&rows, Some(first + 1), true), Some(second));
    assert_eq!(next_change(&rows, Some(second), true), Some(third));
    assert_eq!(next_change(&rows, Some(third), false), Some(second));
    assert_eq!(next_change(&rows, Some(first), false), None);

    // N and P by file headers; P inside a file goes to the one before.
    let b = at("H b.rs", 0).unwrap();
    assert_eq!(next_file(&refs, Some(first), true), Some(b));
    assert_eq!(next_file(&refs, Some(b + 3), false), Some(0));
    assert_eq!(next_file(&refs, Some(first), false), None);

    // Shift-N to the open thread.
    let card = at("T T_a", 0).unwrap();
    assert_eq!(next_thread(&refs, Some(0), true, |_| true), Some(card));
    assert_eq!(next_thread(&refs, Some(0), true, |_| false), None);
    assert_eq!(next_thread(&refs, None, false, |_| true), Some(card));

    // A line's row, and the gap holding a hidden one.
    assert_eq!(row_of_line(&rows, &refs, 1, Side::Right, 25), Some(at("+25", b).unwrap()));
    assert_eq!(row_of_line(&rows, &refs, 0, Side::Right, 15), None);
    assert!(gap_holding(&diff.rows, Side::Right, 14).is_some());
    assert_eq!(gap_holding(&diff.rows, Side::Right, 4), None);
}

#[test]
fn find_tabs_and_scopes() {
    let mut a = DiffLine::new(view::LineKind::Context, Some(1), Some(1), "let Foo = foo;");
    a.kind = view::LineKind::Context;
    let rows = vec![DiffRow::File(FileHeader::default()), DiffRow::Line(a)];
    let hits = find(&rows, "foo", false);
    assert_eq!(hits, [FindMatch { row: 1, range: 4..7 }, FindMatch { row: 1, range: 10..13 }]);
    assert_eq!(find(&rows, "Foo", true).len(), 1);
    assert!(find(&rows, "", false).is_empty());

    let tabs = Tabs::new("\tx\ty");
    assert_eq!(tabs.text("\tx\ty"), "    x   y");
    assert_eq!(tabs.range(&(1..2)), 4..5);
    assert_eq!(tabs.range(&(3..4)), 8..9);
    assert!(Tabs::new("plain").is_identity());

    let text = Text::new("impl Foo {\n    fn bar() {\n        x\n");
    assert_eq!(scope(&text, 2).as_deref(), Some("impl Foo"));
    assert_eq!(scope(&text, 0), None);
    assert_eq!(thousands(1_234_567), "1,234,567");
    assert_eq!(thousands(12), "12");
}


#[test]
fn the_composer_sits_after_its_line_and_its_threads() {
    let id = |s: &str| ThreadId::new(s).unwrap();
    let old = numbered(6);
    let new = old.replace("line 3\n", "line three\n");
    let (o, n) = (Text::new(&old), Text::new(&new));
    let diff = FileDiff::new(&o, &n, &DiffOptions::default());
    let on = thread("m.rs", right(3), false);
    let threads = [(id("T_on"), &on)];
    let hunks = [Hunk { old_start: 1, old_lines: 6, new_start: 1, new_lines: 6 }];
    let commentable = Commentable::new(Some(&hunks));
    let head = crate::review::thread::Mapping { right_is_head: true, interdiff: false };
    let rows_with = |composer: Option<Place>, commentable: Option<&Commentable>| {
        let commentable = commentable.map(|c| (c, head));
        let input = FileInput {
            index: 0,
            header: plain("m.rs", FileStatus::Modified).header(None, false),
            body: Body::Diff(Shown {
                rows: &diff.rows,
                old: SideText { text: &o, spans: None },
                new: SideText { text: &n, spans: None },
                moves: false,
                empty: None,
                note: None,
            }),
            threads: &threads,
            interdiff: false,
            right_is_head: true,
            aside_open: false,
            composer,
            commentable,
        };
        file_rows(&input)
    };
    // On the added line 3 (0-based 2), after the thread already there.
    let (rows, refs) = rows_with(Some(Place::Line { side: Side::Right, line: 2 }), Some(&commentable));
    let shown = show(&rows, &refs);
    let at = shown.iter().position(|r| r == "+3").unwrap();
    assert_eq!(&shown[at..at + 3], ["+3", "T T_on", "C"]);
    // On the removed line 3, after it.
    let (rows, refs) = rows_with(Some(Place::Line { side: Side::Left, line: 2 }), None);
    let shown = show(&rows, &refs);
    let at = shown.iter().position(|r| r == "-3").unwrap();
    assert_eq!(shown[at + 1], "C");
    // A file comment's composer sits under the header.
    let (rows, refs) = rows_with(Some(Place::File), None);
    assert_eq!(show(&rows, &refs)[1], "C");
    // Lines GitHub takes comments on show a `+`; without a mapping none do.
    let (rows, _) = rows_with(None, Some(&commentable));
    assert!(rows.iter().all(|r| !matches!(r, DiffRow::Line(l) if !l.commentable)));
    let (rows, _) = rows_with(None, None);
    assert!(rows.iter().all(|r| !matches!(r, DiffRow::Line(l) if l.commentable)));
}

#[test]
fn a_conflicted_rebase_notes_it_above_the_lines() {
    let file = plain("a.rs", FileStatus::Modified);
    let (old, new) = (Text::new("a\n"), Text::new("b\n"));
    let diff = FileDiff::new(&old, &new, &DiffOptions::default());
    let input = FileInput {
        index: 0,
        header: file.header(Some(diff.diff.stats()), false),
        body: Body::Diff(Shown {
            rows: &diff.rows,
            old: SideText { text: &old, spans: None },
            new: SideText { text: &new, spans: None },
            moves: true,
            empty: None,
            note: Some("The rebase conflicted here"),
        }),
        threads: &[],
        interdiff: true,
        right_is_head: true,
        aside_open: false,
        composer: None,
        commentable: None,
    };
    let (rows, refs) = file_rows(&input);
    assert_eq!(show(&rows, &refs), ["H a.rs", "N The rebase conflicted here", "-1", "+1"]);
}
