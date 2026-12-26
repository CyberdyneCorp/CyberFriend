//! From an event on the platform to an answer, with nothing faked in between.
//!
//! Every step was tested by itself when the process captured messages and could retrieve none of
//! them: windows were never formed, health was green, and no test spanned the joins. So these do.
//! What stands in for the outside is Discord's REST API on a local port, the guild, and the models:
//! embeddings are a function of the subject of a text, so a match is on meaning and not on words.
use std::{collections::HashMap, sync::Arc};

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::get,
};
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_adapters::discord::{client::Connection, model::Place};
use cyberfriend_core::ports::sources::ChatSource;
use cyberfriend_core::{
    app::{
        ingest::{EmbeddingWorker, MAX_BACKFILL_PAGES},
        reasoning::{
            ports::{RetrievalResult, RetrievalTool},
            retrieval::{CorpusRetrieval, discord_urls},
        },
    },
    domain::{identity::Viewer, search::SearchQuery},
    ports::store::Store,
    testing::ask_extractor::StubExtractor,
};
use cyberfriend_server::{
    composition::{AnswerStack, AskParts, Edges, build_answer_stack, build_ask_service},
    entrypoints::ingest::{
        Ingest, IngestEdges,
        loops::{WINDOW_BATCH, rebuild_pending_windows},
    },
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use super::support::{Embeddings, TestDatabase, TextVectors, assembled, unit};
use crate::{
    ingesting::{ingest_edges, posted},
    support::{
        Chat, GENERAL, GUILD, LEAD, LEADERSHIP, STAFF, ask, channel, edges_on, guild_payload,
        person, readers, settings,
    },
};

/// The id of a message said so many minutes after the first one. Discord writes the time of a message
/// in its id, and an imported one is dated by it.
const fn snowflake(minutes: i64, one_of_several: i64) -> i64 {
    const NOON: i64 = 350_913_600_000; // 2026-02-13T12:00:00Z, in milliseconds since 2015
    ((NOON + minutes * 60_000) << 22) + one_of_several
}

/// No significant word of a question is in the conversation that answers it.
const GENERAL_HISTORY: [(i64, i64, &str); 2] = [
    (
        snowflake(0, 0),
        LEAD,
        "the espresso machine in the kitchen stopped working this morning",
    ),
    (
        snowflake(1, 0),
        STAFF,
        "a technician is booked for thursday to repair it",
    ),
];
const LIVE: (i64, i64, &str) = (
    snowflake(2, 0),
    STAFF,
    "until then there is instant in the cupboard by the sink",
);
const LEADERSHIP_HISTORY: [(i64, i64, &str); 2] = [
    (
        snowflake(0, 1),
        LEAD,
        "we are moving the whole team into the riverside building in march",
    ),
    (
        snowflake(1, 1),
        LEAD,
        "the lease on the current floor ends on the last day of february",
    ),
];
const COFFEE: &str = "when will the broken coffee maker be fixed";
const RELOCATION: &str = "are we relocating to a different address soon";
/// Said only where the staff member cannot read.
const LEADERSHIP_WORDS: [&str; 4] = ["riverside", "february", "lease", "march"];

fn said_at(minutes: i64) -> DateTime<Utc> {
    super::support::moment("2026-02-13T12:00:00Z") + TimeDelta::minutes(minutes)
}

/// One axis for each thing people talk about here.
fn meaning(text: &str) -> anyhow::Result<Vec<f32>> {
    let text = text.to_lowercase();
    let is_about = |words: &[&str]| words.iter().any(|word| text.contains(word));
    Ok(if is_about(&["espresso", "coffee"]) {
        unit(0)
    } else if is_about(&["riverside", "relocating"]) {
        unit(1)
    } else {
        unit(2)
    })
}

fn embeddings() -> TextVectors {
    Arc::new(Embeddings(meaning))
}

// --- Discord ------------------------------------------------------------------------------------

type Histories = Arc<HashMap<i64, Vec<Value>>>;

fn written(place: i64, (id, author, content): (i64, i64, &str), minutes: i64) -> Value {
    json!({
        "id": id.to_string(), "channel_id": place.to_string(), "content": content, "timestamp": said_at(minutes),
        "author": {"id": author.to_string(), "username": format!("member-{author}")},
    })
}

/// A page of a channel, newest first. A second page is empty, which ends the import.
async fn history(
    State(histories): State<Histories>,
    Path(channel_id): Path<i64>,
    Query(asked): Query<HashMap<String, String>>,
) -> Json<Vec<Value>> {
    let page = histories.get(&channel_id).cloned().unwrap_or_default();
    Json(if asked.contains_key("before") {
        Vec::new()
    } else {
        page
    })
}

async fn discord() -> String {
    let newest_first = |place, said: [(i64, i64, &str); 2]| -> Vec<Value> {
        vec![written(place, said[1], 1), written(place, said[0], 0)]
    };
    let histories = HashMap::from([
        (GENERAL, newest_first(GENERAL, GENERAL_HISTORY)),
        (LEADERSHIP, newest_first(LEADERSHIP, LEADERSHIP_HISTORY)),
    ]);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/channels/{id}/messages", get(history))
        .with_state(Arc::new(histories));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}")
}

