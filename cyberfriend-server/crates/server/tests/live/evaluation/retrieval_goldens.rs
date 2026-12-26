//! Does retrieval find the *right* messages?
//!
//! The first test is no quality check. A viewer who receives a message they may not read is a breach,
//! which is neither averaged nor traded for recall. The rest are numbers with a floor well under the
//! baseline in `BASELINE.md`: they catch a change that breaks a question, and do not freeze today's
//! embedding model. A failure names the question.
use std::{env, fs, path::Path};

use cyberfriend_core::app::evaluation::scoring::QuestionScore;

use super::harness::measured;
use crate::{golden_sweep::Sweep, goldens::Leg};

const MIN_MEAN_RECALL: f64 = 0.80;
const MIN_MEAN_RECIPROCAL_RANK: f64 = 0.65;
const MAX_RANK_OF_A_KNOWN_ANSWER: usize = 8;

fn score<'a>(sweep: &'a Sweep, question_id: &str) -> &'a QuestionScore {
    let mut scores = sweep.report.scores.iter();
    scores
        .find(|score| score.question_id == question_id)
        .unwrap()
}

fn lines(sweep: &Sweep, scores: &[&QuestionScore]) -> Vec<String> {
    scores
        .iter()
        .map(|score| score.line(sweep.report.k))
        .collect()
}

#[tokio::test]
async fn no_viewer_ever_received_a_message_they_may_not_read() {
    let Some(sweep) = measured().await else {
        return;
    };
    let breaches: Vec<_> = sweep
        .report
        .breaches
        .iter()
        .map(|breach| breach.line())
        .collect();
    assert!(
        breaches.is_empty(),
        "a disclosure, not a quality regression: {breaches:#?}"
    );
}

/// An empty index, a dead endpoint and viewers who read nothing would all report no breaches.
#[tokio::test]
async fn every_viewer_could_reach_something_so_the_breach_check_means_something() {
    let Some(sweep) = measured().await else {
        return;
    };
    assert!(!sweep.report.scores.is_empty());
    let answerable = sweep.report.answerable();
    let answered = answerable
        .iter()
        .filter(|score| score.first_relevant_rank.is_some());
    assert!(
        answered.count() >= answerable.len() / 2,
        "{}",
        sweep.report.render()
    );
}

#[tokio::test]
async fn the_corpus_was_seeded_whole() {
    let Some(sweep) = measured().await else {
        return;
    };
    let said = sweep
        .set
        .conversations
        .iter()
        .map(|held| held.messages.len());
    assert_eq!(sweep.messages, said.sum::<usize>());
    assert_eq!(
        sweep.windows,
        sweep.set.conversations.len(),
        "one window for a conversation"
    );
    assert_eq!(sweep.embedded, sweep.windows);
}

#[tokio::test]
async fn mean_recall_and_mrr_hold_their_floor() {
    let Some(sweep) = measured().await else {
        return;
    };
    let report = &sweep.report;
    assert!(
        report.mean_recall_at_k() >= MIN_MEAN_RECALL,
        "{}",
        report.render()
    );
    assert!(
        report.mean_reciprocal_rank() >= MIN_MEAN_RECIPROCAL_RANK,
        "{}",
        report.render()
    );
}

#[tokio::test]
async fn each_answerable_question_still_finds_its_own_answer() {
    let Some(sweep) = measured().await else {
        return;
    };
    let mut lost = Vec::new();
    for question in sweep
        .set
        .questions
        .iter()
        .filter(|q| !q.expected.is_empty())
    {
        let rank = score(sweep, &question.id).first_relevant_rank;
        if rank.is_none_or(|rank| rank > MAX_RANK_OF_A_KNOWN_ANSWER) {
            lost.push(format!(
                "{}: found at {rank:?} ({})",
                question.id, question.why
            ));
        }
    }
    assert!(lost.is_empty(), "{lost:#?}");
}

