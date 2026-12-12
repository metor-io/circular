use proptest::prelude::*;

use super::*;

fn r(s: &str) -> IssueRef {
    IssueRef::parse(s).unwrap()
}

fn pred(issue: &str, kind: LinkKind, lag_days: i32) -> Predecessor {
    Predecessor {
        issue: r(issue),
        kind,
        lag_days,
    }
}

fn sample() -> Meta {
    Meta {
        predecessors: vec![
            pred("metor-io/ci#42", LinkKind::Ss, 2),
            pred("metor-io/metor#7", LinkKind::Fs, -1),
        ],
    }
}

const SAMPLE_BLOCK: &str = "<!-- circular
version = 1

[[predecessors]]
issue = \"metor-io/ci#42\"
kind = \"ss\"
lag_days = 2

[[predecessors]]
issue = \"metor-io/metor#7\"
kind = \"fs\"
lag_days = -1
-->
";

fn split(body: &str) -> (String, MetaState) {
    MetaState::split(body, None)
}

fn invalid_error(state: &MetaState) -> &MetaError {
    match state {
        MetaState::Invalid { error, .. } => error,
        other => panic!("expected invalid, got {other:?}"),
    }
}

fn block(toml: &str) -> String {
    format!("<!-- circular\n{toml}-->\n")
}

// --- encoding ----------------------------------------------------------------------------------

#[test]
fn encodes_canonically() {
    let body = MetaState::Valid(sample()).join("Prose.").unwrap();
    assert_eq!(body, format!("Prose.\n\n{SAMPLE_BLOCK}"));
}

#[test]
fn encoding_is_deterministic() {
    let a = MetaState::Valid(sample()).join("x").unwrap();
    let b = MetaState::Valid(sample()).join("x").unwrap();
    assert_eq!(a, b);
}

#[test]
fn empty_meta_writes_no_block() {
    assert_eq!(MetaState::Absent.join("Prose.").unwrap(), "Prose.");
    assert_eq!(
        MetaState::Valid(Meta::default()).join("Prose.").unwrap(),
        "Prose."
    );
}

#[test]
fn removing_the_last_predecessor_removes_the_block() {
    let body = format!(
        "Prose.\n\n{}",
        block("version = 1\n[[predecessors]]\nissue = \"o/r#1\"\nkind = \"ss\"\n")
    );
    let (prose, state) = split(&body);
    let MetaState::Valid(mut meta) = state else {
        panic!()
    };
    meta.predecessors.clear();
    assert_eq!(MetaState::Valid(meta).join(&prose).unwrap(), "Prose.");
}

#[test]
fn block_alone_when_prose_is_empty() {
    let body = MetaState::Valid(sample()).join("").unwrap();
    assert_eq!(body, SAMPLE_BLOCK);
    assert_eq!(split(&body), (String::new(), MetaState::Valid(sample())));
}

#[test]
fn join_refuses_prose_holding_a_block_start() {
    let err = MetaState::Absent.join("a\n<!-- circular\nb").unwrap_err();
    assert!(matches!(err, MetaError::MultipleBlocks { .. }));
}

#[test]
fn join_validates() {
    let meta = Meta {
        predecessors: vec![pred("o/r#1", LinkKind::Fs, 0)],
    };
    assert!(matches!(
        MetaState::Valid(meta).join("x"),
        Err(MetaError::FsWithoutLag { .. })
    ));
}

// --- decoding ----------------------------------------------------------------------------------

#[test]
fn block_at_end() {
    let (prose, state) = split(&format!("Hello\n\nworld\n\n{SAMPLE_BLOCK}"));
    assert_eq!(prose, "Hello\n\nworld");
    assert_eq!(state, MetaState::Valid(sample()));
}

