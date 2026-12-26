//! The corpus, as the one door a run has onto it.
//!
//! [`CorpusRetrieval`] adds nothing to what the permission-filtered backend returns: the viewer
//! arrives from [`retrieval_viewer`](super::scope::retrieval_viewer) and is handed straight to the
//! store, so there is no parameter here that could widen a search.
//!
//! [`WithheldRetrieval`] is deliberately a separate type. It searches a *different* viewer (the
//! asker, restricted to what the audience may not read), and what it sees must never be mistaken for
//! evidence, so the reasoning loop holds no way to reach it.
use std::sync::Arc;

use async_trait::async_trait;

use super::{
    errors::RetrievalUnavailable,
    evidence::Evidence,
    ports::{RetrievalResult, RetrievalTool},
};
use crate::{
    app::disclosure::WithheldEvidenceProbe,
    domain::{
        audience::Audience,
        identity::{ChannelRef, Channels, Viewer},
        search::{SearchHit, SearchQuery},
    },
    ports::store::SearchBackend,
};

/// How deep the withheld-evidence probe looks. It names channels rather than ranking them, and is
/// an extra query on every public question from someone with private access, so it is kept cheap.
pub const GAP_PROBE_LIMIT: usize = 5;

/// Where a window points. Injected so the core never hardcodes a platform.
pub type EvidenceUrl = Arc<dyn Fn(&ChannelRef, Option<i64>) -> String + Send + Sync>;

/// Deep links, so a citation resolves in one click.
///
/// A window whose message ids were not resolved links to the channel, which beats a link to message
/// zero.
pub fn discord_urls(guild_id: i64) -> EvidenceUrl {
    Arc::new(move |channel, message_id| {
        let channel = channel.platform_channel_id;
        let base = format!("https://discord.com/channels/{guild_id}/{channel}");
        message_id.map_or_else(|| base.clone(), |id| format!("{base}/{id}"))
    })
}

/// [`RetrievalTool`] over the viewer-scoped search backend.
pub struct CorpusRetrieval {
    search: Arc<dyn SearchBackend>,
    url: EvidenceUrl,
}

impl CorpusRetrieval {
    pub fn new(search: Arc<dyn SearchBackend>, url: EvidenceUrl) -> Self {
        Self { search, url }
    }

    fn evidence(&self, hit: SearchHit) -> Evidence {
        // A window cites its opening message, so the link lands where the conversation starts.
        let url = (self.url)(&hit.channel, hit.message_ids.first().copied());
        // An author-scoped hit names its author, so the citation label does.
        let author = hit.author_display.clone();
        Evidence::from_hit(hit, url, author)
    }
}

#[async_trait]
impl RetrievalTool for CorpusRetrieval {
    async fn retrieve(
        &self,
        viewer: &Viewer,
        query: &SearchQuery,
    ) -> Result<RetrievalResult, RetrievalUnavailable> {
        // Whatever failed, the run must report a dependency failure: an empty result would be
        // rendered to the asker as "I found nothing".
        let hits = self.search.search(viewer, query).await.map_err(|error| {
            tracing::warn!(%error, "retrieval.search_failed");
            RetrievalUnavailable("the corpus could not be searched".into())
        })?;
        let items = hits.into_iter().map(|hit| self.evidence(hit)).collect();
        // `access_blocked` is not derivable here: only the permission predicate itself can count
        // what this viewer may not read, and the backend does not report it yet.
        Ok(RetrievalResult::new(items))
    }
}

/// What scoping an answer to its audience cost the asker.
///
/// Searches the gap (channels the asker may read and the audience may not) as the asker, and returns
/// only the channels that had something to say: the answer this informs goes to the audience, so
/// anything richer would be one bad assignment away from being published.
pub struct WithheldRetrieval {
    search: Arc<dyn SearchBackend>,
    limit: usize,
}

impl WithheldRetrieval {
    pub fn new(search: Arc<dyn SearchBackend>) -> Self {
        Self::with_limit(search, GAP_PROBE_LIMIT)
    }

    pub fn with_limit(search: Arc<dyn SearchBackend>, limit: usize) -> Self {
        Self { search, limit }
    }
}

#[async_trait]
impl WithheldEvidenceProbe for WithheldRetrieval {
    async fn withheld_channels(
        &self,
        asker: &Viewer,
        audience: &Audience,
        text: &str,
    ) -> anyhow::Result<Channels> {
        let gap = &asker.visible_channels - &audience.readable_channels;
        if gap.is_empty() {
            return Ok(Channels::new());
        }
        // Strictly narrower than the asker's own access, so the probe cannot widen anyone's view.
        let probe = Viewer {
            person: asker.person.clone(),
            visible_channels: gap.clone(),
        };
        let query = SearchQuery {
            limit: self.limit,
            ..SearchQuery::new(text)
        };
        match self.search.search(&probe, &query).await {
            // Intersected with the gap rather than trusted: a backend that ignored its viewer would
            // otherwise be able to name channels in the notice.
            Ok(hits) => Ok(hits
                .into_iter()
                .map(|hit| hit.channel)
                .filter(|channel| gap.contains(channel))
                .collect()),
            // The answer is the product; the notice is a courtesy.
            Err(error) => {
                tracing::warn!(%error, "withheld.probe_failed");
                Ok(Channels::new())
            }
        }
    }
}
