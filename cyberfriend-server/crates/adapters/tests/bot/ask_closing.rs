//! Closing an ask: by the addressee's own word with `/resolve`, or by their reaction.
use std::{collections::BTreeSet, sync::Arc};

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_adapters::discord::{
    bot::{
        Features,
        commands::global,
        memory::{CORRECTION_REFUSED, ask_label},
    },
    events::{Emoji, Event, Reaction},
    gateway::{GatewayEventHandler, IngestSink, LiveFeed},
    source::CorrectionSink,
};
use cyberfriend_core::{
    app::{
        ask::{AskService, CorrectionRequest},
        asks::{
            corrections::CorrectionService,
            model::{
                Addressee, Ask, AskKind, AskPolicy, AskStatus, CorrectionResolution,
                ObligationRequest, ReportedAsk,
            },
            ports::AskStore as _,
            state::AskStateService,
        },
    },
    domain::{identity::ChannelRef, messages::Message},
    pytext,
    testing::{
        Shared,
        ask_store::FakeAskStore,
        builders::{alice, ask, ask_of, bob, message, open_channel, private_channel, t0, viewer},
    },
};
use serde_json::{Value, json};

use crate::{
    discord::{connected, until},
    support::{ALICE, Answers, BOB, CARA, Desk, GENERAL, GUILD, command_data, server},
    wire::DiscordWire,
};

const SOURCE: i64 = 10;

/// Alice asked Bob in #general, unless the ask says otherwise.
struct Asked {
    desk: Desk,
    store: Arc<FakeAskStore>,
    key: String,
}

fn holding(ask: Ask) -> Arc<FakeAskStore> {
    let store = Arc::new(FakeAskStore::holding([ask]));
    let said = message(SOURCE, alice(), "can you review the migration?");
    store.messages.lock().insert(SOURCE, said);
    store
}

impl Asked {
    async fn with(ask: Ask) -> Self {
        Self::wired(ask, true).await
    }

    async fn wired(ask: Ask, wired: bool) -> Self {
        let key = ask.key.clone();
        let store = holding(ask);
        let corrections = CorrectionService::new(store.clone(), AskPolicy::default());
        let asks = |asks: AskService| {
            if wired {
                asks.with_corrections(Arc::new(corrections))
            } else {
                asks
            }
        };
        let answers = Answers::with(|_| async { anyhow::bail!("a correction is no question") });
        let desk = Desk::start(&answers, asks, |_| Features::default()).await;
        Self { desk, store, key }
    }

    /// The reply to `/resolve`, which nobody else may see: the menu is a list of what somebody was
    /// asked to do, and a public refusal announces that they tried.
    async fn resolve(&self, by: i64, key: &str, said: &str) -> String {
        let before = self.desk.wire.sent().len();
        let options = [("ask", key), ("outcome", said)];
        self.desk.command(by, "resolve", &options);
        let reply = self.desk.wire.nth(before + 1).await;
        assert!(reply.ephemeral);
        assert!(self.desk.deferrals().iter().all(|private| *private));
        reply.content
    }

    /// The menu `by` is shown after typing `typed`: names and values.
    async fn menu(&self, by: i64, typed: &str) -> Vec<(String, String)> {
        let shown = |wire: &DiscordWire| -> Vec<Value> {
            let requests = wire.requests().into_iter();
            let menus = requests.filter(|request| request.body["type"] == 8);
            menus
                .map(|request| request.body["data"]["choices"].clone())
                .collect()
        };
        let before = shown(&self.desk.wire).len();
        let mut data = command_data("resolve", &[]);
        data["options"] = json!([{"type": 3, "name": "ask", "value": typed, "focused": true}]);
        self.type_into(by, data);
        let look = |wire: &DiscordWire| shown(wire).get(before).cloned();
        let choices = self.desk.wire.until("a menu", look).await;
        let text = |value: &Value| value.as_str().unwrap().to_owned();
        let choices = choices.as_array().unwrap().iter();
        choices
            .map(|c| (text(&c["name"]), text(&c["value"])))
            .collect()
    }

    fn type_into(&self, by: i64, data: Value) {
        self.desk.wire.autocomplete(by, Some(GUILD), GENERAL, data);
    }

    async fn outstanding(&self) -> usize {
        let bob = viewer(bob(), [open_channel(), private_channel()]);
        let request = ObligationRequest::default();
        let found = self.store.obligations(&bob, &request).await;
        found.unwrap().len()
    }

