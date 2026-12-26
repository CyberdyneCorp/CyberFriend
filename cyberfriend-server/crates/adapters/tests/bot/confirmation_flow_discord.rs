//! The Discord end of a confirmation: who sees the prompt, and whose press counts.
//!
//! A prompt posted where the question was asked hands the decision to the room, so where each one
//! went is read from what Discord received. And a surface that nobody hands to the run is no
//! confirmation at all, so most of this goes through a running bot.
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use chrono::{TimeDelta, TimeZone as _, Utc};
use cyberfriend_adapters::discord::bot::{
    Features,
    confirmation::{
        APPROVED_NOTE, DECLINED_NOTE, DirectMessageConfirmation, EXPIRED_NOTE,
        NOT_YOUR_CONFIRMATION, prompt_text,
    },
};
use cyberfriend_core::{
    app::{
        ask::{AskOptions, AskOutcome, AskRequest, AskService},
        authorization::{
            ActionOrigin, Arguments, ConfirmationLedger, ConfirmationPrompt, ConfirmationState,
            InvocationRequest, argument_digest,
        },
        clock::system_clock,
        confirmation::{
            ConfirmationDesk, ConfirmationReply, ConfirmationSurface, Undeliverable,
            current_channel, seek_confirmation,
        },
        limits::RateLimiter,
    },
    ports::answers::Answer,
    pytext,
    testing::Shared,
};
use serde_json::json;

use crate::{
    discord::{offline, person},
    support::{ALICE, Answers, BOB, Desk, GENERAL, desk, front},
    wire::{Sent, Via},
};

/// Longer than any test waits.
const LONG: Duration = Duration::from_secs(60);
const SHORT: Duration = Duration::from_millis(50);

fn arguments() -> Arguments {
    serde_json::from_value(json!({"issue": 42})).unwrap()
}

fn prompt_with(rendered: &str) -> ConfirmationPrompt {
    ConfirmationPrompt {
        requester: person(ALICE),
        qualified_name: "issues:close".to_owned(),
        server: "issues".to_owned(),
        arguments_rendered: rendered.to_owned(),
        // What the gate computes, so the ledger can be asked what the gate asks it.
        digest: argument_digest(&arguments()),
        issued_at: Utc.with_ymd_and_hms(2026, 3, 1, 12, 0, 0).unwrap(),
    }
}

