//! Extraction on ingest: what gets recorded, once, and what never gets asked.
use std::{collections::BTreeSet, sync::Arc};

use cyberfriend_core::{
    app::asks::{
        candidates::CandidateFilter,
        extraction::{ExtractionReport, ExtractionService},
        model::{
            Addressee, AddresseeKind, AskKind, AskPolicy, ExtractedAsk, ObligationRequest, ask_key,
        },
        ports::AskStore,
        resolution::StaticDirectory,
    },
    domain::{identity::PersonRef, messages::Message},
    ports::store::ExtractionContext,
    testing::{
        ask_extractor::StubExtractor,
        ask_store::FakeAskStore,
        builders::{alice, bob, bot, extracted, mentioning, message, open_channel, reply, viewer},
    },
};

struct Pipeline {
    store: Arc<FakeAskStore>,
    bots: BTreeSet<PersonRef>,
}

impl Pipeline {
    fn new() -> Self {
        Self {
            store: Arc::default(),
            bots: BTreeSet::new(),
        }
    }

    async fn extract(
        &self,
        extractor: impl Into<Arc<StubExtractor>>,
        messages: &[Message],
    ) -> ExtractionReport {
        let directory = StaticDirectory::new([("alice", alice()), ("bob", bob())]);
        let candidates = CandidateFilter {
            bots: self.bots.clone(),
            ..CandidateFilter::default()
        };
        ExtractionService::new(extractor.into(), self.store.clone(), Arc::new(directory))
            .with_candidates(candidates)
            .extract_window(messages, &ExtractionContext::default())
            .await
            .unwrap()
    }
}

fn to_bob(content: &str) -> Message {
    mentioning(10, alice(), content, [bob()])
}

#[tokio::test]
async fn an_ask_is_recorded_against_its_source_message() {
    let pipeline = Pipeline::new();
    let source = to_bob("@bob can you review the migration?");
    let report = pipeline
        .extract(
            StubExtractor::asks([extracted()]),
            std::slice::from_ref(&source),
        )
        .await;

    assert_eq!((report.candidates, report.recorded), (1, 1));
    let recorded = &pipeline.store.all()[0];
    assert_eq!(recorded.source_message_id, 10);
    assert_eq!(recorded.requester, alice());
    assert_eq!(recorded.addressee, Addressee::Person(bob()));
    assert_eq!(recorded.kind, AskKind::Request);
    assert_eq!(recorded.asked_at, source.created_at);
}

#[tokio::test]
async fn the_three_kinds_are_recorded_distinctly() {
    let pipeline = Pipeline::new();
    let asks = AskKind::ALL.map(|kind| ExtractedAsk {
        kind,
        ..extracted()
    });
    let source = to_bob("@bob can you review?");
    pipeline.extract(StubExtractor::asks(asks), &[source]).await;
    let kinds: BTreeSet<_> = pipeline.store.all().iter().map(|ask| ask.kind).collect();
    assert_eq!(kinds, AskKind::ALL.into());
}

#[tokio::test]
async fn a_commitment_is_recorded_against_the_speaker() {
    let pipeline = Pipeline::new();
    let promise = ExtractedAsk {
        kind: AskKind::Commitment,
        ..extracted()
    };
    let source = message(10, alice(), "i'll push the fix tonight");
    pipeline
        .extract(StubExtractor::asks([promise]), &[source])
        .await;
    let recorded = &pipeline.store.all()[0];
    assert_eq!(recorded.addressee, Addressee::Person(alice()));
}

/// Windows are rebuilt as conversation arrives; re-extraction is normal.
#[tokio::test]
async fn reprocessing_the_same_message_does_not_duplicate() {
    let pipeline = Pipeline::new();
    let source = [to_bob("@bob can you review?")];
    let extractor = Arc::new(StubExtractor::asks([extracted()]));
    pipeline.extract(extractor.clone(), &source).await;
    pipeline.extract(extractor, &source).await;

    let keys: Vec<_> = pipeline.store.all().into_iter().map(|a| a.key).collect();
    let expected = ask_key(10, AskKind::Request, &Addressee::Person(bob()));
    assert_eq!(keys, [expected]);
}

