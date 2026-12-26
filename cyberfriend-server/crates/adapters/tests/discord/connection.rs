//! What discord.py did for us without being asked: the session and its members, what is cached,
//! paging, retries, and never mentioning anybody.
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use cyberfriend_adapters::discord::{
    client::{Client, Connection, ConnectionError, full_intents, permission_intents},
    events::Event,
    outbound::{Body, Button, ButtonStyle, Embed},
    rest::{BotToken, RestClient, RestError},
    source::to_message,
};
use serde_json::{Value, json};

use crate::{
    support::{
        GUILD, capture_logs, ch, connected, connection_to, ids, logged, offline, run, until,
    },
    wire::{self, DiscordWire, TOKEN, Via},
};

const GENERAL: i64 = 100;
const ALICE: i64 = 1;

fn the_guild(members: i64) -> Value {
    let members: Vec<_> = (1..=members)
        .map(|id| wire::member(id, "somebody", &[]))
        .collect();
    let general = wire::text_channel(GENERAL, "general", &[]);
    wire::guild(GUILD, wire::READ, &[], &[general], &members)
}

async fn discord() -> DiscordWire {
    DiscordWire::start(&[the_guild(2)]).await
}

/// The name of every event a client sees, with what it was about.
#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<String>>>);

impl Seen {
    fn by(client: &Client) -> Self {
        let seen = Self::default();
        let notes = seen.0.clone();
        client.listen(Arc::new(move |event: &Event| {
            notes.lock().unwrap().push(name(event))
        }));
        seen
    }

    fn all(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }

    fn count(&self, name: &str) -> usize {
        self.all()
            .iter()
            .filter(|seen| seen.as_str() == name)
            .count()
    }

    async fn sees(&self, name: &str) {
        until(|| (self.count(name) > 0).then_some(())).await;
    }
}

fn name(event: &Event) -> String {
    match event {
        Event::Ready { user, guilds } => format!("ready as {user} in {guilds}"),
        Event::Message(message) => format!("message {}", message.content),
        Event::MessageEdited(message) => format!("edited {}", message.content),
        Event::AnyMessageEdited { after, before } => {
            format!("any edit {} from {before:?}", after.content)
        }
        Event::MessageDeleted(message) => format!("deleted {}", message.content),
        Event::AnyMessageDeleted { message_id, .. } => format!("any delete {message_id}"),
        other => format!("{other:?}"),
    }
}

const READY: &str = "ready as cyberfriend#0042 in 1";

/// A connected client, and what it has seen from the start.
async fn watched(discord: &DiscordWire) -> (Arc<Client>, Seen) {
    let client = Client::new(connection_to(discord)).unwrap();
    client.login().await.unwrap();
    let seen = Seen::by(&client);
    run(&client);
    (client, seen)
}

// --- the session ---------------------------------------------------------------------------

/// The list of members decides who receives an answer, so nothing is ready before all have come.
#[tokio::test]
async fn members_are_asked_for_and_complete_before_the_client_is_ready() {
    let discord = DiscordWire::start(&[the_guild(5)]).await;
    discord.withhold_members(2);
    let client = Client::new(connection_to(&discord)).unwrap();
    client.login().await.unwrap();
    let held = client.clone();
    let at_ready = Arc::new(Mutex::new(None));
    let noted = at_ready.clone();
    client.listen(Arc::new(move |event: &Event| {
        if matches!(event, Event::Ready { .. }) {
            *noted.lock().unwrap() = held.guild(GUILD).map(|guild| guild.members.len());
        }
    }));
    run(&client);

    assert_eq!(until(|| *at_ready.lock().unwrap()).await, 6);
    assert!(client.guild(GUILD).unwrap().members_complete);
    assert_eq!(discord.member_requests(), 1);
    assert_eq!(client.user_id(), Some(wire::BOT_ID));
}

