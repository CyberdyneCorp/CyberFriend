//! Telling a person, once, that their questions and answers are recorded.
//!
//! Traces hold the question as asked and the answer as sent, are kept for a configured number of
//! days, and admins can read them. The first traced reply a person gets says so. It is shown once
//! per [`NOTICE_VERSION`].
//!
//! Only where it is true. A deployment without tracing builds no notice, and a person who opted out
//! is never exported, so the store refuses to record a notice for them and none is shown. A failed
//! store read shows nothing: a notice is not worth an answer.
use std::sync::Arc;

use super::{
    clock::{Clock, system_clock},
    language::Language,
};
use crate::{domain::identity::PersonRef, ports::tracing::TracingNoticeStore};

/// Raise it when the statement below changes in substance (a different retention period, a wider
/// audience), and everybody is told again, once.
pub const NOTICE_VERSION: i32 = 1;

/// What is recorded, for how long, who can read it, and how to remove it.
pub fn recording_statement(language: Language, retention_days: i64) -> String {
    let one = retention_days == 1;
    match language {
        Language::Portuguese => format!(
            "Suas perguntas e minhas respostas ficam registradas por até {retention_days} {}, e os \
             administradores do CyberFriend podem lê-las. Use `/privacy` para ver quantas estão \
             guardadas ou apagá-las.",
            if one { "dia" } else { "dias" }
        ),
        Language::English | Language::Unknown => format!(
            "Your questions and my answers are recorded for up to {retention_days} {}, and \
             CyberFriend admins can read them. Use `/privacy` to see how many are kept or to delete \
             them.",
            if one { "day" } else { "days" }
        ),
    }
}

/// The notice appended to a reply: the statement, labelled as a notice.
pub fn notice_text(language: Language, retention_days: i64) -> String {
    let label = match language {
        Language::Portuguese => "Aviso",
        Language::English | Language::Unknown => "Note",
    };
    format!(
        "**{label}:** {}",
        recording_statement(language, retention_days)
    )
}

/// Decides whether a reply carries the notice, and records that it did.
pub struct TracingNotice {
    store: Arc<dyn TracingNoticeStore>,
    retention_days: i64,
    clock: Clock,
    version: i32,
}

impl TracingNotice {
    pub fn new(store: Arc<dyn TracingNoticeStore>, retention_days: i64) -> Self {
        Self {
            store,
            retention_days,
            clock: system_clock(),
            version: NOTICE_VERSION,
        }
    }

    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_version(mut self, version: i32) -> Self {
        self.version = version;
        self
    }

    /// True once per person and version, recording it. A notice never costs a reply.
    pub async fn due(&self, person: &PersonRef) -> bool {
        let now = (self.clock)();
        let claimed = self.store.claim_notice(person, self.version, now).await;
        claimed.unwrap_or_else(|error| {
            tracing::warn!(%person, %error, "tracing.notice_failed");
            false
        })
    }

    pub fn text(&self, language: Language) -> String {
        notice_text(language, self.retention_days)
    }
}