#[test]
fn block_at_start_and_middle_keep_surrounding_prose() {
    let (prose, state) = split(&format!("{SAMPLE_BLOCK}rest"));
    assert_eq!(
        (prose.as_str(), &state),
        ("rest", &MetaState::Valid(sample()))
    );
    let (prose, state) = split(&format!("a\n\n{SAMPLE_BLOCK}\nb\n"));
    assert_eq!(prose, "a\n\n\nb\n");
    assert_eq!(state, MetaState::Valid(sample()));
}

#[test]
fn hand_written_separator_and_trailing_whitespace() {
    let (prose, state) = split(&format!("text\n{SAMPLE_BLOCK}\n  \n"));
    assert_eq!(prose, "text");
    assert_eq!(state, MetaState::Valid(sample()));
}

#[test]
fn crlf_bodies() {
    let crlf = SAMPLE_BLOCK.replace('\n', "\r\n");
    let (prose, state) = split(&format!("line one\r\nline two\r\n\r\n{crlf}"));
    assert_eq!(prose, "line one\r\nline two");
    assert_eq!(state, MetaState::Valid(sample()));
}

#[test]
fn markers_tolerate_trailing_whitespace() {
    let body = "x\n\n<!-- circular  \nversion = 1\n-->\t\n";
    assert_eq!(split(body), ("x".into(), MetaState::Valid(Meta::default())));
}

#[test]
fn look_alikes_are_prose() {
    for body in [
        "see <!-- circular inline -->",
        " <!-- circular\nversion = 1\n-->\n",
        "<!-- circular-thing\n-->\n",
        "<!--circular\n-->\n",
    ] {
        assert_eq!(
            split(body),
            (body.to_owned(), MetaState::Absent),
            "{body:?}"
        );
    }
}

#[test]
fn two_blocks_are_invalid_and_kept() {
    let body = format!("a\n\n{SAMPLE_BLOCK}b\n\n{SAMPLE_BLOCK}");
    let (prose, state) = split(&body);
    assert_eq!(prose, "a\n\nb");
    assert_eq!(
        invalid_error(&state),
        &MetaError::MultipleBlocks { count: 2 }
    );
    let MetaState::Invalid { raw, .. } = &state else {
        unreachable!()
    };
    assert_eq!(raw, &format!("{SAMPLE_BLOCK}{SAMPLE_BLOCK}"));
}

#[test]
fn unterminated_block_runs_to_the_end() {
    let body = "a\n\n<!-- circular\nversion = 1\nmore";
    let (prose, state) = split(body);
    assert_eq!(prose, "a");
    assert_eq!(invalid_error(&state), &MetaError::UnterminatedBlock);
    let MetaState::Invalid { raw, .. } = &state else {
        unreachable!()
    };
    assert_eq!(raw, "<!-- circular\nversion = 1\nmore");
}

#[test]
fn terminator_inside_toml_is_invalid() {
    let body = block("version = 1\n[[predecessors]]\nissue = \"o/r-->#1\"\nkind = \"ss\"\n");
    assert_eq!(
        invalid_error(&split(&body).1),
        &MetaError::TerminatorInBlock
    );
}

#[test]
fn syntax_errors() {
    for toml in [
        "version = \n",
        "version = 1\npredecessors = 3\n",
        "version = \"1\"\n",
    ] {
        let state = split(&block(toml)).1;
        assert!(
            matches!(invalid_error(&state), MetaError::TomlSyntax { .. }),
            "{toml:?}: {state:?}"
        );
    }
}

#[test]
fn version_rules() {
    assert_eq!(
        invalid_error(&split(&block("")).1),
        &MetaError::VersionMissing
    );
    let body = block("version = 2\nnew_key = true\n");
    let (_, state) = split(&body);
    assert_eq!(
        state,
        MetaState::Unsupported {
            raw: body.clone(),
            version: 2
        }
    );
    assert_eq!(
        state.error(),
        Some(MetaError::VersionUnsupported { version: 2 })
    );
}