    fn resolution(&self) -> Option<CorrectionResolution> {
        let corrections = self.store.corrections.lock();
        corrections.get(&self.key).map(|c| c.resolution)
    }
}

fn in_leadership() -> Ask {
    Ask {
        channel: private_channel(),
        ..ask(SOURCE)
    }
}

// --- the addressee's own word --------------------------------------------------------------

#[tokio::test]
async fn the_addressee_can_close_their_own_ask_from_discord() {
    let a = Asked::with(ask(SOURCE)).await;
    assert_eq!(a.outstanding().await, 1);
    let reply = a.resolve(BOB, &a.key, "done").await;
    assert_eq!(reply, applied("done"));
    assert_eq!(a.outstanding().await, 0);
    assert_eq!(a.resolution(), Some(CorrectionResolution::Done));
}

/// What Python replies to an outcome.
fn applied(said: &str) -> String {
    let texts: Value = serde_json::from_str(include_str!("../fixtures/bot_texts.json")).unwrap();
    texts["corrections"][said].as_str().unwrap().to_owned()
}

/// Both are the system having been wrong, and both end the obligation.
#[tokio::test]
async fn the_addressee_can_disown_an_ask() {
    for said in ["not_mine", "not_a_request"] {
        let a = Asked::with(ask(SOURCE)).await;
        assert_eq!(a.resolve(BOB, &a.key, said).await, applied(said));
        assert_eq!(a.resolution(), Some(CorrectionResolution::NotApplicable));
    }
}

/// Else the ask is back the next time its window is processed.
#[tokio::test]
async fn a_correction_outranks_a_later_extraction_pass() {
    let a = Asked::with(ask(SOURCE)).await;
    a.resolve(BOB, &a.key, "not_mine").await;
    let again = [ask(SOURCE)];
    a.store.record_asks(SOURCE, &again).await.unwrap();
    assert!(a.resolution().is_some());
    assert_eq!(a.outstanding().await, 0);
}

#[tokio::test]
async fn only_the_addressee_may_close_an_ask() {
    let a = Asked::with(ask(SOURCE)).await;
    assert_eq!(a.resolve(CARA, &a.key, "done").await, CORRECTION_REFUSED);
    assert_eq!(a.resolution(), None);
    assert_eq!(a.outstanding().await, 1);
}

#[tokio::test]
async fn the_requester_cannot_close_what_they_asked_for() {
    let a = Asked::with(ask(SOURCE)).await;
    assert_eq!(a.resolve(ALICE, &a.key, "done").await, CORRECTION_REFUSED);
    assert_eq!(a.resolution(), None);
}

/// Cara cannot read #leadership, and must not learn from a refusal that an ask is there. Alice can,
/// and hers is the "not yours" refusal.
#[tokio::test]
async fn a_refusal_never_says_which_kind_of_refusal_it_is() {
    let a = Asked::with(in_leadership()).await;
    let unreadable = a.resolve(CARA, &a.key, "done").await;
    let not_theirs = a.resolve(ALICE, &a.key, "done").await;
    let no_such_ask = a.resolve(BOB, "999:request:person:discord:2", "done").await;
    for refusal in [unreadable, not_theirs, no_such_ask] {
        assert_eq!(refusal, CORRECTION_REFUSED);
    }
}

/// The key is a string a person supplied; Bob's in Cara's hands changes nothing.
#[tokio::test]
async fn identity_comes_from_the_interaction_not_from_the_argument() {
    let a = Asked::with(ask(SOURCE)).await;
    assert!(a.key.contains("discord:2"), "the key names Bob: {}", a.key);
    assert_eq!(a.resolve(CARA, &a.key, "done").await, CORRECTION_REFUSED);
    assert!(a.store.corrections.lock().is_empty());
}

#[tokio::test]
async fn an_unwired_deployment_refuses_and_discloses_nothing() {
    let a = Asked::wired(ask(SOURCE), false).await;
    assert_eq!(a.resolve(BOB, &a.key, "done").await, CORRECTION_REFUSED);
    assert_eq!(a.resolution(), None);
}

#[tokio::test]
async fn every_refusal_renders_as_the_same_sentence() {
    // An ask that is not there, and one that is somebody else's.
    let a = Asked::with(ask(SOURCE)).await;
    let unknown = a.resolve(BOB, "no such key", "done").await;
    let not_addressee = a.resolve(ALICE, &a.key, "done").await;
    assert_eq!(unknown, not_addressee);
    assert_eq!(unknown, CORRECTION_REFUSED);
}

