//! What the composition root refuses, and what it builds.
//!
//! The deployment fails at startup and not on a request. And the graph the bot runs is the real
//! answer service over a corpus scoped to the viewer.
use std::sync::Arc;

use cyberfriend_core::{
    app::{
        ask::{AskOptions, AskRequest, AskService},
        clock::fixed_clock,
        reasoning::{
            capabilities::{ModelCapability, Stage},
            errors::RetrievalUnavailable,
            ports::RetrievalTool,
            retrieval::{CorpusRetrieval, discord_urls},
        },
    },
    domain::{identity::Viewer, search::SearchQuery},
};
use cyberfriend_server::{
    composition::{
        AskParts, Edges, answering_stages, build_alert_requests, build_answers, build_ask_service,
        build_chat_model, build_tracer, build_voice_questions, chain_tools_config,
        declared_capabilities, market_tools_config, outbound_http, verify_embedding_width,
        web_tools_config,
    },
    config::Settings,
};

use crate::support::{
    Chat, Corpus, Embeddings, GENERAL, GUILD, LEAD, LEADERSHIP, TRACED, channel, edges, hit,
    no_database, now, person, readers, settings,
};

fn chat_refusal(changes: &[(&str, &str)]) -> String {
    let http = outbound_http().unwrap();
    let refused = build_chat_model(&settings(changes), &http);
    refused.expect_err("the model was accepted").to_string()
}

/// "Unsupported model" would send an operator to the wrong place, so the message names the
/// capability.
#[test]
fn an_incapable_model_refuses_to_start_naming_what_is_missing() {
    let message = chat_refusal(&[("CHAT_MODEL", "some-self-hosted-build")]);
    for part in ["structured_output", "some-self-hosted-build", "synthesize"] {
        assert!(message.contains(part), "{part}: {message}");
    }
}

#[test]
fn a_deployment_may_declare_what_its_endpoint_provides() {
    let settings = settings(&[
        ("CHAT_MODEL", "some-self-hosted-build"),
        ("CHAT_MODEL_CAPABILITIES", "chat structured_output"),
    ]);
    let chat = build_chat_model(&settings, &outbound_http().unwrap()).unwrap();
    assert_eq!(chat.model(), "some-self-hosted-build");
    let declared = [ModelCapability::Chat, ModelCapability::StructuredOutput];
    assert_eq!(*chat.provides(), declared.into());
}

/// Declaring capabilities is not a way to skip the check.
#[test]
fn a_declaration_missing_a_needed_capability_still_refuses() {
    let message = chat_refusal(&[
        ("CHAT_MODEL", "gpt-4o"),
        ("CHAT_MODEL_CAPABILITIES", "chat"),
    ]);
    assert!(message.contains("structured_output"), "{message}");
}

#[test]
fn a_misspelled_capability_is_a_boot_failure_not_a_narrower_set() {
    let misspelled = settings(&[("CHAT_MODEL_CAPABILITIES", "chat structured-output")]);
    assert_eq!(
        declared_capabilities(&misspelled).unwrap_err().to_string(),
        "unknown model capability 'structured-output'; CHAT_MODEL_CAPABILITIES accepts chat, \
         structured_output, tool_calling"
    );
}

/// Routing decides per question, so a model that cannot plan would otherwise fail on the first
/// question that reaches the loop.
#[test]
fn the_planning_stage_is_validated_even_though_routing_is_lexical() {
    let stages = answering_stages();
    assert!(stages.contains(&Stage::Plan));
    assert!(stages.contains(&Stage::Synthesize));
}

/// The capability check costs nothing, so it comes before a pool is opened or an embedding call is
/// spent. The database URL here could not even be parsed.
#[test]
fn the_stack_refuses_the_model_before_it_reaches_the_network() {
    let refused = Edges::production(&settings(&[
        ("CHAT_MODEL", "some-self-hosted-build"),
        ("DATABASE_URL", "postgresql+asyncpg://h:not-a-port/d"),
    ]));
    let message = refused.err().unwrap().to_string();
    assert!(message.contains("structured_output"), "{message}");
}

#[tokio::test]
async fn an_embedding_model_of_the_wrong_width_refuses_to_start() {
    let narrow = Embeddings::of(768);
    let refused = verify_embedding_width(&*narrow, "text-embedding-3-small", 1536);
    assert_eq!(
        refused.await.unwrap_err().to_string(),
        "embedding model 'text-embedding-3-small' returns 768 dimensions, but the schema pins \
         1536; changing the model requires a reindex"
    );
}

#[tokio::test]
async fn an_endpoint_returning_no_vector_refuses_to_start() {
    let silent = Embeddings {
        width: 1536,
        vectors: 0,
    };
    let refused = verify_embedding_width(&silent, "e5", 1536).await;
    let message = refused.unwrap_err().to_string();
    assert!(message.contains("no vector"), "{message}");
}