#[test]
fn unknown_keys() {
    let state = split(&block("version = 1\ncolor = \"red\"\n")).1;
    assert_eq!(
        invalid_error(&state),
        &MetaError::UnknownKey {
            path: "color".into()
        }
    );
    let toml = "version = 1\n[[predecessors]]\nissue = \"o/r#1\"\nkind = \"ss\"\nnote = \"x\"\n";
    assert_eq!(
        invalid_error(&split(&block(toml)).1),
        &MetaError::UnknownKey {
            path: "predecessors[0].note".into()
        }
    );
}

#[test]
fn bad_issue_ref_and_kind() {
    let toml = "version = 1\n[[predecessors]]\nissue = \"ci#1\"\nkind = \"ss\"\n";
    assert_eq!(
        invalid_error(&split(&block(toml)).1),
        &MetaError::BadIssueRef {
            value: "ci#1".into()
        }
    );
    let toml = "version = 1\n[[predecessors]]\nissue = \"o/r#1\"\nkind = \"xx\"\n";
    assert!(matches!(
        invalid_error(&split(&block(toml)).1),
        MetaError::TomlSyntax { .. }
    ));
}

#[test]
fn lag_defaults_to_zero_and_may_be_negative() {
    let toml = "version = 1\n[[predecessors]]\nissue = \"o/r#1\"\nkind = \"ff\"\n[[predecessors]]\nissue = \"o/r#2\"\nkind = \"ss\"\nlag_days = -3\n";
    let MetaState::Valid(m) = split(&block(toml)).1 else {
        panic!()
    };
    assert_eq!(
        m.predecessors,
        [
            pred("o/r#1", LinkKind::Ff, 0),
            pred("o/r#2", LinkKind::Ss, -3)
        ]
    );
}

#[test]
fn fs_without_lag_is_invalid() {
    let toml = "version = 1\n[[predecessors]]\nissue = \"o/r#1\"\nkind = \"fs\"\n";
    assert_eq!(
        invalid_error(&split(&block(toml)).1),
        &MetaError::FsWithoutLag { issue: r("o/r#1") }
    );
}

#[test]
fn duplicates_compare_without_case() {
    let toml = "version = 1\n[[predecessors]]\nissue = \"o/r#1\"\nkind = \"ss\"\n[[predecessors]]\nissue = \"O/R#1\"\nkind = \"ss\"\n";
    assert!(matches!(
        invalid_error(&split(&block(toml)).1),
        MetaError::DuplicatePredecessor { .. }
    ));
    // The same issue with another kind is fine.
    let toml = "version = 1\n[[predecessors]]\nissue = \"o/r#1\"\nkind = \"ss\"\n[[predecessors]]\nissue = \"o/r#1\"\nkind = \"ff\"\n";
    assert!(matches!(split(&block(toml)).1, MetaState::Valid(_)));
}

#[test]
fn self_link_needs_own_ref() {
    let toml = "version = 1\n[[predecessors]]\nissue = \"o/r#1\"\nkind = \"ss\"\n";
    let body = block(toml);
    assert!(matches!(split(&body).1, MetaState::Valid(_)));
    let (_, state) = MetaState::split(&body, Some(&r("O/r#1")));
    assert_eq!(
        invalid_error(&state),
        &MetaError::SelfPredecessor { issue: r("o/r#1") }
    );
}

#[test]
fn invalid_blocks_are_put_back_byte_for_byte() {
    let broken = "<!-- circular\nversion = = 1\n-->\n";
    let (prose, state) = split(&format!("Prose.\n\n{broken}"));
    assert_eq!(state.meta(), None);
    let edited = format!("{prose} Edited.");
    assert_eq!(
        state.join(&edited).unwrap(),
        format!("Prose. Edited.\n\n{broken}")
    );
}