#[tokio::test]
async fn a_session_asks_for_the_intents_it_was_given() {
    let discord = discord().await;
    connected(&discord).await;
    let [session] = discord.identified().try_into().unwrap();
    assert_eq!(session["intents"], json!(full_intents().bits()));
    // discord.py's default intents with the members, with and without the text of messages.
    assert_eq!(full_intents().bits(), 53_608_191);
    assert_eq!(permission_intents().bits(), 53_575_423);
}

/// A guild that Discord never describes holds nothing up, and nobody can read anything in it.
#[tokio::test]
async fn a_guild_that_never_arrives_does_not_hold_up_the_client() {
    let discord = discord().await;
    discord.stay_silent_about_guilds();
    let (client, seen) = watched(&discord).await;
    seen.sees(READY).await;
    assert!(client.guild(GUILD).is_none());
}

/// What was missed is replayed, and the guild stays as it was.
#[tokio::test]
async fn a_broken_connection_is_resumed_with_what_was_missed() {
    let discord = discord().await;
    let (client, seen) = watched(&discord).await;
    seen.sees(READY).await;

    discord.drop_connection(4000);
    discord.channel_message(GUILD, GENERAL, ALICE, "said while away");
    seen.sees("Resumed").await;

    let all = seen.all();
    let at = |name: &str| all.iter().position(|seen| seen == name).unwrap();
    assert!(at("Disconnected") < at("message said while away"));
    assert_eq!(discord.identified().len(), 1);
    assert_eq!(discord.resumed()[0]["session_id"], "session-1");
    assert_eq!(
        seen.count(READY),
        1,
        "a resumed session does not say that it is ready"
    );
    assert!(client.guild(GUILD).is_some());
}

#[tokio::test]
async fn a_session_that_cannot_be_resumed_starts_over() {
    let discord = discord().await;
    let (client, seen) = watched(&discord).await;
    seen.sees(READY).await;

    discord.forget_session();
    discord.drop_connection(4000);
    until(|| (seen.count(READY) == 2).then_some(())).await;

    assert_eq!(discord.identified().len(), 2);
    assert!(seen.count("Disconnected") >= 1);
    assert_eq!(client.guild(GUILD).unwrap().members.len(), 3);
}

