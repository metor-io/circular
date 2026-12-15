//! Whose turn a pull request is (D190): Gerrit's attention set, derived for one user from what
//! a head carries (requests, latest reviews, [`PullHead::said`] and [`PullHead::pushed_at`]),
//! with nothing stored. The For me inbox's sections are its cases.
//!
//! A reviewer's turn starts with a request, or again when the author pushes or writes after
//! the reviewer's last word. An author's turn starts when a person other than them writes
//! after their last push or word. An approval alone hands nothing back: it is a verdict, not a
//! question.

use chrono::{DateTime, Utc};

use super::{PullHead, ReviewState, Reviewer};
use crate::ids::UserId;
use crate::live::CheckState;

/// Where an open pull request stands for one user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Turn {
    /// Theirs to review.
    Review {
        /// When it became their turn, for oldest-first order.
        since: DateTime<Utc>,
        why: ReviewWhy,
    },
    /// Theirs as author: reviewers wrote since their last push or word.
    Returned {
        /// The earliest answer, for oldest-first order.
        since: DateTime<Utc>,
        /// Who answered, earliest first.
        by: Vec<Answer>,
    },
    /// Theirs, approved, with checks not failing.
    Ready,
    /// Someone else's turn: theirs, waiting on reviewers, or one they reviewed, waiting on its
    /// author.
    Waiting,
    /// Their draft.
    Draft,
    /// Not theirs to act on: someone else's they never reviewed, or not open.
    Uninvolved,
}

/// Why it is a reviewer's turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewWhy {
    /// A pending review request.
    Requested,
    /// They reviewed before, and since then the author pushed (`commits`), wrote
    /// (`replied`) or both.
    Again { commits: bool, replied: bool },
}

/// A reviewer who wrote on an author's pull request since the author's last push or word.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub user: UserId,
    /// Whether their standing review requests changes and came since.
    pub changes: bool,
}

impl Turn {
    /// Whose turn `pull` is, for `me`. `human` says whether a user is a person: bots' and AI
    /// reviewers' comments never hand a pull request back to its author.
    pub fn of(pull: &PullHead, me: &UserId, human: impl Fn(&UserId) -> bool) -> Self {
        if !pull.is_open() {
            return Self::Uninvolved;
        }
        let mine = pull.author.as_ref() == Some(me);
        if mine {
            return if pull.draft { Self::Draft } else { authored(pull, me, &human) };
        }
        let request = pull
            .requests
            .iter()
            .find(|r| matches!(&r.reviewer, Reviewer::User(u) if u == me));
        if let Some(r) = request.filter(|_| !pull.draft) {
            let since = r.requested_at.unwrap_or(pull.github_created_at);
            return Self::Review { since, why: ReviewWhy::Requested };
        }
        let Some(review) = pull.latest_reviews.iter().find(|r| &r.author == me) else {
            return Self::Uninvolved;
        };
        if pull.draft || review.state == ReviewState::Approved {
            return Self::Waiting;
        }
        let spoke = last_word(pull, me).unwrap_or(review.submitted_at);
        // A review on another commit means new commits, unless the reviewer wrote after the
        // push and so has seen them.
        let commits = review.commit.as_ref().is_some_and(|c| *c != pull.head.oid)
            && pull.pushed_at.is_none_or(|at| at > spoke);
        let replied = pull
            .author
            .as_ref()
            .and_then(|a| last_word(pull, a))
            .filter(|at| *at > spoke);
        let pushed = commits.then(|| pull.pushed_at.unwrap_or(spoke));
        match pushed.into_iter().chain(replied).min() {
            Some(since) => Self::Review {
                since,
                why: ReviewWhy::Again { commits, replied: replied.is_some() },
            },
            None => Self::Waiting,
        }
    }

    /// When it became the user's turn, for a review or a returned pull request.
    pub fn since(&self) -> Option<DateTime<Utc>> {
        match self {
            Self::Review { since, .. } | Self::Returned { since, .. } => Some(*since),
            _ => None,
        }
    }
}