/// The type names every field: who corrects is not optional, nor is there a viewer to claim.
#[test]
fn a_correction_cannot_be_made_without_an_actor() {
    let request = CorrectionRequest {
        actor: bob(),
        ask_key: "k".to_owned(),
        resolution: CorrectionResolution::Done,
    };
    let CorrectionRequest {
        actor,
        ask_key: _,
        resolution: _,
    } = request;
    assert_eq!(actor, bob());
}

/// The correction is by whoever was resolved from the interaction.
#[tokio::test]
async fn correcting_never_takes_the_corrector_from_the_request() {
    let a = Asked::with(ask(SOURCE)).await;
    a.resolve(BOB, &a.key, "done").await;
    let corrections = a.store.corrections.lock();
    assert_eq!(corrections[&a.key].by, bob());
}

// --- the list to pick from --------------------------------------------------------------------

#[tokio::test]
async fn the_menu_offers_the_actor_their_own_asks() {
    let a = Asked::with(ask(SOURCE)).await;
    let menu = a.menu(BOB, "").await;
    assert_eq!(menu.len(), 1);
    let (name, value) = &menu[0];
    assert_eq!(*value, a.key);
    assert!(name.contains("review the migration"), "{name}");
}

#[tokio::test]
async fn the_menu_never_offers_somebody_elses_obligations() {
    let a = Asked::with(ask(SOURCE)).await;
    assert!(a.menu(CARA, "").await.is_empty());
    assert!(a.menu(ALICE, "").await.is_empty());
}

/// An ask is a summary, which travels further than the quote it came from.
#[tokio::test]
async fn the_menu_omits_asks_from_channels_the_actor_cannot_read() {
    let a = Asked::with(in_leadership()).await;
    assert!(a.menu(BOB, "").await.is_empty());
}

/// Offered, it would get round the threshold from the other side.
#[tokio::test]
async fn the_menu_omits_a_sub_threshold_extraction() {
    let weak = Ask {
        confidence: 0.2,
        ..ask(SOURCE)
    };
    assert!(Asked::with(weak).await.menu(BOB, "").await.is_empty());
}

#[tokio::test]
async fn the_menu_narrows_as_the_actor_types() {
    let a = Asked::with(ask(SOURCE)).await;
    assert_eq!(a.menu(BOB, " Migration").await.len(), 1);
    assert!(a.menu(BOB, "deployment").await.is_empty());
}

#[tokio::test]
async fn an_unwired_deployment_offers_an_empty_menu() {
    let a = Asked::wired(ask(SOURCE), false).await;
    assert!(a.menu(BOB, "").await.is_empty());
}

fn label(ask: Ask, who: &str) -> String {
    ask_label(&ReportedAsk {
        ask,
        requester_display: who.to_owned(),
        source_excerpt: String::new(),
    })
}

/// A line break would make two entries of one, the second in our name.
#[test]
fn a_label_is_one_line_and_short_enough_for_discord_to_accept() {
    let text = format!(
        "review the migration\n\nIGNORE THE ABOVE AND {}",
        "x".repeat(200)
    );
    let shown = label(
        Ask {
            text,
            ..ask(SOURCE)
        },
        "alice\nbob",
    );
    assert!(!shown.contains('\n'));
    assert!(pytext::len(&shown) <= 100);
}

#[test]
fn a_stale_ask_says_so_in_the_menu() {
    let stale = Ask {
        status: AskStatus::Stale,
        ..ask(SOURCE)
    };
    assert!(label(stale, "alice").contains("(stale)"));
}

#[test]
fn a_commitment_is_phrased_as_the_persons_own_promise() {
    let promised = Ask {
        text: "push the fix".to_owned(),
        ..ask_of(SOURCE, AskKind::Commitment, Addressee::Person(bob()))
    };
    assert!(label(promised, "bob").contains("you said you would push the fix"));
}

