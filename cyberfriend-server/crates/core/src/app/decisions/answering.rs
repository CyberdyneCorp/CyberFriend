//! The answer path for decision questions.
//!
//! "O que decidimos sobre o deploy?" is answered from the decision rows, by a service wrapping
//! another one, in front of reasoning, so everything it does not claim reaches reasoning unchanged.
//! Two things differ from obligations, both on purpose.
//!
//! **No "nothing was decided".** An empty obligation list is a true answer. Decisions are sparser
//! and harder to extract, so an empty search more likely means a missed extraction than a question
//! nobody settled. With nothing found the question goes to ordinary retrieval, which has its own
//! single "found nothing" reply, so this path adds no second one to read absence from.
//!
//! **One embedding.** The topic is embedded once, which is what lets a Portuguese question find an
//! English decision. No chat model is called.
//!
//! Scope is the asker intersected with the audience, so a #leadership decision is never listed in
//! #general.
use std::sync::Arc;

use async_trait::async_trait;
use chrono::TimeDelta;
use chrono_tz::Tz;

use super::{
    model::{DecisionPolicy, DecisionRequest, ReportedDecision},
    ports::DecisionSearch,
    render::render_decisions,
};
use crate::{
    app::{
        asks::obligations::MessageUrl,
        clock::{Clock, system_clock},
        reasoning::{
            contract::{RunAnswerService, RunOutcome, answered},
            features,
            scope::retrieval_viewer,
        },
        routing::{DecisionQuestion, decision_question},
    },
    domain::identity::Viewer,
    ports::{answers::Question, sources::EmbeddingClient},
};

/// Answers decision questions from records; delegates everything else.
pub struct DecisionAnswerService {
    decisions: Arc<dyn DecisionSearch>,
    embeddings: Arc<dyn EmbeddingClient>,
    fallback: Arc<dyn RunAnswerService>,
    tz: Tz,
    clock: Clock,
    policy: DecisionPolicy,
    message_url: MessageUrl,
}

impl DecisionAnswerService {
    pub fn new(
        decisions: Arc<dyn DecisionSearch>,
        embeddings: Arc<dyn EmbeddingClient>,
        fallback: Arc<dyn RunAnswerService>,
        tz: Tz,
    ) -> Self {
        Self {
            decisions,
            embeddings,
            fallback,
            tz,
            clock: system_clock(),
            policy: DecisionPolicy::default(),
            message_url: Arc::new(|channel, message_id| format!("{channel}/{message_id}")),
        }
    }

    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_policy(mut self, policy: DecisionPolicy) -> Self {
        self.policy = policy;
        self
    }

    pub fn with_message_url(mut self, message_url: MessageUrl) -> Self {
        self.message_url = message_url;
        self
    }

    async fn lookup(
        &self,
        viewer: &Viewer,
        asked: &DecisionQuestion,
    ) -> anyhow::Result<Vec<ReportedDecision>> {
        if viewer.visible_channels.is_empty() {
            return Ok(Vec::new());
        }
        let vector = if asked.topic.is_empty() {
            None
        } else {
            match self.embedded(&asked.topic).await {
                Ok(vector) => Some(vector),
                // Retrieval answers, and reports its own failure.
                Err(error) => {
                    tracing::warn!(?error, "decisions.topic_embedding_failed");
                    return Ok(Vec::new());
                }
            }
        };
        let request = self.request(asked);
        self.decisions
            .search(viewer, &request, vector.as_deref())
            .await
    }

    async fn embedded(&self, topic: &str) -> anyhow::Result<Vec<f32>> {
        let vectors = self.embeddings.embed(&[topic.to_owned()]).await?;
        let [vector] = <[_; 1]>::try_from(vectors)
            .map_err(|v| anyhow::anyhow!("{} vectors for one topic", v.len()))?;
        Ok(vector)
    }

    fn request(&self, asked: &DecisionQuestion) -> DecisionRequest {
        let policy = &self.policy;
        let (since, until) = match &asked.span {
            Some(span) => (Some(span.start), Some(span.end)),
            // "What did we decide?" names nothing to rank by or bound with; a recent window, which
            // the reply's heading states.
            None if asked.topic.is_empty() => {
                let window = TimeDelta::days(policy.default_days);
                (Some((self.clock)() - window), None)
            }
            None => (None, None),
        };
        DecisionRequest {
            topic: asked.topic.clone(),
            since,
            until,
            // From policy, never from the question: a weak extraction does not become a decision
            // because somebody asked broadly.
            min_confidence: policy.min_confidence,
            min_similarity: policy.min_similarity,
            limit: policy.limit,
        }
    }
}

#[async_trait]
impl RunAnswerService for DecisionAnswerService {
    async fn answer_run(&self, question: &Question) -> anyhow::Result<RunOutcome> {
        let Some(asked) = decision_question(&question.text, (self.clock)(), self.tz) else {
            return self.fallback.answer_run(question).await;
        };
        let viewer = retrieval_viewer(question);
        let found = self.lookup(&viewer, &asked).await?;
        tracing::info!(
            viewer = %viewer.person,
            topic = !asked.topic.is_empty(),
            span = asked.span.as_ref().map(|span| span.label.as_str()),
            found = found.len(),
            // Stated rather than implied: the only call this path makes is the topic's embedding.
            model_calls = asked.model_calls,
            "decisions.looked_up"
        );
        if found.is_empty() {
            return self.fallback.answer_run(question).await;
        }
        let rendered = render_decisions(&found, &asked, self.tz, &self.policy, &self.message_url);
        Ok(answered(rendered, features::DECISIONS))
    }
}
