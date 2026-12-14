//! Applying suggestions in a batch (plan 17 §6.3): which suggestions in the shown threads can
//! join it, which the batch's own picks rule out, and a preview of what applying would commit,
//! computed here with [`Suggestion::apply`] before anything is sent.

use std::collections::BTreeMap;

use circular_types::ThreadId;
use circular_types::diff::{DiffOptions, LineDiff, Side, Suggestion, SuggestionThread, Text};
use circular_types::pull::ThreadSubject;

use super::thread::Card;

/// A comment holding a suggestion, as the batch sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    /// The review comment's id.
    pub comment: String,
    pub thread: ThreadId,
    pub path: String,
    /// The first and last lines it replaces, 1-based, on the head.
    pub start: u32,
    pub line: u32,
    pub side: Side,
    pub outdated: bool,
    pub body: String,
}

/// Why a suggestion can't join the batch, said beside its box (plan 17 §6.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The thread's lines changed since it was written.
    Outdated,
    /// It is on the old side, which a commit can't change.
    LeftSide,
    /// A comment on the file names no lines to replace.
    File,
    /// The comment holds several suggestions; which to apply is unclear.
    Several,
    /// Another suggestion in the batch changes some of the same lines.
    Overlaps,
    /// Another comment of the thread is in the batch: one per thread.
    SameThread,
    /// A draft, which GitHub can't apply until the review is submitted.
    Draft,
}

impl Refusal {
    pub fn label(self) -> &'static str {
        match self {
            Self::Outdated => "Outdated",
            Self::LeftSide => "On the old side",
            Self::File => "On the file, not lines",
            Self::Several => "Holds several suggestions",
            Self::Overlaps => "Overlaps one in the batch",
            Self::SameThread => "Its thread has one in the batch",
            Self::Draft => "A draft: submit the review first",
        }
    }
}

/// Every comment of `cards` that holds a suggestion, in the cards' order, each with what
/// rules it out on its own.
pub fn offers(cards: &[(ThreadId, Card)]) -> Vec<(Offer, Option<Refusal>)> {
    let mut out = Vec::new();
    for (id, card) in cards {
        for c in &card.comments {
            let n = Suggestion::parse(&c.body).len();
            if n == 0 {
                continue;
            }
            let (side, start, line, refusal) = match &card.thread.subject {
                ThreadSubject::File => (Side::Right, 0, 0, Some(Refusal::File)),
                ThreadSubject::Line { side, line, start } => {
                    let first = start.filter(|s| s.side == *side).map_or(*line, |s| s.line);
                    (*side, first, *line, (*side == Side::Left).then_some(Refusal::LeftSide))
                }
            };
            let refusal = refusal
                .or((n > 1).then_some(Refusal::Several))
                .or(card.thread.outdated.then_some(Refusal::Outdated))
                .or((card.draft || c.pending).then_some(Refusal::Draft));
            let offer = Offer {
                comment: c.id.clone(),
                thread: id.clone(),
                path: card.path.clone(),
                start,
                line,
                side,
                outdated: card.thread.outdated,
                body: c.body.clone(),
            };
            out.push((offer, refusal));
        }
    }
    out
}

/// What each offer's box shows given the batch `selected` (comment ids, in the order picked):
/// checked, or why it can't be checked now. A picked one stays pickable to unpick it.
pub fn marks(offers: &[(Offer, Option<Refusal>)], selected: &[String]) -> BTreeMap<String, (bool, Option<Refusal>)> {
    let picked: Vec<&Offer> = selected.iter().filter_map(|s| offers.iter().find(|(o, _)| o.comment == *s).map(|(o, _)| o)).collect();
    offers
        .iter()
        .map(|(o, refusal)| {
            let checked = selected.contains(&o.comment);
            let refusal = match (checked, refusal) {
                (true, _) => None,
                (false, Some(r)) => Some(*r),
                (false, None) => picked.iter().find_map(|p| {
                    if p.thread == o.thread {
                        Some(Refusal::SameThread)
                    } else if p.path == o.path && p.start <= o.line && o.start <= p.line {
                        Some(Refusal::Overlaps)
                    } else {
                        None
                    }
                }),
            };
            (o.comment.clone(), (checked, refusal))
        })
        .collect()
}

/// Picks or unpicks `comment`. Returns whether the batch changed: a refused one isn't taken.
pub fn toggle(offers: &[(Offer, Option<Refusal>)], selected: &mut Vec<String>, comment: &str) -> bool {
    if let Some(at) = selected.iter().position(|s| s == comment) {
        selected.remove(at);
        return true;
    }
    match marks(offers, selected).get(comment) {
        Some((false, None)) => {
            selected.push(comment.to_owned());
            true
        }
        _ => false,
    }
}

/// One file of the preview: how many suggestions it takes, and the lines added and removed,
/// or why it can't be applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilePreview {
    pub path: String,
    pub suggestions: usize,
    /// `None` while the head's text isn't read yet.
    pub result: Option<Result<(usize, usize), String>>,
}