/// The author's side: returned, ready or waiting.
fn authored(pull: &PullHead, me: &UserId, human: &impl Fn(&UserId) -> bool) -> Turn {
    let spoke = last_word(pull, me).max(pull.pushed_at);
    let mut answers: Vec<(DateTime<Utc>, Answer)> = Vec::new();
    let people = pull.said.iter().map(|s| &s.user).chain(pull.latest_reviews.iter().map(|r| &r.author));
    for user in people {
        if user == me || !human(user) || answers.iter().any(|(_, a)| &a.user == user) {
            continue;
        }
        let Some(at) = last_word(pull, user).filter(|at| spoke.is_none_or(|s| *at > s)) else {
            continue;
        };
        let review = pull.latest_reviews.iter().find(|r| &r.author == user);
        if review.is_some_and(|r| r.state == ReviewState::Approved && r.submitted_at >= at) {
            continue;
        }
        let changes = review.is_some_and(|r| {
            r.state == ReviewState::ChangesRequested && spoke.is_none_or(|s| r.submitted_at > s)
        });
        answers.push((at, Answer { user: user.clone(), changes }));
    }
    answers.sort_by(|a, b| (a.0, &a.1.user).cmp(&(b.0, &b.1.user)));
    if let Some((since, _)) = answers.first() {
        return Turn::Returned { since: *since, by: answers.into_iter().map(|(_, a)| a).collect() };
    }
    let failing = pull.checks.is_some_and(|c| c.state == CheckState::Failing);
    if approved(pull) && !failing { Turn::Ready } else { Turn::Waiting }
}

/// Whether `pull` is approved: GitHub's decision where the branch requires reviews, else an
/// approval with no standing change request.
fn approved(pull: &PullHead) -> bool {
    match pull.review_decision {
        Some(d) => d == super::ReviewDecision::Approved,
        None => {
            let has = |s: ReviewState| pull.latest_reviews.iter().any(|r| r.state == s);
            has(ReviewState::Approved) && !has(ReviewState::ChangesRequested)
        }
    }
}

