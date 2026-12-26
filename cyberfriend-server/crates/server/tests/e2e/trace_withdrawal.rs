//! A deleted message's traces are withdrawn, and the suite can see it.
//!
//! The bot exports the run of a question that cited a message. The author deletes the message, and
//! ingest asks Langfuse to delete every trace that quotes it.
//!
//! An admin's opt-out withdraws the traces of the person's own questions too: the console, built by
//! its entrypoint, marks them, and one pass of ingest searches Langfuse by the person's id for traces
//! that the index never recorded, and deletes both, never those of another application or environment.
//!
//! The retention pass marks what is older than `TRACE_RETENTION_DAYS`, in the index and in Langfuse, and
//! the withdrawal deletes it, again never those of another application or environment.
use chrono::{TimeDelta, Utc};
use cyberfriend_adapters::tracing::langfuse::APP_TAG;
use reqwest::Method;
use serde_json::json;

use crate::harness::{
    COFFEE, E2EBot, GENERAL,
    langfuse::{LANGFUSE, Langfuse, traced},
};

const QUESTION: &str = "when will the coffee maker be fixed?";

fn sorted(ids: &[&str]) -> Vec<String> {
    let mut ids: Vec<String> = ids.iter().map(|id| (*id).to_owned()).collect();
    ids.sort();
    ids
}

fn exported(bot: &E2EBot) -> String {
    bot.trace()["id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn deleting_a_quoted_message_deletes_its_trace_through_fakeweb() {
    let (bot, _langfuse) = traced().await;
    let bea = bot.person("Bea").await;
    let turn = bot.channel(GENERAL, &bea).say(QUESTION).await;
    turn.assert_says(&[COFFEE]);
    let trace = exported(&bot);

    bot.delete(COFFEE).await;
    bot.traces_withdrawn().await;

    assert_eq!(bot.deleted_traces(), [[trace]]);
    assert_eq!(bot.web.refused.get(), [""; 0]);
}

/// Bea asks, and an admin opts her out. Returns the trace of the question and Bea's id.
async fn ask_and_opt_out(bot: &E2EBot, langfuse: &Langfuse) -> (String, i64) {
    let bea = bot.person("Bea").await;
    bot.channel(GENERAL, &bea).say(QUESTION).await;
    let asked = exported(bot);
    let held = [
        (asked.as_str(), "fixed", "production"),
        // Exported before the index recorded who asked: only the search finds it.
        ("legacy-bea", "loop", "production"),
        // The same user, but not ours to delete.
        ("staging-bea", "fixed", "staging"),
        ("other-app-bea", "checkout", "production"),
    ];
    let held = held.map(|(id, name, environment)| {
        json!({"id": id, "name": name, "environment": environment, "userId": bea.id.to_string()})
    });
    langfuse.held.set(held.to_vec());
    assert_eq!(bot.admin_opt_out(bea.id).await, 1);
    (asked, bea.id)
}

#[tokio::test]
async fn an_admin_opt_out_withdraws_the_persons_asked_traces() {
    let (bot, langfuse) = traced().await;
    let (asked, bea) = ask_and_opt_out(&bot, &langfuse).await;

    bot.ingest.sweep_traces().await;

    let mut searches = bot.web.sent_to(LANGFUSE);
    searches.retain(|request| request.method == Method::GET);
    assert_eq!(searches.len(), 1);
    assert_eq!(searches[0].param("userId"), Some(bea.to_string()));
    assert_eq!(
        searches[0].param("environment").as_deref(),
        Some("production")
    );
    assert_eq!(bot.deleted_traces(), [sorted(&[&asked, "legacy-bea"])]);
    assert_eq!(bot.web.refused.get(), [""; 0]);
    assert_eq!(bot.pending_deletions().await, 0);
}

/// A Langfuse that answers the deletion with a 400 deleted nothing.
#[tokio::test]
async fn a_refused_deletion_stays_pending_until_langfuse_accepts() {
    let (bot, langfuse) = traced().await;
    langfuse.delete_status.set(400);
    let (asked, _) = ask_and_opt_out(&bot, &langfuse).await;

    bot.ingest.sweep_traces().await;
    assert_eq!(bot.pending_deletions().await, 2);

    langfuse.delete_status.set(200);
    bot.ingest.sweep_traces().await;

    assert_eq!(
        bot.deleted_traces().pop(),
        Some(sorted(&[&asked, "legacy-bea"]))
    );
    assert_eq!(bot.pending_deletions().await, 0);
}

/// The daily pass 91 days on: the exported trace and one of ours that the index does not know are
/// deleted, and those of another environment or application are not.
#[tokio::test]
async fn traces_past_retention_are_deleted_and_foreign_ones_survive() {
    let (bot, langfuse) = traced().await;
    let bea = bot.person("Bea").await;
    bot.channel(GENERAL, &bea).say(QUESTION).await;
    let asked = exported(&bot);
    let old = Utc::now().to_rfc3339();
    let trace = |id: &str, name: &str, environment: &str, tags: &[&str]| json!({"id": id, "name": name, "environment": environment, "tags": tags, "timestamp": old});
    let of_somebody = |mut trace: serde_json::Value| {
        trace["userId"] = json!("7");
        trace
    };
    langfuse.held.set(vec![
        trace("unindexed", "time", "production", &[APP_TAG]),
        trace("staging-old", "fixed", "staging", &[APP_TAG]),
        trace("other-app-old", "checkout", "production", &[]),
        // Names we once used, in our environment: one under the tag of another application, and one
        // without a tag, but exported after ours shipped, so not ours either.
        of_somebody(trace(
            "other-app-loop",
            "loop",
            "production",
            &["app:other"],
        )),
        of_somebody(trace("other-app-fixed", "fixed", "production", &[])),
    ]);

    bot.ingest
        .expire_traces(Utc::now() + TimeDelta::days(91))
        .await;
    bot.ingest.sweep_traces().await;

    assert_eq!(bot.deleted_traces(), [sorted(&[&asked, "unindexed"])]);
    assert_eq!(bot.web.refused.get(), [""; 0]);
    assert_eq!(bot.pending_deletions().await, 0);
}