// --- the pipeline -------------------------------------------------------------------------------

struct Pipeline {
    db: TestDatabase,
    ingest: Ingest,
    retrieval: CorpusRetrieval,
    stack: AnswerStack,
    chat: Arc<Chat>,
    ingested: u64,
    windows: u64,
    embedded: usize,
}

/// One full pass: history and live messages, then windows, then vectors.
async fn pipeline() -> Pipeline {
    let db = TestDatabase::new().await;
    for id in [GENERAL, LEADERSHIP] {
        db.channel(id).await;
    }
    let edges = ingest_edges(db.pool(), Arc::new(StubExtractor::default()));
    let edges = IngestEdges {
        embeddings: embeddings(),
        discord: Connection {
            rest_url: discord().await,
            ..edges.discord.clone()
        },
        ..edges
    };
    let ingest = assembled(edges, &[]);
    ingest
        .client
        .cache()
        .apply("GUILD_CREATE", &guild_payload());

    let chat = Arc::new(Chat::default());
    let edges = Edges {
        chat: chat.clone(),
        embeddings: embeddings(),
        ..edges_on(db.pool())
    };
    let stack = build_answer_stack(&settings(&[]), true, &edges)
        .await
        .unwrap();
    let retrieval = CorpusRetrieval::new(stack.search.clone(), discord_urls(GUILD));
    let mut pipeline = Pipeline {
        db,
        ingest,
        retrieval,
        stack,
        chat,
        ingested: 0,
        windows: 0,
        embedded: 0,
    };
    for id in [GENERAL, LEADERSHIP] {
        let service = &pipeline.ingest.service;
        let imported = service
            .backfill_channel(&channel(id), MAX_BACKFILL_PAGES)
            .await;
        pipeline.ingested += imported.unwrap() as u64;
    }
    pipeline.ingested += pipeline.hear(LIVE).await;
    pipeline.windows = pipeline.build_windows().await;
    pipeline.embedded = pipeline.embed().await;
    pipeline
}

impl Pipeline {
    /// The gateway hands a message over, and the live loop stores it.
    async fn hear(&self, (id, author, content): (i64, i64, &str)) -> u64 {
        let raw = posted(id, author, content, Place::channel(GENERAL), said_at(2));
        self.ingest.handler.on_message(&raw);
        let mut captured = 0;
        let mut stream = self.ingest.source.stream();
        for _ in 0..self.ingest.source.pending() {
            let message = stream.next().await.unwrap();
            captured += u64::from(self.ingest.service.capture(&message).await.unwrap());
        }
        captured
    }

    async fn build_windows(&self) -> u64 {
        let (service, store) = (&self.ingest.service, &*self.ingest.store);
        let mut total = 0;
        loop {
            match rebuild_pending_windows(service, store, WINDOW_BATCH)
                .await
                .unwrap()
            {
                0 => return total,
                rebuilt => total += rebuilt,
            }
        }
    }

    async fn embed(&self) -> usize {
        let worker = EmbeddingWorker::new(self.ingest.store.clone(), embeddings());
        let mut total = 0;
        loop {
            match worker.run_once().await.unwrap() {
                0 => return total,
                done => total += done,
            }
        }
    }

    async fn retrieve(&self, viewer: &Viewer, text: &str) -> RetrievalResult {
        self.retrieval
            .retrieve(viewer, &SearchQuery::new(text))
            .await
            .unwrap()
    }