#[tokio::test]
async fn a_refusal_for_good_ends_the_client() {
    let discord = discord().await;
    // The members intent is not switched on.
    discord.refuse_with(4014);
    let client = Client::new(connection_to(&discord)).unwrap();
    let refused = client.run().await.unwrap_err();
    assert!(
        matches!(refused, ConnectionError::Refused(4014)),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_closed_client_stops() {
    let discord = discord().await;
    let client = connected(&discord).await;
    client.close();
    // A second run of a client that was closed ends at once, as the first did.
    client.run().await.unwrap();
    discord
        .until("the end of the connection", |wire| {
            (!wire.is_connected()).then_some(())
        })
        .await;
}

#[tokio::test]
async fn a_wrong_token_fails_the_login() {
    let discord = discord().await;
    let token = BotToken::new("another");
    let client = Client::new(Connection {
        token,
        ..connection_to(&discord)
    })
    .unwrap();
    assert_eq!(client.login().await.unwrap_err().status(), Some(401));
    assert_eq!(discord.requests().len(), 1);
}

/// The bot's token opens everything it can read, and the token of an interaction answers in its name.
#[tokio::test]
async fn no_token_reaches_a_log_an_error_or_debug_output() {
    capture_logs();
    let discord = discord().await;
    let client = connected(&discord).await;
    let heard = Arc::new(Mutex::new(None));
    let noted = heard.clone();
    client.listen(Arc::new(move |event: &Event| {
        if let Event::Command(command) = event {
            *noted.lock().unwrap() = Some(command.clone());
        }
    }));
    discord.command(ALICE, Some(GUILD), GENERAL, json!({"name": "ask"}));
    let command = until(|| heard.lock().unwrap().clone()).await;
    let retry = json!({"retry_after": 0.01});
    discord.answer_next("POST", "/callback", 429, &[("via", "1.1 google")], retry);
    command.defer(false, true).await.unwrap();
    discord.fail_next("POST", "/webhooks", 400);
    let refused = command
        .follow_up(Body::text("x"), false, None)
        .await
        .unwrap_err();
    let posted = command
        .follow_up(Body::text("x"), false, None)
        .await
        .unwrap();
    client
        .outbox()
        .send(GENERAL, Body::text("x"), None)
        .await
        .unwrap();
    discord.drop_connection(4000);
    discord
        .until("a resumed session", |wire| wire.resumed().first().cloned())
        .await;

    let connection = connection_to(&discord);
    let gone = RestClient::new("http://127.0.0.1:9", BotToken::new(TOKEN)).unwrap();
    let unreachable = gone.current_user().await.unwrap_err();
    let printed = format!("{client:?} {connection:?} {command:?} {posted:?} {gone:?}");
    let errors = format!("{refused} {refused:?} {unreachable} {unreachable:?}");
    for (what, text) in [("logs", logged()), ("debug", printed), ("errors", errors)] {
        for secret in [TOKEN, "interaction-token"] {
            assert!(!text.contains(secret), "{secret} in {what}");
        }
    }
}

// --- the cache -------------------------------------------------------------------------------------

fn said(id: i64, content: &str) -> Value {
    let mut message = wire::message(id, GENERAL, &wire::user(ALICE, "alice"), content);
    message["guild_id"] = json!(GUILD.to_string());
    message
}

/// An edit of an older message is left to reconciliation; a deletion never is.
#[test]
fn edits_and_deletions_of_messages_from_before_the_start() {
    let client = offline();
    client.dispatch("GUILD_CREATE", the_guild(1));
    let seen = Seen::by(&client);
    client.dispatch("MESSAGE_CREATE", said(5, "first"));
    client.dispatch("MESSAGE_UPDATE", said(5, "second"));
    client.dispatch("MESSAGE_UPDATE", said(4, "older"));
    let gone = |id: &str| json!({"id": id, "channel_id": "100", "guild_id": GUILD.to_string()});
    client.dispatch("MESSAGE_DELETE", gone("5"));
    client.dispatch("MESSAGE_DELETE", gone("4"));
    assert_eq!(
        seen.all(),
        [
            "message first",
            "any edit second from Some(\"first\")",
            "edited second",
            "any edit older from None",
            "any delete 5",
            "deleted second",
            "any delete 4",
        ]
    );
}

#[test]
fn a_thousand_messages_are_remembered() {
    let client = offline();
    let seen = Seen::by(&client);
    for id in 1..=1001 {
        client.dispatch("MESSAGE_CREATE", said(id, "x"));
    }
    client.dispatch("MESSAGE_UPDATE", said(1, "forgotten"));
    client.dispatch("MESSAGE_UPDATE", said(2, "remembered"));
    assert_eq!(seen.count("edited forgotten"), 0);
    assert_eq!(seen.count("edited remembered"), 1);
}

/// Changes Discord reports about something it never described are no news of a change.
#[test]
fn updates_of_the_unknown_are_dropped() {
    let client = offline();
    client.dispatch("GUILD_CREATE", the_guild(1));
    let seen = Seen::by(&client);
    let in_guild = |mut data: Value| {
        data["guild_id"] = json!(GUILD.to_string());
        data
    };
    let admin = wire::role(70, "admin", 1 << 3, 1);
    client.dispatch("GUILD_ROLE_UPDATE", in_guild(json!({"role": admin})));
    client.dispatch(
        "CHANNEL_UPDATE",
        in_guild(wire::text_channel(300, "secret", &[])),
    );
    client.dispatch(
        "GUILD_MEMBER_UPDATE",
        in_guild(wire::member(9, "new", &[70])),
    );
    client.dispatch("GUILD_MEMBER_ADD", in_guild(wire::member(9, "new", &[70])));

    assert!(seen.all().is_empty());
    let guild = client.guild(GUILD).unwrap();
    assert!(!guild.roles.contains_key(&70) && !guild.channels.contains_key(&300));
    // Except that somebody unknown is kept.
    assert_eq!(guild.members[&9].roles, ids(&[70]));
}

/// The permissions of a guild we cannot be sure of are nobody's.
#[test]
fn a_guild_that_is_unavailable_or_unreadable_is_not_handed_out() {
    let id = json!(GUILD.to_string());
    for (kind, data) in [
        ("GUILD_DELETE", json!({"id": id, "unavailable": true})),
        ("GUILD_DELETE", json!({"id": id})),
        (
            "CHANNEL_UPDATE",
            json!({"guild_id": id, "id": "100", "type": 0, "name": 5}),
        ),
        (
            "GUILD_MEMBER_UPDATE",
            json!({"guild_id": id, "user": {"id": "1"}, "roles": "all"}),
        ),
        (
            "GUILD_ROLE_UPDATE",
            json!({"guild_id": id, "role": {"id": "7"}}),
        ),
        (
            "READY",
            json!({"user": wire::user(wire::BOT_ID, "bot"), "guilds": []}),
        ),
    ] {
        let client = offline();
        client.dispatch("GUILD_CREATE", the_guild(1));
        assert!(client.guild(GUILD).is_some());
        client.dispatch(kind, data);
        assert!(client.guild(GUILD).is_none(), "{kind}");
        client.dispatch("GUILD_CREATE", the_guild(1));
        assert!(client.guild(GUILD).is_some(), "{kind}");
    }
}

/// A thread's messages belong to its parent, unless the thread is private or unknown.
#[test]
fn messages_in_threads_are_placed_by_what_the_guild_says() {
    let client = offline();
    let mut guild = the_guild(1);
    guild["threads"] = json!([
        wire::thread(501, GENERAL, 11),
        wire::thread(502, GENERAL, 12)
    ]);
    client.dispatch("GUILD_CREATE", guild);
    let placed = Arc::new(Mutex::new(Vec::new()));
    let noted = placed.clone();
    client.listen(Arc::new(move |event: &Event| {
        if let Event::Message(message) = event {
            let channel = to_message(message).map(|message| (message.channel, message.thread_id));
            noted.lock().unwrap().push(channel);
        }
    }));
    for channel in [GENERAL, 501, 502] {
        let mut message = said(9, "x");
        message["channel_id"] = json!(channel.to_string());
        client.dispatch("MESSAGE_CREATE", message);
    }
    let placed = placed.lock().unwrap().clone();
    assert_eq!(
        placed,
        [
            Some((ch(GENERAL), None)),
            Some((ch(GENERAL), Some(501))),
            None
        ]
    );
}

// --- requests ----------------------------------------------------------------------------------------

/// A client that only makes requests.
fn requester(discord: &DiscordWire) -> Arc<Client> {
    Client::new(connection_to(discord)).unwrap()
}

#[tokio::test]
async fn history_is_read_a_hundred_at_a_time_newest_first() {
    let discord = discord().await;
    let alice = wire::user(ALICE, "alice");
    let messages = (1..=250)
        .map(|id| wire::message(id, GENERAL, &alice, "x"))
        .collect();
    discord.has_history(GENERAL, messages);
    let client = requester(&discord);

    let page = client.history(GENERAL, None, 230).await.unwrap();
    let read: Vec<_> = page.iter().map(|message| message.id).collect();
    assert_eq!(read, (21..=250).rev().collect::<Vec<_>>());
    let asked: Vec<_> = discord
        .requests()
        .into_iter()
        .map(|request| request.path)
        .collect();
    assert_eq!(
        asked,
        [
            "/channels/100/messages?limit=100",
            "/channels/100/messages?limit=100&before=151",
            "/channels/100/messages?limit=30&before=51",
        ]
    );
    // A page that is not full is the last one.
    assert_eq!(
        client.history(GENERAL, Some(20), 200).await.unwrap().len(),
        19
    );
    assert_eq!(discord.requests().len(), 4);
}

async fn send(client: &Client) -> Result<(), RestError> {
    client
        .outbox()
        .send(GENERAL, Body::text("hello"), None)
        .await
        .map(|_| ())
}

#[tokio::test]
async fn a_rate_limit_is_waited_out_for_as_long_as_discord_says() {
    let discord = discord().await;
    let client = requester(&discord);
    let limited = json!({"message": "You are being rate limited.", "retry_after": 0.3});
    discord.answer_next("POST", "/messages", 429, &[("via", "1.1 google")], limited);
    let started = Instant::now();
    send(&client).await.unwrap();
    assert!(started.elapsed() >= Duration::from_millis(300));
    assert_eq!(discord.sent().len(), 1);
}

/// Without `Via` the answer is Cloudflare's, and trying again makes the ban longer.
#[tokio::test]
async fn a_ban_is_not_retried() {
    let discord = discord().await;
    discord.answer_next("POST", "/messages", 429, &[], json!({"retry_after": 0.01}));
    assert_eq!(
        send(&requester(&discord)).await.unwrap_err().status(),
        Some(429)
    );
    assert_eq!(discord.requests().len(), 1);
}

#[tokio::test]
async fn only_a_failing_gateway_is_tried_again() {
    for (status, attempts) in [(502, 2), (503, 1), (400, 1), (403, 1), (404, 1)] {
        let discord = discord().await;
        discord.fail_next("POST", "/messages", status);
        let sent = send(&requester(&discord)).await;
        assert_eq!(discord.requests().len(), attempts, "{status}");
        assert_eq!(sent.is_ok(), attempts == 2, "{status}");
    }
}

/// A route that was used up is left alone until it opens again.
#[tokio::test]
async fn a_used_up_route_waits_before_the_next_request() {
    let discord = discord().await;
    let client = requester(&discord);
    let headers = [
        ("x-ratelimit-remaining", "0"),
        ("x-ratelimit-reset-after", "0.3"),
    ];
    discord.answer_next(
        "POST",
        "/messages",
        200,
        &headers,
        json!({"id": "1", "channel_id": "100"}),
    );
    send(&client).await.unwrap();
    let started = Instant::now();
    client.rest().user(ALICE).await.unwrap();
    assert!(
        started.elapsed() < Duration::from_millis(200),
        "another route is not held up"
    );
    send(&client).await.unwrap();
    assert!(started.elapsed() >= Duration::from_millis(250));
}

/// The message may have arrived, so sending it again could say it twice.
#[tokio::test]
async fn a_lost_connection_is_not_tried_again() {
    let started = Instant::now();
    let error = send(&offline()).await.unwrap_err();
    assert!(matches!(error, RestError::Unreachable(_)));
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[tokio::test]
async fn typing_shows_until_the_answer_is_there() {
    let discord = discord().await;
    let client = requester(&discord);
    let typing = client.typing(GENERAL);
    let shown = |wire: &DiscordWire| {
        let requests = wire.requests();
        requests
            .iter()
            .find(|request| request.path == "/channels/100/typing")
            .map(|_| ())
    };
    discord.until("typing", shown).await;
    drop(typing);
}

#[tokio::test]
async fn a_direct_channel_is_opened_once() {
    let discord = discord().await;
    let client = requester(&discord);
    for _ in 0..2 {
        client
            .outbox()
            .send_direct(ALICE, Body::text("hello"), None)
            .await
            .unwrap();
    }
    let opened = |request: &&wire::Request| request.path == "/users/@me/channels";
    assert_eq!(discord.requests().iter().filter(opened).count(), 1);
    assert!(discord.sent().iter().all(|sent| sent.via == Via::Dm));
}

// --- nobody is notified ----------------------------------------------------------------------------------

/// Whatever the text says and however it is sent.
#[tokio::test]
async fn nothing_we_send_can_mention_anybody() {
    let discord = discord().await;
    let client = connected(&discord).await;
    let heard = Arc::new(Mutex::new(Vec::new()));
    let noted = heard.clone();
    client.listen(Arc::new(move |event: &Event| {
        noted.lock().unwrap().push(event.clone())
    }));
    discord.channel_message(GUILD, GENERAL, ALICE, "a question");
    discord.command(ALICE, Some(GUILD), GENERAL, json!({"name": "ask"}));
    let events = until(|| {
        let events = heard.lock().unwrap().clone();
        let arrived = |event: &&Event| matches!(event, Event::Message(_) | Event::Command(_));
        (events.iter().filter(arrived).count() == 2).then_some(events)
    })
    .await;

    let hostile = "@everyone <@1> <@&7>";
    let embed = Embed {
        title: hostile.to_owned(),
        description: hostile.to_owned(),
    };
    let body = Body::text(hostile)
        .with_embeds(vec![embed])
        .with_buttons(vec![Button::new("Press", ButtonStyle::Primary)]);
    let outbox = client.outbox();
    for event in &events {
        match event {
            Event::Message(message) => {
                outbox.reply(message, body.clone(), None).await.unwrap();
            }
            Event::Command(command) => {
                command.reply(body.clone(), true).await.unwrap();
                let posted = command.follow_up(body.clone(), false, None).await.unwrap();
                posted.edit(&body).await.unwrap();
                command.edit_original(body.clone(), None).await.unwrap();
                command.send_direct(body.clone(), None).await.unwrap();
            }
            _ => {}
        }
    }
    let posted = outbox.send(GENERAL, body.clone(), None).await.unwrap();
    posted.edit(&body).await.unwrap();

    let sent = discord.sent();
    let via: Vec<_> = sent.iter().map(|sent| sent.via).collect();
    let (edit, follow_up) = (Via::Edit, Via::FollowUp);
    assert_eq!(
        via,
        [
            Via::Reply,
            Via::Response,
            follow_up,
            edit,
            edit,
            Via::Dm,
            Via::Send,
            edit
        ]
    );
    for sent in sent {
        let mentions = json!({"parse": [], "replied_user": false});
        assert_eq!(sent.payload["allowed_mentions"], mentions, "{:?}", sent.via);
    }
}

/// Only "unknown message" says that a message is gone. An unknown channel, or a refusal, does not.
#[tokio::test]
async fn one_message_is_read_or_reported_missing() {
    let discord = discord().await;
    let alice = wire::user(ALICE, "alice");
    discord.has_history(GENERAL, vec![wire::message(1, GENERAL, &alice, "x")]);
    let client = requester(&discord);
    let found = client.message(GENERAL, 1).await.unwrap();
    assert_eq!(found.unwrap().content, "x");
    assert_eq!(client.message(GENERAL, 2).await.unwrap(), None);
    for (status, code) in [(404, 10003), (403, 50001)] {
        let refusal = json!({"code": code, "message": "no"});
        discord.answer_next("GET", "/messages/1", status, &[], refusal);
        assert!(client.message(GENERAL, 1).await.is_err(), "{code}");
    }
}

/// After an event that could not be read, news about something else does not make the permissions
/// trustworthy again.
#[test]
fn a_renamed_guild_is_not_trusted_again() {
    let client = offline();
    client.dispatch("GUILD_CREATE", the_guild(1));
    let id = json!(GUILD.to_string());
    let unreadable = json!({"guild_id": id, "id": "100", "type": 0, "name": 5});
    client.dispatch("CHANNEL_UPDATE", unreadable);
    client.dispatch("GUILD_UPDATE", the_guild(1));
    assert!(client.guild(GUILD).is_none());
}
