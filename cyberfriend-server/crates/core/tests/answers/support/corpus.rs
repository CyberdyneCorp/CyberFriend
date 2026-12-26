//! Retrieval, synthesis and the corpus behind them, recorded.
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use cyberfriend_core::{
    app::reasoning::{
        errors::RetrievalUnavailable,
        evidence::Evidence,
        ports::{Grounded, PromptContext, RetrievalResult, RetrievalTool, Synthesizer},
    },
    domain::{
        audience::{Audience, DeliveryMode},
        identity::{ChannelRef, Channels, PersonRef, Viewer},
        search::{RelevanceSource, SearchQuery},
    },
    ports::answers::Question,
};

pub fn channel(id: i64) -> ChannelRef {
    ChannelRef::new("discord", id)
}

pub fn channels(ids: &[i64]) -> Channels {
    ids.iter().copied().map(channel).collect()
}

/// A question of `asker`, who may read `visible`, to a room that may read `readable`.
pub fn question_in(
    mode: DeliveryMode,
    asker: &PersonRef,
    text: &str,
    visible: &[i64],
    readable: &[i64],
) -> Question {
    let viewer = Viewer {
        person: asker.clone(),
        visible_channels: channels(visible),
    };
    let audience = Audience {
        mode,
        members: [asker.clone()].into(),
        readable_channels: channels(readable),
        destination: None,
    };
    Question::new(text, viewer, audience)
}

/// One window of a channel.
pub fn window(channel_id: i64, window_id: i64, text: &str) -> Evidence {
    let source = RelevanceSource::FusedRrf;
    Evidence {
        url: format!("https://discord.com/channels/1/{channel_id}/{window_id}"),
        author_display: "someone".into(),
        ..Evidence::new(window_id, channel(channel_id), text, 0.9, source)
    }
}

/// Returns what of `items` the viewer may read.
#[derive(Default)]
pub struct Retrieval {
    pub items: Vec<Evidence>,
    pub down: bool,
    asked: Mutex<Vec<(Viewer, SearchQuery)>>,
}

impl Retrieval {
    pub fn finding(items: impl IntoIterator<Item = Evidence>) -> Arc<Self> {
        Arc::new(Self {
            items: items.into_iter().collect(),
            ..Self::default()
        })
    }

    pub fn down() -> Arc<Self> {
        Arc::new(Self {
            down: true,
            ..Self::default()
        })
    }

    pub fn viewers(&self) -> Vec<Viewer> {
        let asked = self.asked.lock().unwrap();
        asked.iter().map(|(viewer, _)| viewer.clone()).collect()
    }

    pub fn queries(&self) -> Vec<SearchQuery> {
        let asked = self.asked.lock().unwrap();
        asked.iter().map(|(_, query)| query.clone()).collect()
    }
}

#[async_trait]
impl RetrievalTool for Retrieval {
    async fn retrieve(
        &self,
        viewer: &Viewer,
        query: &SearchQuery,
    ) -> Result<RetrievalResult, RetrievalUnavailable> {
        let asked = (viewer.clone(), query.clone());
        self.asked.lock().unwrap().push(asked);
        if self.down {
            return Err(RetrievalUnavailable("down".into()));
        }
        let mut items = self.items.clone();
        items.retain(|item| viewer.visible_channels.contains(&item.channel));
        Ok(RetrievalResult::new(items))
    }
}

/// Says one thing, citing every window it was given or none.
pub struct Writer {
    text: &'static str,
    cites: bool,
    questions: Mutex<Vec<String>>,
}

impl Writer {
    pub fn new(text: &'static str) -> Arc<Self> {
        Arc::new(Self {
            text,
            cites: true,
            questions: Mutex::default(),
        })
    }

    pub fn citing_nothing(text: &'static str) -> Arc<Self> {
        Arc::new(Self {
            text,
            cites: false,
            questions: Mutex::default(),
        })
    }

    /// What it was asked to answer.
    pub fn questions(&self) -> Vec<String> {
        self.questions.lock().unwrap().clone()
    }
}

#[async_trait]
impl Synthesizer for Writer {
    async fn synthesize(
        &self,
        question: &str,
        evidence: &[Evidence],
        _: &PromptContext,
    ) -> anyhow::Result<Grounded> {
        self.questions.lock().unwrap().push(question.to_owned());
        let cited = evidence.iter().filter(|_| self.cites);
        Ok(Grounded::new(
            self.text,
            cited.map(|item| item.window_id).collect(),
        ))
    }
}
