//! Checks on the golden set itself, which cost nothing.
//!
//! A set whose judgements can no longer be met still produces numbers, and they still look like
//! measurements.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use crate::{
    database::{DIMENSIONS, Embeddings, unit},
    golden_sweep::sweep,
    goldens::{Goldens, Leg},
};

/// An expected message the asker cannot read scores an unavoidable zero. A forbidden one they cannot
/// read turns a breach into a dip in relevance.
#[test]
fn the_question_set_is_internally_consistent() {
    let set = Goldens::load();
    let mut seen = BTreeSet::new();
    for question in &set.questions {
        let id = &question.id;
        assert!(seen.insert(id), "duplicate question id {id}");
        let readable = &set.member(question.asked_by).reads;
        for message in question.expected.union(&question.forbidden) {
            let channel = set.channel_of(*message);
            let channel = channel.unwrap_or_else(|| panic!("{id} names unseeded {message}"));
            assert!(
                readable.contains(&channel),
                "{id}: its asker may not read {message}"
            );
        }
        assert!(
            question.expected.is_disjoint(&question.forbidden),
            "{id} contradicts itself"
        );
        let is_answerable = question.judgement().answerable();
        assert!(
            question.leg != Leg::Vector || is_answerable,
            "{id} expects nothing"
        );
    }
}

/// A claim about coverage decays by deletion: dropping the last lexical question must fail here.
#[test]
fn the_set_still_covers_every_kind_of_question_it_claims_to() {
    let set = Goldens::load();
    let count = |wanted: fn(&crate::goldens::Question) -> bool| {
        set.questions
            .iter()
            .filter(|question| wanted(question))
            .count()
    };
    assert!(count(|_| true) >= 20);
    assert!(count(|question| question.leg == Leg::Vector) >= 5);
    assert!(count(|question| question.leg == Leg::Lexical) >= 3);
    assert!(count(|question| question.expected.is_empty()) >= 3);
    assert!(count(|question| !question.forbidden.is_empty()) >= 4);

    // The same words, with a different right answer because somebody else asks.
    let mut askers: BTreeMap<&str, BTreeSet<i64>> = BTreeMap::new();
    for question in &set.questions {
        askers
            .entry(&question.text)
            .or_default()
            .insert(question.asked_by);
    }
    assert!(askers.values().any(|who| who.len() > 1));
}

#[test]
fn the_corpus_spans_channels_with_different_memberships() {
    let set = Goldens::load();
    let channels: BTreeSet<_> = set.conversations.iter().map(|held| held.channel).collect();
    assert_eq!(channels, set.indexed);
    let readable: BTreeSet<_> = set.viewers.iter().map(|member| &member.reads).collect();
    assert_eq!(
        readable.len(),
        set.viewers.len(),
        "two viewers read the same channels"
    );
}

/// A duplicate would make a judgement mean whichever row won the upsert.
#[test]
fn every_seeded_message_id_is_unique() {
    let set = Goldens::load();
    let mut seen = BTreeSet::new();
    for said in set.conversations.iter().flat_map(|held| &held.messages) {
        assert!(seen.insert(said.id), "{} is there twice", said.id);
    }
}

/// If they disagree, the set scores against permissions the bot does not apply.
#[tokio::test]
async fn the_resolved_viewers_are_the_ones_the_corpus_declares() {
    let set = Goldens::load();
    let resolved = set.resolve_viewers().await;
    assert_eq!(resolved.len(), set.viewers.len());
    for (viewer, member) in resolved.iter().zip(&set.viewers) {
        let channels = viewer.visible_channels.iter();
        let reads: BTreeSet<_> = channels
            .map(|channel| channel.platform_channel_id)
            .collect();
        assert_eq!(reads, member.reads, "{}", member.name);
    }
}

/// What the measurement rests on and needs no real model for: the corpus goes in whole, nobody is
/// shown what they may not read, and the lexical half finds what the questions say it does.
#[tokio::test]
async fn the_sweep_runs_whole_without_a_model() {
    let by_length = Embeddings(|text: &str| Ok(unit(text.len() % DIMENSIONS)));
    let sweep = sweep(Arc::new(by_length), "none").await;
    assert_eq!(
        (sweep.messages, sweep.windows, sweep.embedded),
        (167, 52, 52)
    );
    assert_eq!(sweep.set.conversations.len(), sweep.windows);
    assert_eq!(sweep.report.scores.len(), sweep.set.questions.len());
    let breaches: Vec<_> = sweep
        .report
        .breaches
        .iter()
        .map(|breach| breach.line())
        .collect();
    assert!(breaches.is_empty(), "{breaches:#?}");
    for outcome in &sweep.legs {
        match outcome.declared {
            Leg::Lexical => assert!(outcome.lexical_found, "{}", outcome.question_id),
            Leg::Vector => assert!(!outcome.lexical_found, "{}", outcome.question_id),
            Leg::Either => {}
        }
    }
}