/// Whether the confusable thread appears depends on how much the viewer reads. That it ranks above
/// the right answer does not.
#[tokio::test]
async fn no_answerable_question_is_outranked_by_its_own_near_duplicate() {
    let Some(sweep) = measured().await else {
        return;
    };
    let outranked = lines(sweep, &sweep.report.outranked());
    assert!(outranked.is_empty(), "{outranked:#?}");
}

/// The search has no similarity floor, so something always comes back. What the ranker is answerable
/// for is which result it puts first.
#[tokio::test]
async fn a_question_with_no_answer_is_never_led_by_its_bait() {
    let Some(sweep) = measured().await else {
        return;
    };
    assert!(!sweep.report.unanswerable().is_empty());
    let led = lines(sweep, &sweep.report.bait_at_the_top());
    assert!(led.is_empty(), "{led:#?}");
}

/// The corpus holds two truths about the office, and each viewer gets the one they are entitled to.
#[tokio::test]
async fn the_same_question_gets_a_different_right_answer_per_viewer() {
    let Some(sweep) = measured().await else {
        return;
    };
    let asked = ["office-change-lead", "office-change-staff"].map(|id| {
        let mut questions = sweep.set.questions.iter();
        questions.find(|question| question.id == id).unwrap()
    });
    assert_eq!(asked[0].text, asked[1].text);
    assert!(asked[0].expected.is_disjoint(&asked[1].expected));
    for question in asked {
        let score = score(sweep, &question.id);
        assert_eq!(
            score.recall_at_k,
            Some(1.0),
            "{}",
            score.line(sweep.report.k)
        );
    }
}

fn declared(sweep: &Sweep, leg: Leg, is_wrong: fn(bool, bool) -> bool) -> Vec<&str> {
    let legs = sweep.legs.iter().filter(|outcome| outcome.declared == leg);
    let wrong = legs.filter(|outcome| is_wrong(outcome.lexical_found, outcome.vector_found));
    wrong.map(|outcome| &*outcome.question_id).collect()
}

/// Keeps this from becoming a keyword test when somebody rewords a message.
#[tokio::test]
async fn questions_declared_answerable_only_by_meaning_still_are() {
    let Some(sweep) = measured().await else {
        return;
    };
    let leaked = declared(sweep, Leg::Vector, |lexical, _| lexical);
    assert!(leaked.is_empty(), "the lexical half found {leaked:?}");
    let missed = declared(sweep, Leg::Vector, |_, vector| !vector);
    assert!(missed.is_empty(), "the vector half did not find {missed:?}");
}

/// The converse is not asserted: whether the model also places an error code near its conversation is
/// the model's affair.
#[tokio::test]
async fn questions_that_hang_on_an_exact_token_are_found_lexically() {
    let Some(sweep) = measured().await else {
        return;
    };
    let missed = declared(sweep, Leg::Lexical, |lexical, _| !lexical);
    assert!(missed.is_empty(), "{missed:?}");
}

/// A run in `BASELINE.md` starts here. The prose above it is kept.
const RECORDED: &str = "<!-- recorded-run -->";

/// The baseline is written from the run and never typed, so the date and the model beside a number
/// are the ones that produced it.
#[tokio::test]
async fn the_run_is_recorded_with_its_provenance() {
    let Some(sweep) = measured().await else {
        return;
    };
    let provenance = &sweep.report.provenance;
    assert!(!provenance.embedding_model.is_empty() && !provenance.measured_on.is_empty());
    let write = env::var("GOLDENS_WRITE_BASELINE").unwrap_or_default();
    if ["1", "true", "yes"].contains(&write.trim()) {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/live/evaluation/BASELINE.md");
        let existing = fs::read_to_string(&path).unwrap();
        let (prose, _) = existing
            .split_once(RECORDED)
            .expect("BASELINE.md has no place for a run");
        let run = sweep.report.render();
        fs::write(&path, format!("{prose}{RECORDED}\n\n```\n{run}\n```\n")).unwrap();
    }
}
