//! A direct message is where an email may be shown, so nothing else is ever taken for one.
use std::sync::{Arc, Mutex};

use cyberfriend_adapters::discord::{
    client::Client,
    events::Event,
    interactions::{Interaction, Unplaceable},
};
use serde_json::{Value, json};

use crate::{
    support::{GUILD, ch, connected, until},
    wire::{self, DiscordWire},
};

const CHANNEL: i64 = 100;
const ALICE: i64 = 1;

/// The commands a client is sent.
fn commands(client: &Client) -> Arc<Mutex<Vec<Interaction>>> {
    let heard = Arc::<Mutex<Vec<Interaction>>>::default();
    let notes = heard.clone();
    client.listen(Arc::new(move |event: &Event| {
        if let Event::Command(command) = event {
            notes.lock().unwrap().push(command.clone());
        }
    }));
    heard
}

/// `/ask`, as Discord sends it with these fields besides.
fn ask(fields: Value) -> Value {
    let mut ask = json!({"id": "9001", "application_id": wire::APP_ID.to_string(), "type": 2,
                         "token": "t", "data": {"name": "ask"}});
    ask.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    ask
}

#[tokio::test]
async fn a_guild_interaction_without_a_channel_is_refused_not_treated_as_a_dm() {
    let alice = wire::member(ALICE, "alice", &[]);
    let general = wire::text_channel(CHANNEL, "general", &[]);
    let guild = wire::guild(
        GUILD,
        wire::READ,
        &[],
        &[general],
        std::slice::from_ref(&alice),
    );
    let discord = DiscordWire::start(&[guild]).await;
    let client = connected(&discord).await;
    let heard = commands(&client);

    let (guild, channel) = (GUILD.to_string(), CHANNEL.to_string());
    let person = wire::user(ALICE, "alice");
    let cases = [
        (
            json!({"guild_id": guild, "member": alice}),
            Err(Unplaceable),
        ),
        (
            json!({"guild_id": guild, "channel_id": channel, "member": alice}),
            Ok(Some(ch(CHANNEL))),
        ),
        (json!({"channel_id": "500", "user": person}), Ok(None)),
        (json!({"user": person}), Ok(None)),
        // Even a guild whose id reads as nothing is a guild.
        (json!({"guild_id": "0", "member": alice}), Err(Unplaceable)),
    ];
    for (fields, _) in &cases {
        discord.dispatch("INTERACTION_CREATE", ask(fields.clone()));
    }
    until(|| (heard.lock().unwrap().len() == cases.len()).then_some(())).await;
    for (command, (fields, expected)) in heard.lock().unwrap().iter().zip(&cases) {
        assert_eq!(command.destination(), *expected, "{fields}");
    }
    assert_eq!(
        Unplaceable.to_string(),
        "I couldn't tell which channel this was asked in, so I didn't answer. Try again from the \
         channel, or send me a direct message."
    );
}