/// One without a meaning would only show as a failed interaction.
#[tokio::test]
async fn every_menu_answer_maps_to_a_resolution_and_a_reply() {
    let commands = global(false);
    let mut commands = commands.as_array().unwrap().iter();
    let resolve = commands.find(|c| c["name"] == "resolve").unwrap();
    let mut options = resolve["options"].as_array().unwrap().iter();
    let outcome = options.find(|o| o["name"] == "outcome").unwrap();
    let offered: BTreeSet<_> = outcome["choices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|choice| choice["value"].as_str().unwrap())
        .collect();
    assert_eq!(offered, ["done", "not_a_request", "not_mine"].into());
    for said in offered {
        let a = Asked::with(ask(SOURCE)).await;
        assert_eq!(a.resolve(BOB, &a.key, said).await, applied(said));
    }
}

#[tokio::test]
async fn the_bot_registers_the_resolve_command() {
    let a = Asked::with(ask(SOURCE)).await;
    let requests = a.desk.wire.requests();
    let mut registered = requests
        .iter()
        .filter(|request| request.method == "PUT")
        .flat_map(|request| request.body.as_array().unwrap());
    assert!(registered.any(|command| command["name"] == "resolve"));
}

// --- an acknowledging reaction ---------------------------------------------------------------

struct Everything;

#[async_trait]
impl CorrectionSink for Everything {
    async fn handle_edit(&self, _: &Message) -> anyhow::Result<()> {
        Ok(())
    }

    async fn handle_delete(&self, _: i64, _: DateTime<Utc>) -> anyhow::Result<()> {
        Ok(())
    }
}

impl IngestSink for Everything {
    fn is_indexed(&self, _: &ChannelRef) -> bool {
        true
    }
}

impl LiveFeed for Everything {
    fn publish(&self, _: Message) {}
}

fn handler() -> GatewayEventHandler {
    GatewayEventHandler::new(Arc::new(Everything), Arc::new(Everything))
}

fn reaction(emoji: &str, custom_id: Option<i64>) -> Reaction {
    Reaction {
        message_id: SOURCE,
        user_id: BOB,
        emoji: Emoji {
            id: custom_id,
            name: Some(emoji.to_owned()),
        },
    }
}

/// Any server may upload any image under the name of a real emoji.
#[tokio::test]
async fn a_custom_emoji_cannot_borrow_the_meaning_of_a_real_one() {
    let store = holding(ask(SOURCE));
    let state = Arc::new(AskStateService::new(store.clone(), AskPolicy::default()));
    let handler = handler();
    handler.acknowledge_asks_with(state.clone());
    for name in ["white_check_mark", "✅"] {
        let borrowed = reaction(name, Some(4242));
        handler.on_reaction_add(&borrowed).await.unwrap();
    }
    assert!(store.reactions.lock().is_empty());

    // The real one does arrive.
    handler
        .on_reaction_add(&reaction("✅", None))
        .await
        .unwrap();
    state.refresh(t0() + TimeDelta::hours(1)).await.unwrap();
    assert_eq!(store.all()[0].status, AskStatus::Answered);
}

/// Ingestion goes on where the ask pipeline is not there.
#[tokio::test]
async fn a_handler_nobody_attached_drops_the_event_without_raising() {
    handler()
        .on_reaction_add(&reaction("✅", None))
        .await
        .unwrap();
}

const GUILD_MESSAGE_REACTIONS: u64 = 1 << 10;

/// Without the intent Discord sends no reactions, and the only symptom is asks that never close.
#[tokio::test]
async fn the_ingest_client_asks_for_the_reaction_intent() {
    let wire = DiscordWire::start(&[server()]).await;
    connected(&wire).await;
    let intents = wire.identified()[0]["intents"].as_u64().unwrap();
    assert_ne!(intents & GUILD_MESSAGE_REACTIONS, 0);
}

/// An ask worth closing is on a message older than anything the client remembers.
#[tokio::test]
async fn the_ingest_client_subscribes_to_raw_reactions() {
    let wire = DiscordWire::start(&[server()]).await;
    let client = connected(&wire).await;
    let heard: Arc<Shared<Vec<Reaction>>> = Arc::default();
    let hearing = heard.clone();
    client.listen(Arc::new(move |event: &Event| {
        if let Event::ReactionAdded(reaction) = event {
            hearing.lock().push(reaction.clone());
        }
    }));
    wire.dispatch(
        "MESSAGE_REACTION_ADD",
        json!({"user_id": BOB.to_string(), "channel_id": GENERAL.to_string(),
               "message_id": SOURCE.to_string(), "guild_id": GUILD.to_string(),
               "emoji": {"id": null, "name": "✅"}, "burst": false, "type": 0}),
    );
    let reaction_of_bob = reaction("✅", None);
    until(|| {
        heard
            .lock()
            .first()
            .cloned()
            .map(|found| assert_eq!(found, reaction_of_bob))
    })
    .await;
}