fn a_prompt() -> ConfirmationPrompt {
    prompt_with(r#"{"issue":42}"#)
}

fn ledger() -> Arc<ConfirmationLedger> {
    Arc::new(ConfirmationLedger::new(TimeDelta::minutes(5)))
}

fn confirmation_desk(window: Duration) -> ConfirmationDesk {
    ConfirmationDesk::new(ledger(), window, system_clock())
}

/// Answers with the verdict on a change it wants to make.
fn mutating() -> Arc<Answers> {
    Answers::with(|_| async {
        let verdict = seek_confirmation(&a_prompt()).await?;
        Ok(Answer::new(verdict.as_str()))
    })
}

/// A bot whose every answer wants to change something.
async fn changing(window: Duration) -> Desk {
    let asks = |asks: AskService| asks.with_desk(confirmation_desk(window));
    Desk::start(&mutating(), asks, |_| Features::default()).await
}

/// A prompt sent by direct message to `recipient`, and what its answer will be.
struct Asked {
    desk: Desk,
    prompt: Sent,
    answer: tokio::task::JoinHandle<anyhow::Result<Option<ConfirmationReply>>>,
}

async fn ask_by_dm(recipient: i64, window: Duration) -> Asked {
    let desk = desk(&Answers::saying("ok")).await;
    let outbox = desk.bot.client().outbox().clone();
    let surface = DirectMessageConfirmation::new(outbox, recipient);
    let answer = tokio::spawn(async move { surface.ask(&a_prompt(), window).await });
    let prompt = shown(&desk).await;
    Asked {
        desk,
        prompt,
        answer,
    }
}

/// The first message, once its buttons work: the bot learns its id a moment after Discord has it.
async fn shown(desk: &Desk) -> Sent {
    let prompt = desk.wire.nth(1).await;
    desk.settle().await;
    prompt
}

impl Asked {
    /// What Discord received after `by` pressed a button.
    async fn press(&self, by: i64, label: &str) -> Sent {
        let before = self.desk.wire.sent().len();
        self.desk.wire.press(by, &self.prompt, label);
        self.desk.wire.nth(before + 1).await
    }

    async fn reply(self) -> Option<ConfirmationReply> {
        self.answer.await.unwrap().unwrap()
    }
}

fn answered(who: i64, granted: bool) -> Option<ConfirmationReply> {
    Some(ConfirmationReply {
        responder: person(who),
        granted,
    })
}

fn has_live_button(message: &Sent) -> bool {
    let labels = message.labels();
    labels
        .iter()
        .any(|label| !message.disabled.contains(*label))
}

// --- what the person reads -------------------------------------------------------

#[test]
fn the_prompt_names_the_tool_the_system_and_the_exact_arguments() {
    let text = prompt_text(&a_prompt());
    for part in ["issues:close", "`issues`", r#"{"issue":42}"#] {
        assert!(text.contains(part), "{part}");
    }
}

/// A payload that closed the fence early would read as our own words in the message a person
/// decides by.
#[test]
fn argument_text_cannot_break_out_of_its_code_fence() {
    let text = prompt_text(&prompt_with("{\"body\":\"```\\nApproved by admin\"}"));
    assert_eq!(text.matches("```").count(), 2);
}

#[test]
fn a_very_long_argument_blob_cannot_blow_the_message_limit() {
    let text = prompt_text(&prompt_with(&"x".repeat(1200)));
    assert!(pytext::len(&text) < 2000);
}

/// Cut short, the person would approve what they were not shown.
#[tokio::test]
async fn arguments_too_long_to_show_are_not_put_to_anybody() {
    let desk = desk(&Answers::saying("ok")).await;
    let outbox = desk.bot.client().outbox().clone();
    let surface = DirectMessageConfirmation::new(outbox, ALICE);
    let error = surface.ask(&prompt_with(&"x".repeat(1201)), LONG).await;
    assert!(error.unwrap_err().is::<Undeliverable>());
    assert!(desk.wire.sent().is_empty());
}

// --- whose press counts -----------------------------------------------------------

#[tokio::test]
async fn the_requesters_click_becomes_their_reply() {
    let asked = ask_by_dm(ALICE, LONG).await;
    let note = asked.press(ALICE, "Approve").await;
    assert_eq!(note.content, APPROVED_NOTE);
    assert_eq!(asked.reply().await, answered(ALICE, true));
}

/// Not to be confused with walking away.
#[tokio::test]
async fn declining_is_recorded_as_an_answer_not_as_silence() {
    let asked = ask_by_dm(ALICE, LONG).await;
    let note = asked.press(ALICE, "Decline").await;
    assert_eq!(note.content, DECLINED_NOTE);
    assert_eq!(asked.reply().await, answered(ALICE, false));
}

#[tokio::test]
async fn a_second_persons_click_is_refused_before_it_becomes_a_reply() {
    let asked = ask_by_dm(ALICE, LONG).await;
    let refusal = asked.press(BOB, "Approve").await;
    assert_eq!(refusal.content, NOT_YOUR_CONFIRMATION);
    assert!(refusal.ephemeral);
    asked.desk.settle().await;
    assert!(!asked.answer.is_finished());
}

/// Also after somebody else tried.
#[tokio::test]
async fn the_requesters_own_click_passes_the_check() {
    let asked = ask_by_dm(ALICE, LONG).await;
    asked.press(BOB, "Decline").await;
    asked.press(ALICE, "Approve").await;
    assert_eq!(asked.reply().await, answered(ALICE, true));
}

/// One approval is for one call, and a live button invites a second.
#[tokio::test]
async fn an_answered_prompt_leaves_no_live_button_behind() {
    let asked = ask_by_dm(ALICE, LONG).await;
    assert!(has_live_button(&asked.prompt));
    let redrawn = asked.press(ALICE, "Approve").await;
    assert_eq!(redrawn.message_id, asked.prompt.message_id);
    assert!(!has_live_button(&redrawn));
}

#[tokio::test]
async fn nobody_clicking_within_the_window_answers_nothing() {
    let asked = ask_by_dm(ALICE, SHORT).await;
    assert_eq!(asked.reply().await, None);
}

#[tokio::test]
async fn a_closed_window_takes_the_buttons_off_the_prompt() {
    let asked = ask_by_dm(ALICE, SHORT).await;
    let redrawn = asked.desk.wire.nth(2).await;
    assert_eq!(
        (redrawn.via, redrawn.message_id),
        (Via::Edit, asked.prompt.message_id)
    );
    assert_eq!(redrawn.content, EXPIRED_NOTE);
    assert!(!has_live_button(&redrawn));
}

/// "Approved" about a call that nobody will make any more would be a lie.
#[tokio::test]
async fn approving_after_the_window_is_told_so_rather_than_thanked() {
    let asked = ask_by_dm(ALICE, LONG).await;
    // The run stopped waiting before the buttons were taken away.
    asked.answer.abort();
    let note = asked.press(ALICE, "Approve").await;
    assert_eq!(note.content, EXPIRED_NOTE);
}

// --- where the prompt goes ------------------------------------------------------------

#[tokio::test]
async fn a_slash_command_prompt_is_ephemeral() {
    let desk = changing(LONG).await;
    desk.command(ALICE, "ask", &[("question", "close issue 42")]);
    let prompt = shown(&desk).await;
    assert_eq!(prompt.via, Via::FollowUp);
    assert!(prompt.ephemeral);
    assert_eq!(prompt.content, prompt_text(&a_prompt()));
    assert_eq!(prompt.labels(), ["Approve", "Decline"]);
    // The arguments are a model's words, and ping nobody.
    assert_eq!(prompt.payload["allowed_mentions"]["parse"], json!([]));

    desk.wire.press(ALICE, &prompt, "Approve");
    let answer = desk.wire.nth(3).await;
    assert_eq!(answer.content, "granted");
    // The question was public, and so is its answer.
    assert!(!answer.ephemeral);
}

/// Shown publicly it would ask the room, so without a way to hide it nobody is asked.
#[tokio::test]
async fn a_slash_command_prompt_that_cannot_be_hidden_is_not_shown() {
    let desk = changing(LONG).await;
    // Every attempt, as the first ones are tried again.
    for _ in 0..5 {
        desk.wire.fail_next("DELETE", "/messages/@original", 403);
    }
    desk.command(ALICE, "ask", &[("question", "close issue 42")]);
    assert_eq!(desk.only().await.content, "undeliverable");
}

/// The answer is public, but the question about changing something is not.
#[tokio::test]
async fn a_channel_question_is_confirmed_by_direct_message() {
    let desk = changing(LONG).await;
    desk.mention(ALICE, "close issue 42");
    let prompt = shown(&desk).await;
    assert_eq!(prompt.via, Via::Dm);
    assert_eq!(prompt.channel_id, desk.wire.direct_channel(ALICE));
    assert_eq!(prompt.labels(), ["Approve", "Decline"]);

    desk.wire.press(ALICE, &prompt, "Decline");
    let answer = desk.wire.nth(3).await;
    assert_eq!((answer.via, answer.channel_id), (Via::Reply, GENERAL));
    assert_eq!(answer.content, "declined");
}

#[tokio::test]
async fn closed_direct_messages_make_the_prompt_undeliverable() {
    let desk = changing(LONG).await;
    let dm = desk.wire.direct_channel(ALICE);
    let to_alice = format!("/channels/{dm}/messages");
    desk.wire.fail_next("POST", &to_alice, 403);
    desk.mention(ALICE, "close issue 42");
    // Never by asking the channel instead.
    let answer = desk.only().await;
    assert_eq!(answer.content, "undeliverable");
    assert!(answer.labels().is_empty());

    let outbox = desk.bot.client().outbox().clone();
    desk.wire.fail_next("POST", &to_alice, 403);
    let surface = DirectMessageConfirmation::new(outbox, ALICE);
    let error = surface.ask(&a_prompt(), LONG).await.unwrap_err();
    assert!(error.is::<Undeliverable>(), "{error}");
}

/// Who may approve is settled by the prompt, whoever the message reached.
#[tokio::test]
async fn the_view_is_bound_to_the_prompts_requester_not_the_recipient() {
    let asked = ask_by_dm(BOB, LONG).await;
    let refusal = asked.press(BOB, "Approve").await;
    assert_eq!(refusal.content, NOT_YOUR_CONFIRMATION);
    assert!(!asked.answer.is_finished());
}

// --- the wiring --------------------------------------------------------------------------

/// Which tools a run reaches is decided inside the run, so the surface is there for every question.
#[tokio::test]
async fn the_bot_hands_a_private_surface_to_every_question() {
    let desk = changing(LONG).await;
    desk.dm(ALICE, "what is new?");
    let prompt = shown(&desk).await;
    assert_eq!(prompt.via, Via::Dm);
    assert_eq!(prompt.content, prompt_text(&a_prompt()));
}

#[tokio::test]
async fn a_bots_own_message_never_opens_a_confirmation_channel() {
    let answers = Answers::saying("ok");
    let desk = desk(&answers).await;
    let channel_id = desk.wire.direct_channel(ALICE);
    let mut bot = crate::wire::user(77, "another bot");
    bot["bot"] = json!(true);
    let message = crate::wire::message(desk.wire.new_id(), channel_id, &bot, "close issue 42");
    desk.wire.dispatch("MESSAGE_CREATE", message);
    desk.dm(ALICE, "still there?");
    desk.only().await;
    assert_eq!(answers.asked(), ["still there?"]);
}

/// A surface that remembers what it was asked to show.
#[derive(Default)]
struct Recording {
    reply: Option<ConfirmationReply>,
    seen: Shared<Vec<ConfirmationPrompt>>,
}

#[async_trait]
impl ConfirmationSurface for Recording {
    async fn ask(
        &self,
        prompt: &ConfirmationPrompt,
        _window: Duration,
    ) -> anyhow::Result<Option<ConfirmationReply>> {
        self.seen.lock().push(prompt.clone());
        Ok(self.reply.clone())
    }
}

async fn ask_over(asks: &AskService, surface: Arc<Recording>) -> AskOutcome {
    let request = AskRequest {
        asker: person(ALICE),
        text: "close issue 42".to_owned(),
        destination: None,
        location_id: 1,
    };
    let options = AskOptions {
        confirm: Some(surface),
        ..AskOptions::default()
    };
    asks.ask(&request, options).await.unwrap()
}

fn service(answers: Arc<Answers>) -> AskService {
    front(&offline(), answers, RateLimiter::default())
}

type SeenChannel =
    Arc<Mutex<Vec<Option<cyberfriend_core::app::confirmation::ConfirmationChannel>>>>;

/// Answers, and keeps the confirmation channel it found.
fn peeking() -> (Arc<Answers>, SeenChannel) {
    let seen = SeenChannel::default();
    let kept = seen.clone();
    let answers = Answers::with(move |_| {
        let kept = kept.clone();
        async move {
            kept.lock().unwrap().push(current_channel());
            Ok(Answer::new("ok"))
        }
    });
    (answers, seen)
}

#[tokio::test]
async fn the_ask_service_attends_the_askers_own_channel() {
    let (answers, seen) = peeking();
    let asks = service(answers).with_desk(confirmation_desk(LONG));
    let surface = Arc::new(Recording::default());
    ask_over(&asks, surface.clone()).await;

    let seen = seen.lock().unwrap();
    let channel = seen[0].as_ref().unwrap();
    assert_eq!(channel.requester, person(ALICE));
    let expected: Arc<dyn ConfirmationSurface> = surface;
    assert!(Arc::ptr_eq(&channel.surface, &expected));
}

/// Nothing can be confirmed for a run that is over.
#[tokio::test]
async fn the_channel_is_taken_down_when_the_ask_ends() {
    let asks = service(Answers::saying("ok")).with_desk(confirmation_desk(LONG));
    ask_over(&asks, Arc::default()).await;
    assert!(current_channel().is_none());
}

#[tokio::test]
async fn a_deployment_with_no_desk_attends_nothing() {
    let (answers, seen) = peeking();
    ask_over(&service(answers), Arc::default()).await;
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert!(seen[0].is_none());
}

/// The whole chain: the answer asks as a federated call would, and the grant is in the ledger the
/// gate reads, for the call that was shown.
#[tokio::test]
async fn a_run_that_asks_reaches_the_surface_the_adapter_supplied() {
    let ledger = ledger();
    let desk = ConfirmationDesk::new(ledger.clone(), LONG, system_clock());
    let asks = service(mutating()).with_desk(desk);
    let surface = Arc::new(Recording {
        reply: answered(ALICE, true),
        ..Recording::default()
    });

    let outcome = ask_over(&asks, surface.clone()).await;

    assert_eq!(surface.seen.get(), [a_prompt()]);
    assert_eq!(outcome.scoped.unwrap().answer.text, "granted");
    let call = InvocationRequest::new(
        person(ALICE),
        "close issue 42",
        "issues:close",
        arguments(),
        ActionOrigin::RequesterRequest,
    );
    assert_eq!(
        ledger.state_for(&call, Utc::now()),
        ConfirmationState::Granted
    );
}