#[tokio::test]
async fn two_identical_extractions_in_one_message_collapse() {
    let pipeline = Pipeline::new();
    let again = ExtractedAsk {
        text: "review it again".into(),
        ..extracted()
    };
    let source = to_bob("@bob can you review?");
    pipeline
        .extract(StubExtractor::asks([extracted(), again]), &[source])
        .await;
    let recorded = pipeline.store.all();
    assert_eq!(recorded.len(), 1);
    // The later one of the two is kept.
    assert_eq!(recorded[0].text, "review it again");
}

#[tokio::test]
async fn an_ask_no_longer_extracted_is_withdrawn() {
    let pipeline = Pipeline::new();
    let source = [to_bob("@bob can you review?")];
    let finds = StubExtractor::asks([extracted()]);
    pipeline.extract(finds, &source).await;
    assert_eq!(pipeline.store.all().len(), 1);

    pipeline.extract(StubExtractor::default(), &source).await;
    assert_eq!(pipeline.store.all(), []);
}

/// Storing it is how the threshold is tuned; presenting it is the harm.
#[tokio::test]
async fn a_sub_threshold_ask_is_recorded_but_never_presented() {
    let pipeline = Pipeline::new();
    let weak = ExtractedAsk {
        confidence: 0.2,
        ..extracted()
    };
    let source = to_bob("@bob maybe you could look at this?");
    let report = pipeline
        .extract(StubExtractor::asks([weak]), &[source])
        .await;
    assert_eq!(report.below_threshold, 1);
    assert_eq!(pipeline.store.all().len(), 1);

    let request = ObligationRequest {
        min_confidence: AskPolicy::default().min_confidence,
        ..ObligationRequest::default()
    };
    let bob = viewer(bob(), [open_channel()]);
    let presented = pipeline.store.obligations(&bob, &request).await.unwrap();
    assert_eq!(presented, []);
}

#[tokio::test]
async fn confidence_is_carried_onto_the_record() {
    let pipeline = Pipeline::new();
    let unsure = ExtractedAsk {
        confidence: 0.42,
        ..extracted()
    };
    let source = to_bob("@bob can you look?");
    pipeline
        .extract(StubExtractor::asks([unsure]), &[source])
        .await;
    assert_eq!(pipeline.store.all()[0].confidence, 0.42);
}

#[tokio::test]
async fn bot_messages_never_reach_the_extractor() {
    let pipeline = Pipeline {
        bots: [bot()].into(),
        ..Pipeline::new()
    };
    let extractor = Arc::new(StubExtractor::asks([extracted()]));
    let source = mentioning(10, bot(), "@bob can you confirm?", [bob()]);
    pipeline.extract(extractor.clone(), &[source]).await;
    assert_eq!(extractor.calls.get(), []);
    assert_eq!(pipeline.store.all(), []);
}

#[tokio::test]
async fn a_failing_endpoint_does_not_stop_ingestion() {
    let pipeline = Pipeline::new();
    let source = to_bob("@bob can you review?");
    let report = pipeline.extract(StubExtractor::failing(), &[source]).await;
    assert_eq!((report.failed, report.recorded), (1, 0));
}

#[tokio::test]
async fn an_unattributed_ask_is_recorded_and_counted_as_such() {
    let pipeline = Pipeline::new();
    let names_a_stranger = ExtractedAsk {
        addressee_hint: Some("nadia".into()),
        ..extracted()
    };
    let window = [
        message(9, bob(), "the new cluster has no terraform"),
        reply(10, alice(), "can nadia take a look at the terraform?", 9),
    ];
    let report = pipeline
        .extract(StubExtractor::asks([names_a_stranger]), &window)
        .await;
    assert_eq!(report.unattributed, 1);
    let recorded = &pipeline.store.all()[0];
    assert_eq!(recorded.addressee.kind(), AddresseeKind::Unattributed);
}
