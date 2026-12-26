//! Citations have to land on the message, not near it: a link to the channel asks the reader to go and
//! find it, and `message_id = 0` looks like a resolved reference and is not one.
//!
//! That the backend resolves the messages behind every hit is tested over the store.
use std::sync::Arc;

use async_trait::async_trait;
use cyberfriend_core::{
    app::reasoning::{
        evidence::Evidence,
        ports::RetrievalTool,
        retrieval::{CorpusRetrieval, discord_urls},
    },
    domain::{
        identity::{ChannelRef, Viewer},
        messages::Message,
        search::{PersonCandidate, RelevanceSource, SearchHit, SearchQuery},
    },
    ports::store::SearchBackend,
};

use crate::support::{
    corpus::{channel, channels},
    person, utc,
};

/// Returns exactly the hit it was handed.
struct Stub(SearchHit);

#[async_trait]
impl SearchBackend for Stub {
    async fn search(&self, _: &Viewer, _: &SearchQuery) -> anyhow::Result<Vec<SearchHit>> {
        Ok(vec![self.0.clone()])
    }

    async fn thread_context(&self, _: &Viewer, _: i64, _: usize) -> anyhow::Result<Vec<Message>> {
        Ok(Vec::new())
    }

    async fn list_channels(&self, _: &Viewer) -> anyhow::Result<Vec<ChannelRef>> {
        Ok(Vec::new())
    }

    async fn people_named(
        &self,
        _: &Viewer,
        _: &str,
        _: usize,
    ) -> anyhow::Result<Vec<PersonCandidate>> {
        Ok(Vec::new())
    }
}

/// What a hit resting on these messages turns into.
async fn retrieved(message_ids: &[i64]) -> Evidence {
    let hit = SearchHit {
        window_id: 1,
        channel: channel(100),
        text: "we rolled the deploy back at noon".into(),
        starts_at: utc("2026-03-01T12:00:00Z"),
        ends_at: utc("2026-03-01T12:00:00Z"),
        score: 0.016,
        relevance_source: RelevanceSource::FusedRrf,
        message_ids: message_ids.to_vec(),
        author_display: String::new(),
    };
    let viewer = Viewer {
        person: person(1),
        visible_channels: channels(&[100]),
    };
    let retrieval = CorpusRetrieval::new(Arc::new(Stub(hit)), discord_urls(7));
    let query = SearchQuery::new("the deploy");
    let mut found = retrieval.retrieve(&viewer, &query).await.unwrap().items;
    assert_eq!(found.len(), 1);
    found.remove(0)
}

#[tokio::test]
async fn a_citation_links_to_the_message_it_rests_on() {
    let evidence = retrieved(&[5551, 5552, 5553]).await;
    assert_eq!(evidence.url, "https://discord.com/channels/7/100/5551");
    assert_eq!(evidence.citation().message_id, 5551);
}

/// The opening message, so the reader arrives where the thread starts.
#[tokio::test]
async fn the_link_lands_on_the_window_rather_than_in_the_middle_of_it() {
    let evidence = retrieved(&[900, 901, 902]).await;
    assert_eq!(evidence.citation().message_id, 900);
}

/// A channel link is a worse destination than the message, and a far better one than `/0`.
#[tokio::test]
async fn a_window_with_no_resolvable_message_still_links_somewhere_real() {
    let evidence = retrieved(&[]).await;
    assert_eq!(evidence.url, "https://discord.com/channels/7/100");
}
