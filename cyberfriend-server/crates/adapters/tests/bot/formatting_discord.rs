//! The formatter is on the way a real reply takes, by mention and by slash command: what is asserted
//! is what Discord received.
use std::sync::Arc;

use cyberfriend_adapters::discord::formatting::DISCORD_MESSAGE_LIMIT;
use cyberfriend_core::{
    ports::answers::{Answer, Citation},
    pytext,
};
use serde_json::json;

use crate::{
    discord::ch,
    support::{ALICE, Answers, GENERAL, desk},
    wire::{Sent, Via},
};

const CITED: &str = "https://discord.com/channels/7/100/9";
const FENCE: &str = "```";

fn long_with_code() -> Arc<Answers> {
    let context = vec![format!("Context {}", "words ".repeat(80)); 4].join("\n\n");
    let steps: Vec<_> = (0..60).map(|i| format!("step_{i}()")).collect();
    let aftermath = vec![format!("Aftermath {}", "words ".repeat(80)); 3].join("\n\n");
    let text = format!(
        "@everyone here is the fix, see [the docs](https://evil.example/docs).\n\n{context}\n\n\
         ```python\n{}\n```\n\n{aftermath}",
        steps.join("\n")
    );
    let citation = Citation::corpus(ch(GENERAL), 9, "sam", "the fix", CITED);
    Answers::giving(Answer {
        citations: vec![citation],
        ..Answer::new(text)
    })
}

fn assert_every_send_is_safe(sent: &[Sent]) {
    assert!(sent.len() > 1, "the long answer should have been split");
    for message in sent {
        let mentions = &message.payload["allowed_mentions"];
        assert_eq!(mentions["parse"], json!([]));
        assert!(mentions.get("users").is_none() && mentions.get("roles").is_none());
        assert!(pytext::len(&message.content) <= DISCORD_MESSAGE_LIMIT);
        assert_eq!(message.content.matches(FENCE).count() % 2, 0);
    }
    let parts: Vec<_> = sent.iter().map(|message| message.content.clone()).collect();
    let text = parts.join("\n");
    assert!(!text.contains("@everyone"));
    assert!(!text.contains("[the docs](https://evil.example"));
    assert!(text.contains("https://evil.example/docs"));
    assert!(text.contains(&format!("[sam]({CITED})")), "{text}");
}

#[tokio::test]
async fn a_mention_reply_is_formatted_split_and_notifies_no_one() {
    let answers = long_with_code();
    let desk = desk(&answers).await;
    desk.mention(ALICE, "how do I fix it?");
    desk.wire.nth(2).await;
    desk.settle().await;

    let sent = desk.wire.sent();
    assert_eq!(answers.asked().len(), 1);
    assert_every_send_is_safe(&sent);
    // The first part replies to the asker, without pinging them.
    assert_eq!(sent[0].via, Via::Reply);
    let pinged = &sent[0].payload["allowed_mentions"]["replied_user"];
    assert_ne!(*pinged, json!(true));
    assert!(sent[1..].iter().all(|message| message.via == Via::Send));
}

#[tokio::test]
async fn a_slash_command_answer_is_formatted_split_and_notifies_no_one() {
    let answers = long_with_code();
    let desk = desk(&answers).await;
    desk.command(ALICE, "ask", &[("question", "how do I fix it?")]);
    desk.wire.nth(2).await;
    desk.settle().await;

    let sent = desk.wire.sent();
    assert_eq!(answers.asked().len(), 1);
    assert_every_send_is_safe(&sent);
    assert!(sent.iter().all(|message| message.via == Via::FollowUp));
}
