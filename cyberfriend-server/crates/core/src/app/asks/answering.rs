//! The answer path for obligation questions: "what did people ask me today" is one of the questions
//! the extracted records exist to answer.
//!
//! It wraps another answer service rather than being a branch inside the reasoning service.
//! Obligation answers are produced with *no* model call and no similarity search, so they must not
//! pass through a path built around retrieving evidence and writing prose over it. And every
//! question this does not claim reaches the wrapped service unchanged.
//!
//! Scope comes from [`retrieval_viewer`], not from the asker alone: an ask is a summary of a
//! conversation, and a summary travels further than the quote it came from. Answering "what did
//! people ask me" in a public channel from private asks would publish exactly that.
use std::sync::Arc;

use async_trait::async_trait;

use super::obligations::{OBLIGATIONS_LIMIT, ObligationService};
use crate::{
    app::{
        clock::{Clock, system_clock},
        reasoning::{
            contract::{RunAnswerService, RunOutcome, answered},
            features,
            scope::retrieval_viewer,
        },
        routing::{ObligationIntent, ObligationQuestion, obligation_question},
    },
    ports::answers::{Answer, Question},
};

/// Answers obligation questions from records; delegates everything else.
pub struct ObligationAnswerService {
    obligations: ObligationService,
    fallback: Arc<dyn RunAnswerService>,
    clock: Clock,
}

impl ObligationAnswerService {
    pub fn new(obligations: ObligationService, fallback: Arc<dyn RunAnswerService>) -> Self {
        Self {
            obligations,
            fallback,
            clock: system_clock(),
        }
    }

    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    async fn read_records(
        &self,
        question: &Question,
        asked: ObligationQuestion,
    ) -> anyhow::Result<Answer> {
        // The asker intersected with the audience that will receive the answer: obligations are
        // scoped by exactly the rule retrieval is scoped by.
        let viewer = retrieval_viewer(question);
        let bounds = asked.period.map(|period| period.bounds((self.clock)()));
        let (since, until) = (bounds.map(|b| b.0), bounds.and_then(|b| b.1));

        tracing::info!(
            intent = asked.intent.as_str(),
            viewer = %viewer.person,
            // Stated rather than implied: this path runs no similarity search and calls no model,
            // which is the whole reason the rows exist.
            model_calls = asked.model_calls,
            since = since.map(|since| since.to_rfc3339()),
            "asks.answered_from_records"
        );
        let obligations = &self.obligations;
        match asked.intent {
            ObligationIntent::AskedOfMe => {
                let asked_of_me = obligations.asked_of_me(&viewer, since, until, OBLIGATIONS_LIMIT);
                asked_of_me.await
            }
            // The period is deliberately dropped. "What do I need to do today" is about what is
            // outstanding *now*: a request made last Tuesday and still open is the first thing
            // that answer should contain.
            ObligationIntent::MyObligations => {
                obligations
                    .what_i_need_to_do(&viewer, OBLIGATIONS_LIMIT)
                    .await
            }
        }
    }
}

#[async_trait]
impl RunAnswerService for ObligationAnswerService {
    async fn answer_run(&self, question: &Question) -> anyhow::Result<RunOutcome> {
        let Some(asked) = obligation_question(&question.text) else {
            return self.fallback.answer_run(question).await;
        };
        let answer = self.read_records(question, asked).await?;
        Ok(answered(answer, features::OBLIGATIONS))
    }
}