#[test]
fn wire_shape() {
    let v = serde_json::to_value(MetaState::Valid(sample())).unwrap();
    assert_eq!(
        v,
        serde_json::json!({"state": "valid", "predecessors": [
            {"issue": "metor-io/ci#42", "kind": "ss", "lag_days": 2},
            {"issue": "metor-io/metor#7", "kind": "fs", "lag_days": -1},
        ]})
    );
    let invalid = MetaState::Invalid {
        raw: "r".into(),
        error: MetaError::UnknownKey { path: "x".into() },
    };
    let v = serde_json::to_value(&invalid).unwrap();
    assert_eq!(
        v,
        serde_json::json!({"state": "invalid", "raw": "r", "error": {"reason": "unknown_key", "path": "x"}})
    );
    assert_eq!(serde_json::from_value::<MetaState>(v).unwrap(), invalid);
    assert_eq!(
        serde_json::to_value(MetaState::Absent).unwrap(),
        serde_json::json!({"state": "absent"})
    );
}

// --- properties --------------------------------------------------------------------------------

fn issue_ref() -> impl Strategy<Value = IssueRef> {
    (
        "[A-Za-z0-9][A-Za-z0-9-]{0,10}",
        "[A-Za-z0-9_][A-Za-z0-9._-]{0,10}",
        1u64..100_000,
    )
        .prop_map(|(owner, repo, number)| IssueRef {
            owner,
            repo,
            number,
        })
}

fn kind() -> impl Strategy<Value = LinkKind> {
    prop_oneof![
        Just(LinkKind::Fs),
        Just(LinkKind::Ss),
        Just(LinkKind::Ff),
        Just(LinkKind::Sf)
    ]
}

/// Valid, non-empty metadata: no duplicates, no FS link without lag.
fn meta() -> impl Strategy<Value = Meta> {
    prop::collection::vec((issue_ref(), kind(), -30i32..30), 1..6).prop_map(|raw| {
        let mut predecessors: Vec<Predecessor> = Vec::new();
        for (issue, kind, lag) in raw {
            let lag_days = if kind == LinkKind::Fs && lag == 0 {
                1
            } else {
                lag
            };
            let dup = predecessors
                .iter()
                .any(|p| p.kind == kind && p.issue.same_issue(&issue));
            if !dup {
                predecessors.push(Predecessor {
                    issue,
                    kind,
                    lag_days,
                });
            }
        }
        Meta { predecessors }
    })
}

/// Arbitrary prose, biased toward the characters the codec cares about, without a line that
/// would open a block.
fn prose() -> impl Strategy<Value = String> {
    let piece = prop_oneof![
        Just("\n".to_owned()),
        Just("\r\n".to_owned()),
        Just("\r".to_owned()),
        Just(" ".to_owned()),
        Just("-->".to_owned()),
        Just("<!-- circular".to_owned()),
        Just("<!-- note -->".to_owned()),
        Just("```toml\nversion = 1\n```".to_owned()),
        "[a-z]{1,8}",
        any::<char>().prop_map(String::from),
    ];
    prop::collection::vec(piece, 0..30)
        .prop_map(|v| v.concat())
        .prop_filter("no block-start line", |p| !p.lines().any(is_block_start))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(10_000))]

    #[test]
    fn split_inverts_join(p in prose(), m in meta()) {
        let body = MetaState::Valid(m.clone()).join(&p).unwrap();
        prop_assert_eq!(MetaState::split(&body, None), (p, MetaState::Valid(m)));
    }

    #[test]
    fn absent_meta_leaves_prose_alone(p in prose()) {
        let body = MetaState::Absent.join(&p).unwrap();
        prop_assert_eq!(&body, &p);
        prop_assert_eq!(MetaState::split(&body, None), (p, MetaState::Absent));
    }

    #[test]
    fn invalid_blocks_survive_a_round_trip(p in prose(), junk in "[a-z =\"\\[\\]]{0,40}") {
        let raw = format!("<!-- circular\nversion = 1\n{junk}\n-->\n");
        let (_, state) = MetaState::split(&raw, None);
        prop_assume!(!matches!(state, MetaState::Valid(_)));
        let body = state.join(&p).unwrap();
        let (prose, again) = MetaState::split(&body, None);
        prop_assert_eq!(prose, p);
        prop_assert_eq!(again, state);
    }
}
