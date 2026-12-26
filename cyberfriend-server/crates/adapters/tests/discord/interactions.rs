//! Buttons and forms over the wire: whose press counts, how often, for how long, and who sees what.
//!
//! What discord.py's view store did. The commands that show these views are the bot's; here a command
//! shows whatever the test wants.
use std::{sync::Arc, time::Duration};

use cyberfriend_adapters::discord::{
    accounts::{create_account, send_link},
    alerts::{CONFIRM_WINDOW, follow_up_with_confirmation},
    client::Client,
    events::Event,
    interactions::Interaction,
    outbound::Body,
    privacy::{DETAILS_WINDOW, EraseOffer, PrivacyView},
    suggestions::{NOTIFY_WINDOW, PROPOSAL_WINDOW, ProposalActions, SuggestionProposalView},
    views::{Call, call},
};
use cyberfriend_core::{
    app::{
        accounts::AccountService,
        alert_requests::AlertProposal,
        feature_requests::SubmitResult,
        language::Language,
        privacy::{PrivacyReport, RetentionFacts},
    },
    ports::{
        accounts::ProvisioningFailed,
        alerts::AlertLanguage,
        privacy::{ErasureMode, Inventory},
    },
    testing::{
        Shared, account_provisioner::RecordingProvisioner, account_store::FakeAccountStore,
        fact_store::FakeFactStore,
    },
};
use serde_json::json;

use crate::{
    erasure::done,
    support::{GUILD, connected, pass, person, until},
    wire::{self, DiscordWire, Sent, Via},
};

const GENERAL: i64 = 100;
const ALICE: i64 = 1;
const BOB: i64 = 2;

/// A connected bot whose one command does what the test says.
struct Room {
    discord: DiscordWire,
    client: Arc<Client>,
}

impl Room {
    async fn new() -> Self {
        let members = [
            wire::member(ALICE, "alice", &[]),
            wire::member(BOB, "bob", &[]),
        ];
        let general = wire::text_channel(GENERAL, "general", &[]);
        let guild = wire::guild(GUILD, wire::READ, &[], &[general], &members);
        let discord = DiscordWire::start(&[guild]).await;
        let client = connected(&discord).await;
        Self { discord, client }
    }

