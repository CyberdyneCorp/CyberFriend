//! Catch-up over a real database: the period and the channel are SQL, not a filter.
//!
//! A window outside the period does not come back, nor does one in another channel the viewer may
//! read once the summary narrows to one, and a viewer without access to the channel gets nothing.
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    app::{
        catchup::{CatchUpService, catch_up_request},
        clock::fixed_clock,
        reasoning::{
            evidence::Evidence,
            ports::{Grounded, PromptContext, RetrievalTool, Synthesizer},
            retrieval::{CorpusRetrieval, discord_urls},
        },
    },
    domain::{audience::Audience, identity::PersonRef, search::SearchQuery},
    ports::answers::Question,
};
use cyberfriend_postgres::{postgres::HybridSearch, sql};

use super::support::{DIMENSIONS, Embeddings, TestDatabase, moment, viewer};

const GENERAL: i64 = 100;
const LEADERSHIP: i64 = 300;

const TODAY: &str = "we shipped the pricing page this afternoon";
const YESTERDAY: &str = "the pricing page review is still open";
const OLD: &str = "pricing was first discussed a month ago";
const PRIVATE: &str = "pricing for the reorg is confidential";

fn asker() -> PersonRef {
    PersonRef::new("discord", 7)
}

fn now() -> DateTime<Utc> {
    moment("2026-09-17T14:30:00Z")
}

/// Any stable mapping does: nothing here asserts a ranking, only which rows are eligible.
fn vector(text: &str) -> Vec<f32> {
    let bytes = text.bytes().cycle().take(DIMENSIONS);
    bytes.map(|byte| f32::from(byte) / 255.0).collect()
}

/// Cites every window it is handed, so the assertions are about retrieval.
struct CitesEverything;

#[async_trait]
impl Synthesizer for CitesEverything {
    async fn synthesize(
        &self,
        _question: &str,
        evidence: &[Evidence],
        _context: &PromptContext,
    ) -> anyhow::Result<Grounded> {
        let texts: Vec<_> = evidence.iter().map(|item| item.text.as_str()).collect();
        Ok(Grounded::new(
            format!("summary of: {}", texts.join("; ")),
            evidence.iter().map(|item| item.window_id).collect(),
        ))
    }
}

/// Two channels, four windows, three ages.
async fn seeded() -> TestDatabase {
    let db = TestDatabase::new().await;
    for (channel, text, age) in [
        (GENERAL, TODAY, TimeDelta::hours(2)),
        (GENERAL, YESTERDAY, TimeDelta::hours(27)),
        (GENERAL, OLD, TimeDelta::days(30)),
        (LEADERSHIP, PRIVATE, TimeDelta::hours(1)),
    ] {
        db.channel(channel).await;
        sqlx::query(
            "INSERT INTO conversation_window \
             (channel_id, text, starts_at, ends_at, search_tsv, embedding) \
             VALUES ($1, $2, $3, $3, to_tsvector('english', $2), CAST($4 AS vector))",
        )
        .bind(channel)
        .bind(text)
        .bind(now() - age)
        .bind(sql::vector_literal(&vector(text)))
        .execute(&*db)
        .await
        .unwrap();
    }
    db
}

fn retrieval(db: &TestDatabase) -> CorpusRetrieval {
    let embeddings = Embeddings(|text: &str| Ok(vector(text)));
    let search = HybridSearch::new(db.pool(), Arc::new(embeddings));
    CorpusRetrieval::new(Arc::new(search), discord_urls(1))
}

/// What somebody who reads these channels is told.
async fn summarise(db: &TestDatabase, asked: &str, visible: &[i64]) -> String {
    let service = CatchUpService::new(Arc::new(retrieval(db)), Arc::new(CitesEverything))
        .with_clock(fixed_clock(now()));
    let request = catch_up_request(asked).unwrap();
    let who = viewer(&asker(), visible);
    let audience = Audience::private(asker(), who.visible_channels.clone());
    let question = Question::new(asked, who, audience);
    let outcome = service.summarise(&question, &request, None).await;
    outcome.unwrap().answer.text
}

#[tokio::test]
async fn the_period_is_applied_by_the_store() {
    let db = seeded().await;
    let asked = "catch me up on <#100> since yesterday";
    let summary = summarise(&db, asked, &[GENERAL, LEADERSHIP]).await;
    assert!(summary.contains(TODAY) && summary.contains(YESTERDAY));
    assert!(!summary.contains(OLD));
}

/// "today" starts at midnight, so yesterday's review is not in it.
#[tokio::test]
async fn a_narrow_period_excludes_yesterday() {
    let db = seeded().await;
    let summary = summarise(&db, "what did I miss in <#100> today", &[GENERAL]).await;
    assert!(summary.contains(TODAY));
    assert!(!summary.contains(YESTERDAY));
}

/// The asker may read #leadership; a summary of #general must not hold it.
#[tokio::test]
async fn the_summary_is_bounded_to_the_one_channel() {
    let db = seeded().await;
    let asked = "catch me up on <#100> this month";
    let summary = summarise(&db, asked, &[GENERAL, LEADERSHIP]).await;
    assert!(summary.contains(TODAY));
    assert!(!summary.contains(PRIVATE));
}

/// The refusal is decided from the viewer, before the store is consulted.
#[tokio::test]
async fn a_channel_the_asker_cannot_read_is_refused_and_never_queried() {
    let db = seeded().await;
    let summary = summarise(&db, "catch me up on <#300> this month", &[GENERAL]).await;
    assert!(!summary.contains(PRIVATE));
    let refusal = "I can't catch you up on that channel here";
    assert!(summary.contains(refusal), "{summary}");
}

#[tokio::test]
async fn a_quiet_period_over_real_rows_is_reported_quiet() {
    let db = seeded().await;
    sqlx::query("UPDATE conversation_window SET starts_at = $1, ends_at = $1")
        .bind(now() - TimeDelta::days(90))
        .execute(&*db)
        .await
        .unwrap();
    let summary = summarise(&db, "what did I miss in <#100> today", &[GENERAL]).await;
    let quiet = "Nothing I can show you was said there";
    assert!(summary.contains(quiet), "{summary}");
}

/// The port's own result, so a future change to the service cannot hide this.
#[tokio::test]
async fn retrieval_returns_the_period_through_the_port() {
    let db = seeded().await;
    let query = SearchQuery {
        since: Some(now() - TimeDelta::days(2)),
        limit: 25,
        ..SearchQuery::new("pricing")
    };
    let scope = viewer(&asker(), &[GENERAL]);
    let result = retrieval(&db).retrieve(&scope, &query).await.unwrap();
    let bodies: Vec<_> = result.items.iter().map(|item| item.text.as_str()).collect();
    assert!(bodies.contains(&TODAY));
    assert!(!bodies.contains(&OLD) && !bodies.contains(&PRIVATE));
}