    /// What matches on words alone.
    async fn lexical(&self, viewer: &Viewer, text: &str) -> Vec<String> {
        let channels = viewer.visible_channels.iter();
        let ids: Vec<_> = channels
            .map(|channel| channel.platform_channel_id)
            .collect();
        let found = self.db.lexical(text, &ids, None, 50).await;
        found.into_iter().map(|window| window.text).collect()
    }

    async fn live_windows(&self) -> Vec<String> {
        let live =
            "SELECT text FROM conversation_window WHERE deleted_at IS NULL ORDER BY starts_at";
        self.db.values(live).await
    }

    async fn delete_live(&self) {
        self.ingest.handler.on_message_delete(LIVE.0).await.unwrap();
    }
}

/// Resolved from the guild, as the bot would, and not put together by hand.
async fn viewer_for(who: i64) -> Viewer {
    readers().acl.resolve_viewer(&person(who)).await.unwrap()
}

fn texts(found: &RetrievalResult) -> String {
    let shown = found
        .items
        .iter()
        .map(|item| format!("{} {}", item.text, item.citation().excerpt));
    shown.collect::<Vec<_>>().join(" ").to_lowercase()
}

/// The defect, stated as a query: messages without windows, or windows without vectors.
#[tokio::test]
async fn ingestion_leaves_every_message_windowed_and_every_window_embedded() {
    let pipeline = pipeline().await;
    assert_eq!(
        (pipeline.ingested, pipeline.windows, pipeline.embedded),
        (5, 2, 2)
    );
    let db = &pipeline.db;
    assert_eq!(db.count("message").await, 5);
    assert_eq!(
        db.count("conversation_window WHERE deleted_at IS NULL")
            .await,
        2
    );
    let unreachable = "conversation_window WHERE deleted_at IS NULL AND embedding IS NULL";
    assert_eq!(db.count(unreachable).await, 0);
    // The live message took another way, into the same window.
    let windows = pipeline.live_windows().await;
    let general = windows
        .iter()
        .find(|text| text.contains("espresso"))
        .unwrap();
    assert!(general.contains(LIVE.2), "{general}");
    let store = &pipeline.ingest.store;
    assert!(store.messages_without_window(10).await.unwrap().is_empty());
    assert!(
        store
            .windows_missing_embeddings(10)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_permitted_viewer_finds_the_conversation_by_paraphrase() {
    let pipeline = pipeline().await;
    let staff = viewer_for(STAFF).await;
    // No word in common, so what is found below was found by its vector.
    assert!(pipeline.lexical(&staff, COFFEE).await.is_empty());
    let found = pipeline.retrieve(&staff, COFFEE).await;
    let first = found.items.first().expect("nothing is retrievable");
    assert!(first.text.contains("espresso"), "{}", first.text);
    assert_eq!(first.channel, channel(GENERAL));
    let begins = format!("https://discord.com/channels/{GUILD}/{GENERAL}");
    assert!(first.url.starts_with(&begins), "{}", first.url);
}

/// It is there to be found: without this, finding nothing below would prove nothing.
#[tokio::test]
async fn a_privileged_viewer_reaches_the_restricted_channel_the_same_way() {
    let pipeline = pipeline().await;
    let found = pipeline.retrieve(&viewer_for(LEAD).await, RELOCATION).await;
    let is_it = |item: &cyberfriend_core::app::reasoning::evidence::Evidence| {
        item.channel == channel(LEADERSHIP) && item.text.contains("riverside")
    };
    assert!(found.items.iter().any(is_it), "{}", texts(&found));
}

/// Nothing, and no sign that anything was held back.
#[tokio::test]
async fn a_viewer_without_access_gets_no_content_no_excerpt_and_no_count() {
    let pipeline = pipeline().await;
    let staff = viewer_for(STAFF).await;
    assert_eq!(staff.visible_channels, [channel(GENERAL)].into());
    let found = pipeline.retrieve(&staff, RELOCATION).await;
    assert!(
        found
            .items
            .iter()
            .all(|item| item.channel == channel(GENERAL))
    );
    let shown = texts(&found);
    assert!(
        LEADERSHIP_WORDS.iter().all(|word| !shown.contains(word)),
        "{shown}"
    );
    assert!(!found.access_blocked);
}

/// In the exact words, where filtering after ranking would leak.
#[tokio::test]
async fn the_restricted_channels_own_words_still_return_nothing() {
    let pipeline = pipeline().await;
    let staff = viewer_for(STAFF).await;
    let query = "riverside building lease march";
    assert!(pipeline.lexical(&staff, query).await.is_empty());
    let shown = texts(&pipeline.retrieve(&staff, query).await);
    assert!(!shown.contains("riverside"), "{shown}");
}

/// The text of the message is in a window that was embedded whole. That is out of every read path at
/// once, and its neighbours come back without it.
#[tokio::test]
async fn deleting_a_message_withdraws_it_and_the_window_that_held_it() {
    let pipeline = pipeline().await;
    let staff = viewer_for(STAFF).await;
    assert!(
        !pipeline
            .lexical(&staff, "cupboard instant sink")
            .await
            .is_empty()
    );

    pipeline.delete_live().await;

    for words in ["cupboard instant sink", "espresso machine kitchen"] {
        assert!(pipeline.lexical(&staff, words).await.is_empty(), "{words}");
    }
    assert!(!texts(&pipeline.retrieve(&staff, COFFEE).await).contains("espresso"));

    assert_eq!(pipeline.build_windows().await, 1);
    pipeline.embed().await;
    let shown = texts(&pipeline.retrieve(&staff, COFFEE).await);
    assert!(
        shown.contains("espresso") && !shown.contains("cupboard"),
        "{shown}"
    );
}

/// Backfill and reconciliation read pages from before a deletion.
#[tokio::test]
async fn a_re_ingest_never_resurrects_a_tombstone() {
    let pipeline = pipeline().await;
    let staff = viewer_for(STAFF).await;
    pipeline.delete_live().await;
    pipeline.build_windows().await;

    assert_eq!(pipeline.hear(LIVE).await, 1);
    pipeline.build_windows().await;
    pipeline.embed().await;

    assert!(
        pipeline
            .lexical(&staff, "cupboard instant sink")
            .await
            .is_empty()
    );
    let windows = pipeline.live_windows().await;
    assert!(
        windows.iter().all(|text| !text.contains("cupboard")),
        "{windows:?}"
    );
    assert!(!texts(&pipeline.retrieve(&staff, COFFEE).await).contains("cupboard"));
}

/// The graph the bot is given, over this corpus. The scripted model answers from whatever it is
/// shown, so what it was shown is what is asserted.
#[tokio::test]
async fn the_composed_bot_answers_from_the_corpus_it_just_ingested() {
    let pipeline = pipeline().await;
    let clock = edges_on(pipeline.db.pool()).clock;
    let answers = pipeline.stack.answers.clone();
    let asks = build_ask_service(readers(), answers, AskParts::default(), clock);
    let answer = ask(&asks, STAFF, COFFEE, None).await;
    assert!(!answer.abstained, "{}", answer.text);
    let cited: Vec<_> = answer.citations.iter().map(|c| c.channel.clone()).collect();
    assert!(!cited.is_empty() && cited.iter().all(|place| *place == channel(GENERAL)));
    let shown = pipeline.chat.shown.get().join("\n");
    assert!(shown.contains("thursday"), "{shown}");
}

/// In a direct message, so that only the asker's own access bounds the answer.
#[tokio::test]
async fn the_answer_path_tells_a_restricted_asker_nothing() {
    let pipeline = pipeline().await;
    let clock = edges_on(pipeline.db.pool()).clock;
    let answers = pipeline.stack.answers.clone();
    let parts = AskParts {
        search: Some(pipeline.stack.search.clone()),
        ..AskParts::default()
    };
    let asks = build_ask_service(readers(), answers, parts, clock);
    let request = cyberfriend_core::app::ask::AskRequest {
        asker: person(STAFF),
        text: RELOCATION.into(),
        destination: None,
        location_id: STAFF,
    };
    let scoped = asks
        .ask(&request, Default::default())
        .await
        .unwrap()
        .scoped
        .unwrap();
    let cited = &scoped.answer.citations;
    assert!(
        cited
            .iter()
            .all(|citation| citation.channel == channel(GENERAL))
    );
    let excerpts: Vec<_> = cited.iter().map(|citation| &*citation.excerpt).collect();
    let told = format!("{} {}", scoped.answer.text, excerpts.join(" "));
    let model = pipeline.chat.shown.get().join("\n");
    for word in LEADERSHIP_WORDS {
        assert!(!told.to_lowercase().contains(word), "{told}");
        assert!(!model.contains(word), "{model}");
    }
    // Saying that a fuller answer exists would disclose as much.
    assert!(scoped.withheld_from_audience.is_empty());
    assert!(!scoped.should_notify_asker());
}