/// What applying `selected` would change, file by file, from the head's text `head(path)`.
pub fn preview<'a>(offers: &[(Offer, Option<Refusal>)], selected: &[String], head: impl Fn(&str) -> Option<&'a str>) -> Vec<FilePreview> {
    let mut by_path: BTreeMap<&str, Vec<&Offer>> = BTreeMap::new();
    for s in selected {
        if let Some((o, _)) = offers.iter().find(|(o, _)| o.comment == *s) {
            by_path.entry(o.path.as_str()).or_default().push(o);
        }
    }
    by_path
        .into_iter()
        .map(|(path, picked)| {
            let result = head(path).map(|text| {
                let threads: Vec<SuggestionThread> = picked
                    .iter()
                    .map(|o| SuggestionThread { start: o.start, line: o.line, side: o.side, outdated: o.outdated, body: &o.body })
                    .collect();
                Suggestion::apply(text, &threads).map_err(|e| e.to_string()).map(|new| {
                    LineDiff::new(&Text::new(text), &Text::new(&new), &DiffOptions::default()).stats()
                })
            });
            FilePreview { path: path.to_owned(), suggestions: picked.len(), result }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use circular_types::pull::{LineRef, ReviewThread, ReviewerKind};
    use circular_types::PullId;

    use super::*;
    use crate::review::thread::CardComment;

    fn card(id: &str, path: &str, subject: ThreadSubject, outdated: bool, bodies: &[&str]) -> (ThreadId, Card) {
        let thread = ReviewThread {
            pull: PullId::from("p".to_owned()),
            path: path.into(),
            subject: subject.clone(),
            original: subject,
            original_commit: None,
            outdated,
            resolved: false,
            resolved_by: None,
            comments: Vec::new(),
        };
        let comments = bodies
            .iter()
            .enumerate()
            .map(|(i, b)| CardComment {
                id: format!("{id}-{i}"),
                author: None,
                body: (*b).to_owned(),
                at: None,
                pending: false,
                sending: false,
                edited: false,
                kind: ReviewerKind::Human,
                minimized: None,
            })
            .collect();
        (ThreadId::from(id.to_owned()), Card { path: path.into(), thread, draft: false, comments })
    }

    fn lines(start: u32, line: u32) -> ThreadSubject {
        ThreadSubject::Line { side: Side::Right, line, start: (start != line).then_some(LineRef { side: Side::Right, line: start }) }
    }

    const FIX: &str = "```suggestion\nlet b = 2;\n```";

    #[test]
    fn outdated_and_overlapping_suggestions_are_refused() {
        let cards = vec![
            card("t1", "a.rs", lines(1, 2), false, &[FIX, "No fence here", FIX]),
            card("t2", "a.rs", lines(2, 3), false, &[FIX]),
            card("t3", "a.rs", lines(5, 5), true, &[FIX]),
            card("t4", "b.rs", ThreadSubject::File, false, &[FIX]),
            card("t5", "b.rs", lines(1, 1), false, &[&format!("{FIX}\n{FIX}")]),
        ];
        let offers = offers(&cards);
        let ids: Vec<&str> = offers.iter().map(|(o, _)| o.comment.as_str()).collect();
        assert_eq!(ids, ["t1-0", "t1-2", "t2-0", "t3-0", "t4-0", "t5-0"]);
        let refusals: Vec<Option<Refusal>> = offers.iter().map(|(_, r)| *r).collect();
        assert_eq!(refusals, [None, None, None, Some(Refusal::Outdated), Some(Refusal::File), Some(Refusal::Several)]);

        let mut selected = Vec::new();
        assert!(toggle(&offers, &mut selected, "t1-0"));
        let m = marks(&offers, &selected);
        assert_eq!(m["t1-0"], (true, None));
        assert_eq!(m["t1-2"], (false, Some(Refusal::SameThread)));
        assert_eq!(m["t2-0"], (false, Some(Refusal::Overlaps)));
        // A refused one isn't taken; unpicking frees the others.
        assert!(!toggle(&offers, &mut selected, "t2-0"));
        assert!(!toggle(&offers, &mut selected, "t3-0"));
        assert!(toggle(&offers, &mut selected, "t1-0"));
        assert!(toggle(&offers, &mut selected, "t2-0"));
        assert_eq!(selected, ["t2-0"]);
    }

    #[test]
    fn the_preview_applies_the_batch_to_the_head() {
        let cards = vec![card("t1", "a.rs", lines(2, 2), false, &[FIX]), card("t2", "b.rs", lines(9, 9), false, &[FIX])];
        let offers = offers(&cards);
        let selected = vec!["t1-0".to_owned(), "t2-0".to_owned()];
        let preview = preview(&offers, &selected, |p| match p {
            "a.rs" => Some("let a = 1;\nlet b = 1;\n"),
            "b.rs" => Some("short\n"),
            _ => None,
        });
        assert_eq!(preview.len(), 2);
        assert_eq!(preview[0].result, Some(Ok((1, 1))));
        assert!(matches!(&preview[1].result, Some(Err(e)) if e.contains("outside")));
        let unread = super::preview(&offers, &selected[..1], |_| None);
        assert_eq!(unread[0].result, None);
    }
}
