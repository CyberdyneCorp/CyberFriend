//! The decision reply, rendered from rows with no model.
//!
//! Dated, because decisions supersede each other and nothing here models that: the reader sees the
//! order and judges. Newest first, so the one most likely to stand is read first. Each line cites
//! the message that settled it, the original words and not the summary, so a reader can check the
//! system's claim in one click.
use chrono_tz::Tz;

use super::model::{DecisionPolicy, ReportedDecision};
use crate::{
    app::{
        asks::obligations::MessageUrl,
        routing::DecisionQuestion,
        said_by::span_words,
        wording::{Reads, say},
    },
    ports::answers::{Answer, Citation},
    pytext,
};

fn heading(asked: &DecisionQuestion, tz: Tz, policy: &DecisionPolicy) -> String {
    let language = asked.language;
    let when = span_words(asked.span.as_ref(), tz, language);
    let topic = &asked.topic;
    if !topic.is_empty() {
        return say!(
            language,
            "Decisions about {topic}{when}:",
            "Decisões sobre {topic}{when}:",
        );
    }
    if asked.span.is_some() {
        return say!(language, "Decisions{when}:", "Decisões{when}:");
    }
    let days = policy.default_days;
    say!(
        language,
        "Decisions in the last {days} days:",
        "Decisões dos últimos {days} dias:",
    )
}

/// One numbered line per decision, each citing its source message.
pub fn render_decisions(
    found: &[ReportedDecision],
    asked: &DecisionQuestion,
    tz: Tz,
    policy: &DecisionPolicy,
    message_url: &MessageUrl,
) -> Answer {
    let date = if asked.language.portuguese() {
        "%d/%m/%Y"
    } else {
        "%d %b %Y"
    };
    let line = |(index, item): (usize, &ReportedDecision)| {
        let day = item.decided_at.with_timezone(&tz).format(date);
        let (author, summary) = (&item.author_display, &item.summary);
        format!("{index}. {day} — {author}: {summary} [{index}]")
    };
    let mut lines = vec![heading(asked, tz, policy)];
    lines.extend((1..).zip(found).map(line));
    let cite = |item: &ReportedDecision| {
        Citation::corpus(
            item.channel.clone(),
            item.source_message_id,
            &item.author_display,
            pytext::head(&item.source_excerpt, policy.excerpt_chars),
            message_url(&item.channel, item.source_message_id),
        )
    };
    Answer {
        citations: found.iter().map(cite).collect(),
        // Declared, as for obligations, or memory drops the turn and "and the second one?" has
        // nothing to refer to.
        consulted_channels: Some(found.iter().map(|item| item.channel.clone()).collect()),
        ..Answer::new(lines.join("\n"))
    }
}