#[tokio::test]
async fn the_configured_width_passes() {
    let fitting = Embeddings::of(1536);
    verify_embedding_width(&*fitting, "text-embedding-3-small", 1536)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_corpus_that_cannot_be_searched_is_a_failure_not_an_absence() {
    let broken = Corpus {
        fail: true,
        ..Corpus::default()
    };
    let retrieval = CorpusRetrieval::new(Arc::new(broken), discord_urls(GUILD));
    let viewer = Viewer {
        person: person(LEAD),
        visible_channels: [channel(GENERAL)].into(),
    };
    let failed = retrieval
        .retrieve(&viewer, &SearchQuery::new("anything"))
        .await;
    let RetrievalUnavailable { .. } = failed.unwrap_err();
}

// --- through the composed graph ------------------------------------------------------------------

fn compose(search: &Arc<Corpus>) -> (AskService, Arc<Chat>) {
    let chat = Arc::new(Chat::default());
    let retrieval = CorpusRetrieval::new(search.clone(), discord_urls(GUILD));
    let clock = fixed_clock(now());
    let answers = build_answers(Arc::new(retrieval), chat.clone(), None, clock.clone());
    let asks = build_ask_service(readers(), Arc::new(answers), AskParts::default(), clock);
    (asks, chat)
}

fn deploy_corpus() -> Arc<Corpus> {
    Corpus::holding([
        hit(1, GENERAL, "we rolled the deploy back at noon"),
        hit(2, LEADERSHIP, "the rollback was because of the incident"),
    ])
}

/// The lead asks, in `#general` or, for `None`, in a direct message.
fn about_the_deploy(destination: Option<i64>) -> AskRequest {
    AskRequest {
        asker: person(LEAD),
        text: "what happened with the deploy".to_owned(),
        destination: destination.map(channel),
        location_id: destination.unwrap_or(LEAD),
    }
}

/// Also what `the_composed_answer_service_is_the_reasoning_one` asks: the model was made to judge and
/// to write.
#[tokio::test]
async fn an_ask_through_the_composed_graph_is_grounded() {
    let search = Corpus::holding([hit(1, GENERAL, "we rolled the deploy back at noon")]);
    let (asks, chat) = compose(&search);

    let outcome = asks
        .ask(&about_the_deploy(Some(GENERAL)), AskOptions::default())
        .await
        .unwrap();

    let answer = outcome.scoped.unwrap().answer;
    assert!(!answer.abstained);
    assert_eq!(answer.text, "The deploy was rolled back at noon.");
    let [citation] = &answer.citations[..] else {
        panic!("{:?}", answer.citations)
    };
    assert_eq!(citation.channel, channel(GENERAL));
    let url = format!("https://discord.com/channels/{GUILD}/{GENERAL}/10");
    assert_eq!(citation.url, url);
    let schemas = chat.schemas.get();
    assert!(
        schemas.contains(&"evidence_verdict".to_owned()),
        "{schemas:?}"
    );
    assert!(
        schemas.contains(&"grounded_answer".to_owned()),
        "{schemas:?}"
    );
}

/// The lead may read `#leadership`; the room they asked in may not. The restricted window must never
/// be retrieved: dropped at delivery, the prose would already have been written from it.
#[tokio::test]
async fn retrieval_is_scoped_to_the_audience_not_to_the_asker() {
    let search = deploy_corpus();
    let (asks, _) = compose(&search);

    let outcome = asks
        .ask(&about_the_deploy(Some(GENERAL)), AskOptions::default())
        .await
        .unwrap();

    let viewers = search.viewers.get();
    assert!(!viewers.is_empty(), "retrieval never ran");
    for viewer in viewers {
        assert_eq!(viewer.visible_channels, [channel(GENERAL)].into());
    }
    let scoped = outcome.scoped.unwrap();
    assert_eq!(scoped.answer.source_channels(), [channel(GENERAL)].into());
    assert!(!scoped.should_notify_asker());
}

#[tokio::test]
async fn the_same_question_in_a_direct_message_keeps_the_askers_access() {
    let search = deploy_corpus();
    let (asks, _) = compose(&search);

    let outcome = asks
        .ask(&about_the_deploy(None), AskOptions::default())
        .await
        .unwrap();

    let both = [channel(GENERAL), channel(LEADERSHIP)].into();
    assert_eq!(outcome.scoped.unwrap().answer.source_channels(), both);
}

/// `nan` and `inf` are numbers to the settings and pass "positive". A `Duration` made of one panics,
/// and one of a million million years does as soon as it is multiplied.
#[tokio::test]
async fn a_time_that_is_no_length_of_time_stops_the_boot_by_name() {
    type Build = fn(&Settings) -> anyhow::Result<()>;
    let builds: [(&str, Build); 7] = [
        ("WEB_TIMEOUT_SECONDS", |s| web_tools_config(s).map(drop)),
        ("MARKET_TIMEOUT_SECONDS", |s| {
            market_tools_config(s, &fixed_clock(now())).map(drop)
        }),
        ("WALLET_TIMEOUT_SECONDS", |s| {
            chain_tools_config(s, &fixed_clock(now())).map(drop)
        }),
        ("POSITIONS_TIMEOUT_SECONDS", |s| {
            chain_tools_config(s, &fixed_clock(now())).map(drop)
        }),
        ("TRACING_TIMEOUT_SECONDS", |s| {
            Ok(build_tracer(s, &no_database(), &outbound_http()?).map(drop)?)
        }),
        ("ALERT_SWEEP_SECONDS", |s| {
            let (pool, http) = (no_database(), outbound_http()?);
            build_alert_requests(s, &pool, &http, &fixed_clock(now())).map(drop)
        }),
        ("MEDIA_TIMEOUT_SECONDS", |s| {
            let Edges {
                pool,
                http,
                voice_fetcher,
                clock,
                ..
            } = edges();
            build_voice_questions(s, &pool, &http, voice_fetcher, clock).map(drop)
        }),
    ];
    for (setting, build) in builds {
        for value in ["nan", "inf", "1e18"] {
            let mut changes = TRACED.to_vec();
            changes.extend([
                ("ALERTS_ENABLED", "true"),
                ("INFURA_KEY", "k"),
                ("VOICE_QUESTIONS_ENABLED", "true"),
                ("MEDIA_API_KEY", "k"),
                (setting, value),
            ]);
            let refused = build(&settings(&changes)).unwrap_err().to_string();
            assert_eq!(refused, format!("{setting} is out of range"), "{value}");
        }
    }
}