    fn on_command<F>(&self, handle: impl Fn(Interaction) -> F + Send + Sync + 'static)
    where
        F: Future<Output = anyhow::Result<()>> + Send + 'static,
    {
        self.client.listen(Arc::new(move |event: &Event| {
            if let Event::Command(command) = event {
                let handled = handle(command.clone());
                tokio::spawn(async move { handled.await.unwrap() });
            }
        }));
    }

    fn alice_asks(&self) {
        let data = json!({"name": "anything"});
        self.discord.command(ALICE, Some(GUILD), GENERAL, data);
    }

    fn alice_asks_directly(&self) {
        let direct = self.discord.direct_channel(ALICE);
        self.discord
            .command(ALICE, None, direct, json!({"name": "anything"}));
    }

    /// Lets a view run out, once it has been told what its message is.
    async fn expires(&self, message: &Sent, window: Duration) {
        until(|| self.client.views().timeout_on(message.message_id)).await;
        pass(window + Duration::from_secs(1)).await;
    }

    /// Waits until the bot is connected, which a leap in time ends.
    async fn is_connected(&self) {
        self.discord
            .until("the connection", |wire| wire.is_connected().then_some(()))
            .await;
    }

    /// Nothing more was sent than these many messages, some time after the last event.
    async fn stays_at(&self, count: usize) {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let sent = self.discord.sent();
        assert_eq!(sent.len(), count, "{sent:#?}");
    }
}

/// Notes each call and answers it with `value`.
fn noting<A, T>(value: T) -> (Call<A, T>, Arc<Shared<Vec<A>>>)
where
    A: Clone + Send + 'static,
    T: Clone + Send + Sync + 'static,
{
    let calls = Arc::new(Shared::new(Vec::new()));
    let notes = calls.clone();
    let noting = call(move |argument| {
        notes.lock().push(argument);
        let value = value.clone();
        async move { Ok(value) }
    });
    (noting, calls)
}

// --- a prompt and its two buttons -------------------------------------------------------

fn proposal() -> AlertProposal {
    AlertProposal {
        person: person(ALICE),
        language: AlertLanguage::English,
        alerts: Vec::new(),
        text: "Here's what I'll watch:".to_owned(),
    }
}

/// A room where alice was shown the confirmation of an alert.
async fn asked_to_confirm(confirm: Call<AlertProposal, String>) -> (Room, Sent) {
    let room = Room::new().await;
    room.on_command(move |command| {
        let confirm = confirm.clone();
        async move {
            command.defer(false, true).await?;
            follow_up_with_confirmation(&command, proposal(), confirm).await?;
            Ok(())
        }
    });
    room.alice_asks();
    let prompt = room.discord.nth(1).await;
    (room, prompt)
}

/// The deferral was public, and the first follow-up would be as public as it. So the "thinking…" is
/// deleted first and the prompt is the asker's alone.
#[tokio::test]
async fn a_prompt_after_a_public_deferral_is_still_private() {
    let (confirm, _) = noting(String::new());
    let (room, prompt) = asked_to_confirm(confirm).await;
    assert!(prompt.ephemeral);
    assert_eq!(
        (prompt.via, prompt.labels()),
        (Via::FollowUp, vec!["Confirm", "Cancel"])
    );
    let deletions = room
        .discord
        .requests()
        .into_iter()
        .filter(|r| r.method == "DELETE");
    let paths: Vec<_> = deletions.map(|request| request.path).collect();
    assert!(
        paths.len() == 1 && paths[0].ends_with("/messages/@original"),
        "{paths:?}"
    );
}

/// What Discord does with a follow-up that asks to be private after a public deferral.
#[tokio::test]
async fn the_first_follow_up_is_as_visible_as_the_deferral() {
    let room = Room::new().await;
    room.on_command(|command| async move {
        command.defer(true, true).await?;
        command.follow_up(Body::text("first"), false, None).await?;
        command.follow_up(Body::text("second"), false, None).await?;
        Ok(())
    });
    room.alice_asks();
    room.discord.nth(2).await;
    let seen: Vec<_> = room
        .discord
        .sent()
        .into_iter()
        .map(|sent| (sent.content, sent.ephemeral))
        .collect();
    assert_eq!(
        seen,
        [("first".to_owned(), true), ("second".to_owned(), false)]
    );
}

#[tokio::test]
async fn the_askers_confirm_counts_once() {
    let (confirm, confirmed) = noting("Created.".to_owned());
    let (room, prompt) = asked_to_confirm(confirm).await;
    room.discord.press(ALICE, &prompt, "Confirm");
    let edit = room.discord.nth(2).await;
    assert_eq!((edit.via, edit.message_id), (Via::Edit, prompt.message_id));
    assert_eq!(edit.content, "Created.");
    assert_eq!(edit.disabled.len(), 2);

    for label in ["Confirm", "Cancel"] {
        room.discord.press(ALICE, &prompt, label);
    }
    room.stays_at(2).await;
    assert_eq!(confirmed.get(), [proposal()]);
}

#[tokio::test]
async fn somebody_elses_press_is_refused_privately_and_changes_nothing() {
    let (confirm, confirmed) = noting("Created.".to_owned());
    let (room, prompt) = asked_to_confirm(confirm).await;
    for label in ["Confirm", "Cancel"] {
        room.discord.press(BOB, &prompt, label);
    }
    room.discord.nth(3).await;
    for refusal in &room.discord.sent()[1..] {
        assert_eq!(
            refusal.content,
            "Only the person who asked can confirm this."
        );
        assert!(refusal.ephemeral && refusal.via == Via::Response);
    }
    assert!(confirmed.get().is_empty());

    // Alice can still answer.
    room.discord.press(ALICE, &prompt, "Cancel");
    assert_eq!(
        room.discord.nth(4).await.content,
        "Cancelled. Nothing was created."
    );
    assert!(confirmed.get().is_empty());
}

#[tokio::test]
async fn a_failed_confirmation_is_answered() {
    let (room, prompt) = asked_to_confirm(call(|_| async { anyhow::bail!("no database") })).await;
    room.discord.press(ALICE, &prompt, "Confirm");
    let note = "I couldn't create those just now. Nothing was saved; ask again in a moment.";
    assert_eq!(room.discord.nth(2).await.content, note);
}

/// It loses its buttons, and a press that crossed the change on its way creates nothing.
#[tokio::test]
async fn an_expired_prompt_answers_no_press() {
    let (confirm, confirmed) = noting(String::new());
    let (room, prompt) = asked_to_confirm(confirm).await;
    room.expires(&prompt, CONFIRM_WINDOW).await;
    let edit = room.discord.nth(2).await;
    assert!(
        edit.content.starts_with("This request timed out"),
        "{}",
        edit.content
    );
    assert_eq!(edit.disabled.len(), 2);
    room.is_connected().await;
    room.discord.press(ALICE, &prompt, "Confirm");
    room.stays_at(2).await;
    assert!(confirmed.get().is_empty());
}

// --- a suggestion written as a message ------------------------------------------------------

struct Proposed {
    room: Room,
    prompt: Sent,
    recorded: Arc<Shared<Vec<()>>>,
    answered: Arc<Shared<Vec<()>>>,
    notified: Arc<Shared<Vec<(i64, bool)>>>,
}

async fn proposed() -> Proposed {
    let room = Room::new().await;
    let (record, recorded) = noting(SubmitResult::Recorded {
        request_id: Some(12),
    });
    let (answer, answered) = noting(());
    let (set_notify, notified) = noting(true);
    let actions = ProposalActions {
        record,
        answer,
        set_notify,
        daily_limit: 5,
    };
    let view = SuggestionProposalView::new(ALICE, Language::English, actions);
    let body = Body::text("Is this a suggestion?");
    let posted = room
        .client
        .outbox()
        .send(GENERAL, body, Some(view.clone()))
        .await
        .unwrap();
    view.sent_as(posted);
    let prompt = room.discord.nth(1).await;
    Proposed {
        room,
        prompt,
        recorded,
        answered,
        notified,
    }
}

#[tokio::test]
async fn recording_a_suggestion_asks_about_news_on_the_same_message() {
    let Proposed {
        room,
        prompt,
        recorded,
        answered,
        notified,
    } = proposed().await;
    room.discord.press(ALICE, &prompt, "Record suggestion");
    let asked = room.discord.nth(2).await;
    assert_eq!(
        (asked.message_id, asked.labels()),
        (prompt.message_id, vec!["Yes", "No"])
    );
    assert!(asked.content.contains("#12"));
    room.discord.press(ALICE, &asked, "Yes");
    let settled = room.discord.nth(3).await;
    assert_eq!(
        (settled.message_id, settled.disabled.len()),
        (prompt.message_id, 2)
    );
    assert_eq!(recorded.get().len(), 1);
    assert_eq!(notified.get(), [(12, true)]);
    assert!(answered.get().is_empty());
}

/// No answer to the second question is No, said on the message.
#[tokio::test]
async fn an_unanswered_question_about_news_expires_on_the_message() {
    let Proposed {
        room,
        prompt,
        notified,
        ..
    } = proposed().await;
    room.discord.press(ALICE, &prompt, "Record suggestion");
    let watched =
        || (room.client.views().timeout_on(prompt.message_id) == Some(NOTIFY_WINDOW)).then_some(());
    until(watched).await;
    room.expires(&prompt, NOTIFY_WINDOW).await;
    let settled = room.discord.nth(3).await;
    assert_eq!(
        (settled.message_id, settled.disabled.len()),
        (prompt.message_id, 2)
    );
    assert!(notified.get().is_empty());
}

#[tokio::test]
async fn a_message_that_was_no_suggestion_is_answered() {
    let Proposed {
        room,
        prompt,
        recorded,
        answered,
        ..
    } = proposed().await;
    room.discord.press(ALICE, &prompt, "No, answer it");
    let note = "Not recorded. Here's the answer instead.";
    assert_eq!(room.discord.nth(2).await.content, note);
    until(|| (answered.get().len() == 1).then_some(())).await;
    assert!(recorded.get().is_empty());
}

#[tokio::test]
async fn an_unanswered_proposal_is_answered_as_a_question() {
    let Proposed {
        room,
        recorded,
        answered,
        ..
    } = proposed().await;
    pass(PROPOSAL_WINDOW + Duration::from_secs(1)).await;
    let note = "No answer, so I didn't record it. Here's the answer instead.";
    assert_eq!(room.discord.nth(2).await.content, note);
    until(|| (answered.get().len() == 1).then_some(())).await;
    assert!(recorded.get().is_empty());
}

// --- the report about a person ---------------------------------------------------------------

const RETENTION: RetentionFacts = RetentionFacts {
    tracing: true,
    trace_retention_days: 90,
    memory_retention_days: 30,
    backup_retention_days: None,
};

struct Private {
    room: Room,
    report: Sent,
    erased: Arc<Shared<Vec<ErasureMode>>>,
}

/// Alice used `/privacy` in a channel.
async fn a_private_report(erase: Option<Call<ErasureMode, ()>>) -> Private {
    let room = Room::new().await;
    let erased = Arc::<Shared<Vec<ErasureMode>>>::default();
    let notes = erased.clone();
    let erase = call(move |mode| {
        notes.lock().push(mode);
        let instead = erase.clone();
        async move {
            if let Some(instead) = instead {
                instead(mode).await?;
            }
            Ok(done(mode))
        }
    });
    let offer = EraseOffer {
        erase,
        retention: RETENTION,
        archiving: true,
    };
    room.on_command(move |command| {
        let details = call(|()| async {
            let inventory = Inventory {
                known: true,
                recent_questions: vec!["when is the launch?".to_owned()],
                ..Inventory::default()
            };
            Ok(PrivacyReport {
                inventory,
                retention: RETENTION,
            })
        });
        let offer = offer.clone();
        async move {
            command.defer(true, true).await?;
            let view = PrivacyView::with_details(ALICE, Language::English, details, Some(offer));
            command
                .follow_up(Body::text("Counts only."), true, Some(view))
                .await?;
            Ok(())
        }
    });
    room.alice_asks();
    let report = room.discord.nth(1).await;
    assert_eq!(
        report.labels(),
        ["Send me the details", "Delete everything…"]
    );
    Private {
        room,
        report,
        erased,
    }
}

#[tokio::test]
async fn the_details_go_to_a_direct_message_and_only_their_button_is_spent() {
    let Private {
        room,
        report,
        erased,
    } = a_private_report(None).await;
    room.discord.press(ALICE, &report, "Send me the details");
    let note = room
        .discord
        .until("the note", |wire| {
            wire.sent()
                .into_iter()
                .find(|s| s.via == Via::FollowUp && s.message_id != report.message_id)
        })
        .await;
    assert!(note.ephemeral);

    let sent = room.discord.sent();
    let direct = room.discord.direct_channel(ALICE);
    let (private, public): (Vec<_>, Vec<_>) =
        sent.iter().partition(|sent| sent.channel_id == direct);
    assert!(
        private
            .iter()
            .any(|sent| sent.text().contains("when is the launch?"))
    );
    assert!(
        public
            .iter()
            .all(|sent| !sent.text().contains("when is the launch?"))
    );

    let edit = public.iter().find(|sent| sent.via == Via::Edit).unwrap();
    assert_eq!(edit.message_id, report.message_id);
    assert_eq!(edit.disabled, ["Send me the details".to_owned()].into());
    // [Delete everything…] beside it stays live.
    room.discord.press(ALICE, &report, "Delete everything…");
    let count = sent.len();
    let choice = room.discord.nth(count + 1).await;
    assert_eq!(
        choice.labels(),
        [
            "Delete everything",
            "Delete everything and stop archiving me"
        ]
    );
    assert!(erased.get().is_empty(), "the choice deletes nothing");
}

#[tokio::test]
async fn details_nobody_can_receive_say_how_to_get_them() {
    let Private { room, report, .. } = a_private_report(None).await;
    room.discord.fail_next("POST", "/users/@me/channels", 403);
    room.discord.press(ALICE, &report, "Send me the details");
    let note = room.discord.nth(2).await;
    assert_eq!(
        note.content,
        "I couldn't message you. Open a direct message with me and use `/privacy` there."
    );
    assert!(note.ephemeral);
    // The button stays, to try again.
    room.discord.press(ALICE, &report, "Send me the details");
    let direct = room.discord.direct_channel(ALICE);
    let arrived = |wire: &DiscordWire| wire.sent().into_iter().find(|s| s.channel_id == direct);
    room.discord.until("the details", arrived).await;
}

/// Presses through to the form that asks for the word.
async fn asked_for_the_word(room: &Room, report: &Sent, label: &str) -> wire::ShownForm {
    room.discord.press(ALICE, report, "Delete everything…");
    let choice = room.discord.nth(2).await;
    assert!(choice.ephemeral);
    room.discord.press(BOB, &choice, label);
    let refusal = room.discord.nth(3).await;
    assert_eq!(
        refusal.content,
        "Only the person who asked can get these details."
    );
    room.discord.press(ALICE, &choice, label);
    room.discord.form().await
}

#[tokio::test]
async fn only_the_word_typed_exactly_deletes_and_only_once() {
    let Private {
        room,
        report,
        erased,
    } = a_private_report(None).await;
    let leave = "Delete everything and stop archiving me";
    let mut form = asked_for_the_word(&room, &report, leave).await;
    assert_eq!(form.label, "Type DELETE to confirm");

    for (count, wrong) in (4..).zip(["delete", "", "DELETE it"]) {
        room.discord.submit(ALICE, GENERAL, &form, wrong);
        let note = room.discord.nth(count).await;
        assert_eq!(
            note.content, "That wasn't DELETE, so nothing was deleted.",
            "{wrong:?}"
        );
        assert!(note.ephemeral);
        assert!(erased.get().is_empty(), "{wrong:?}");
        // Discord closes the form, and the button opens another.
        let choice = room.discord.sent()[1].clone();
        room.discord.press(ALICE, &choice, leave);
        let another = |wire: &DiscordWire| wire.forms().get(count - 3).cloned();
        form = room.discord.until("another form", another).await;
    }
    room.discord.submit(ALICE, GENERAL, &form, "  DELETE ");
    let reply = room.discord.nth(7).await;
    assert!(reply.content.starts_with("Done. I deleted:") && reply.ephemeral);
    assert!(reply.content.contains("stopped archiving your messages"));

    // Neither the form nor the buttons that led to it do it again.
    room.discord.submit(ALICE, GENERAL, &form, "DELETE");
    let choice = room.discord.sent()[1].clone();
    room.discord.press(ALICE, &choice, "Delete everything");
    room.stays_at(7).await;
    assert_eq!(erased.get(), [ErasureMode::EraseAndOptOut]);
}

#[tokio::test]
async fn an_erasure_that_fails_partway_says_it_will_be_finished() {
    let failing = call(|_| async { anyhow::bail!("the store is gone") });
    let Private { room, report, .. } = a_private_report(Some(failing)).await;
    let form = asked_for_the_word(&room, &report, "Delete everything").await;
    room.discord.submit(ALICE, GENERAL, &form, "DELETE");
    let note = room.discord.nth(4).await;
    assert!(
        note.content.starts_with("Something went wrong partway."),
        "{}",
        note.content
    );
    assert!(note.ephemeral);
}

/// Every press of its owner starts the time again, as in discord.py.
#[tokio::test]
async fn a_press_keeps_a_view_alive() {
    let Private { room, report, .. } = a_private_report(None).await;
    let almost = DETAILS_WINDOW - Duration::from_secs(20);
    for count in 2..4 {
        until(|| room.client.views().timeout_on(report.message_id)).await;
        pass(almost).await;
        room.is_connected().await;
        room.discord.press(ALICE, &report, "Delete everything…");
        room.discord.nth(count).await;
    }
    room.expires(&report, DETAILS_WINDOW).await;
    room.is_connected().await;
    room.discord.press(ALICE, &report, "Delete everything…");
    room.stays_at(3).await;
}

// --- an account --------------------------------------------------------------------------------

fn accounts() -> (Arc<AccountService>, Arc<RecordingProvisioner>) {
    let provisioner = Arc::new(RecordingProvisioner::default());
    let store = Arc::new(FakeAccountStore::default());
    let facts = Arc::new(FakeFactStore::default());
    let url = "https://admin.example.com";
    let service = AccountService::new(store, provisioner.clone(), facts, &[b'k'; 32], url);
    (Arc::new(service), provisioner)
}

/// Alice asked for an account in a channel and has no address saved: the whole way to the link.
#[tokio::test]
async fn an_account_is_asked_for_only_after_consent_to_the_exact_values() {
    let room = Room::new().await;
    let (accounts, provisioner) = accounts();
    let service = accounts.clone();
    room.on_command(move |command| {
        let accounts = service.clone();
        async move {
            command.defer(true, true).await?;
            create_account(&command, &accounts, Language::English).await
        }
    });
    room.alice_asks();
    room.discord.nth(2).await;
    let sent = room.discord.sent();
    let direct = room.discord.direct_channel(ALICE);
    assert_eq!((sent[0].via, sent[0].channel_id), (Via::Dm, direct));
    assert_eq!(
        sent[1].content,
        "I'll continue in a direct message: check your DMs."
    );
    assert!(sent[1].ephemeral && sent[1].channel_id == GENERAL);

    room.discord.press(ALICE, &sent[0], "Enter email");
    let form = room.discord.form().await;
    room.discord.submit(ALICE, direct, &form, "not an address");
    let refusal = "That doesn't look like an email address, so nothing was sent.";
    assert_eq!(room.discord.nth(3).await.content, refusal);

    room.discord.press(ALICE, &sent[0], "Enter email");
    room.discord
        .until("another form", |wire| {
            (wire.forms().len() == 2).then_some(())
        })
        .await;
    let form = room.discord.form().await;
    room.discord
        .submit(ALICE, direct, &form, "alice@example.com");
    let consent = room.discord.nth(4).await;
    assert!(
        consent.content.contains("• Email: alice@example.com"),
        "{}",
        consent.content
    );
    assert_eq!(consent.labels(), ["Confirm", "Cancel"]);
    assert!(
        provisioner.sent.get().is_empty(),
        "nothing is sent before the consent"
    );

    room.discord.press(ALICE, &consent, "Confirm");
    room.discord.nth(6).await;
    let sent = room.discord.sent();
    assert_eq!(
        (sent[4].via, sent[4].message_id),
        (Via::Edit, consent.message_id)
    );
    assert!(sent[4].labels().is_empty(), "the buttons go");
    assert_eq!(sent[5].labels(), ["Link my account"]);
    let requests = provisioner.sent.get();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].email, "alice@example.com");

    room.discord.press(ALICE, &sent[5], "Link my account");
    let link = room.discord.nth(7).await;
    assert!(
        link.content
            .contains("https://admin.example.com/link?code="),
        "{}",
        link.content
    );
    assert_eq!(link.channel_id, direct);
}