/// When `user` last wrote on `pull`: their latest comment or review.
fn last_word(pull: &PullHead, user: &UserId) -> Option<DateTime<Utc>> {
    let said = pull.said.iter().filter(|s| &s.user == user).map(|s| s.at);
    let reviewed = pull.latest_reviews.iter().filter(|r| &r.author == user).map(|r| r.submitted_at);
    said.chain(reviewed).max()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pull::{ReviewDecision, ReviewRequest, ReviewSummary, Said};

    fn t(h: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_790_000_000 + h * 3600, 0).unwrap()
    }

    fn user(s: &str) -> UserId {
        UserId::from(s.to_owned())
    }

    fn head(author: &str) -> PullHead {
        serde_json::from_value(serde_json::json!({
            "repo": "R_1", "number": 1, "title": "Pull", "state": "open", "draft": false,
            "author": author,
            "base": {"name": "main", "oid": "b"},
            "head": {"name": "topic", "oid": "c1"},
            "changed_files": 1, "additions": 1, "deletions": 0, "mergeable": "mergeable",
            "comment_count": 0,
            "github_created_at": t(0), "github_updated_at": t(0),
        }))
        .unwrap()
    }

    fn reviewed(p: &mut PullHead, who: &str, state: ReviewState, at: i64) {
        p.latest_reviews.retain(|r| r.author != user(who));
        p.latest_reviews.push(ReviewSummary {
            review: format!("PRR_{who}_{at}").into(),
            author: user(who),
            state,
            commit: Some(p.head.oid.clone()),
            submitted_at: t(at),
        });
        p.requests.retain(|r| r.reviewer != Reviewer::User(user(who)));
        say(p, who, at);
    }

    fn say(p: &mut PullHead, who: &str, at: i64) {
        p.said.retain(|s| s.user != user(who));
        p.said.push(Said { user: user(who), at: t(at) });
    }

    fn push(p: &mut PullHead, oid: &str, at: i64) {
        p.head.oid = oid.into();
        p.pushed_at = Some(t(at));
    }

    fn turn(p: &PullHead, me: &str) -> Turn {
        Turn::of(p, &user(me), |u| u.as_str() != "ci-bot")
    }

    /// Requested, reviewed, pushed, reviewed with changes, pushed again: the turn passes back
    /// and forth.
    #[test]
    fn turns_follow_the_conversation() {
        let mut p = head("ana");
        push(&mut p, "c1", 0);
        p.requests.push(ReviewRequest { reviewer: Reviewer::User(user("bo")), requested_at: Some(t(1)), by: None });
        assert_eq!(turn(&p, "bo"), Turn::Review { since: t(1), why: ReviewWhy::Requested });
        assert_eq!(turn(&p, "ana"), Turn::Waiting);
        assert_eq!(turn(&p, "cy"), Turn::Uninvolved);

        // Bo comments: Ana's turn, Bo waits.
        reviewed(&mut p, "bo", ReviewState::Commented, 2);
        assert_eq!(turn(&p, "bo"), Turn::Waiting);
        let back = Turn::Returned { since: t(2), by: vec![Answer { user: user("bo"), changes: false }] };
        assert_eq!(turn(&p, "ana"), back);

        // Ana pushes: Bo's turn again, for new commits.
        push(&mut p, "c2", 3);
        assert_eq!(turn(&p, "ana"), Turn::Waiting);
        let again = |commits, replied, since| Turn::Review { since: t(since), why: ReviewWhy::Again { commits, replied } };
        assert_eq!(turn(&p, "bo"), again(true, false, 3));

        // Bo asks for changes: back to Ana, as a change request.
        reviewed(&mut p, "bo", ReviewState::ChangesRequested, 4);
        assert_eq!(turn(&p, "bo"), Turn::Waiting);
        let changes = Turn::Returned { since: t(4), by: vec![Answer { user: user("bo"), changes: true }] };
        assert_eq!(turn(&p, "ana"), changes);

        // Ana replies without pushing: Bo's turn, for the reply.
        say(&mut p, "ana", 5);
        assert_eq!(turn(&p, "ana"), Turn::Waiting);
        assert_eq!(turn(&p, "bo"), again(false, true, 5));

        // Ana pushes too: both reasons, from the earlier.
        push(&mut p, "c3", 6);
        assert_eq!(turn(&p, "bo"), again(true, true, 5));

        // Bo approves: ready, and nobody's turn to review.
        reviewed(&mut p, "bo", ReviewState::Approved, 7);
        assert_eq!(turn(&p, "ana"), Turn::Ready);
        assert_eq!(turn(&p, "bo"), Turn::Waiting);
        // A later push doesn't call an approver back; a re-request does.
        push(&mut p, "c4", 8);
        assert_eq!(turn(&p, "bo"), Turn::Waiting);
        p.requests.push(ReviewRequest { reviewer: Reviewer::User(user("bo")), requested_at: Some(t(9)), by: None });
        assert_eq!(turn(&p, "bo"), Turn::Review { since: t(9), why: ReviewWhy::Requested });
    }

    #[test]
    fn authors_see_answers_but_not_bots_or_approvals() {
        let mut p = head("ana");
        push(&mut p, "c1", 0);
        // A bot's comment hands nothing back.
        say(&mut p, "ci-bot", 1);
        assert_eq!(turn(&p, "ana"), Turn::Waiting);
        // An approval with nothing after it is ready, unless checks fail or GitHub disagrees.
        reviewed(&mut p, "bo", ReviewState::Approved, 2);
        assert_eq!(turn(&p, "ana"), Turn::Ready);
        p.checks = Some(crate::pull::CheckSummary { state: CheckState::Failing, total: 1, failing: 1, pending: 0, required_failing: 0 });
        assert_eq!(turn(&p, "ana"), Turn::Waiting);
        p.checks = None;
        p.review_decision = Some(ReviewDecision::ReviewRequired);
        assert_eq!(turn(&p, "ana"), Turn::Waiting);
        p.review_decision = Some(ReviewDecision::Approved);
        assert_eq!(turn(&p, "ana"), Turn::Ready);
        // The approver commenting later is an answer; a second reviewer's too, in order.
        say(&mut p, "cy", 3);
        say(&mut p, "bo", 4);
        let by = vec![Answer { user: user("cy"), changes: false }, Answer { user: user("bo"), changes: false }];
        assert_eq!(turn(&p, "ana"), Turn::Returned { since: t(3), by });
        // Drafts are their own case, and nobody reviews a draft.
        p.draft = true;
        assert_eq!(turn(&p, "ana"), Turn::Draft);
        p.requests.push(ReviewRequest { reviewer: Reviewer::User(user("dee")), requested_at: None, by: None });
        assert_eq!(turn(&p, "dee"), Turn::Uninvolved);
        assert_eq!(turn(&p, "cy"), Turn::Uninvolved);
        p.draft = false;
        assert_eq!(turn(&p, "dee"), Turn::Review { since: t(0), why: ReviewWhy::Requested });
        p.state = crate::pull::PullState::Merged;
        assert_eq!(turn(&p, "ana"), Turn::Uninvolved);
    }
}