/// The link is for one person, and a channel is not where it is said.
#[tokio::test]
async fn a_sign_in_link_never_appears_in_a_channel() {
    let room = Room::new().await;
    let (accounts, _) = accounts();
    let draft = accounts
        .draft(&person(ALICE), "alice", Language::English)
        .await
        .unwrap();
    let draft = draft.with_email("alice@example.com").unwrap();
    accounts.confirm(&person(ALICE), &draft).await.unwrap();
    room.on_command(move |command| {
        let accounts = accounts.clone();
        async move {
            command.defer(true, true).await?;
            send_link(&command, &accounts, Language::English).await
        }
    });
    room.alice_asks();
    room.discord.nth(2).await;
    for sent in room.discord.sent() {
        let private = sent.channel_id == room.discord.direct_channel(ALICE);
        assert_eq!(sent.content.contains("/link?code="), private, "{sent:?}");
    }
    room.discord.fail_next(
        "POST",
        &format!("/channels/{}/messages", room.discord.direct_channel(ALICE)),
        403,
    );
    room.alice_asks();
    let note = room.discord.nth(3).await;
    assert!(
        note.content
            .starts_with("I couldn't send you a direct message.")
    );
    assert!(note.ephemeral && !note.content.contains("code="));
    // In a direct message the link is the reply itself.
    room.alice_asks_directly();
    assert!(room.discord.nth(4).await.content.contains("/link?code="));
}

#[tokio::test]
async fn a_provider_that_is_away_is_said_so() {
    let room = Room::new().await;
    let (accounts, provisioner) = accounts();
    provisioner
        .refusal
        .set(Some(ProvisioningFailed::Unavailable("503".to_owned())));
    let draft = accounts
        .draft(&person(ALICE), "alice", Language::English)
        .await
        .unwrap();
    let draft = draft.with_email("alice@example.com").unwrap();
    room.on_command(move |command| {
        let (accounts, draft) = (accounts.clone(), draft.clone());
        async move {
            command.defer(false, true).await?;
            let shown = cyberfriend_adapters::discord::accounts::consent_message(
                command.user_id(),
                draft,
                accounts,
            );
            command
                .follow_up(Body::text(shown.0), false, Some(shown.1))
                .await?;
            Ok(())
        }
    });
    room.alice_asks_directly();
    let consent = room.discord.nth(1).await;
    room.discord.press(ALICE, &consent, "Confirm");
    let note = room.discord.nth(3).await;
    assert!(
        note.content
            .starts_with("CyberdyneAuth couldn't take the request right now.")
    );
    assert!(note.labels().is_empty(), "there is nothing to link yet");
}
