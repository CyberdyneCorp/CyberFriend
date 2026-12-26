//! `/channels`: the archived channels the caller can read, told to the caller alone.
use std::sync::Arc;

use cyberfriend_adapters::discord::{
    acl::{DiscordAclResolver, GuildSource},
    bot::{Features, indexing::CHANNELS_UNAVAILABLE},
    client::Client,
};
use cyberfriend_core::app::channel_listing::ChannelListingService;

use crate::{
    discord::scope,
    support::{ALICE, Answers, BOB, Desk, GENERAL, GUILD, LEADERSHIP, desk},
};

fn listing(client: &Arc<Client>) -> Features {
    let held = client.clone();
    let source = GuildSource::plain(Arc::new(move || held.guild(GUILD)));
    let indexed = scope(&[GENERAL, LEADERSHIP]);
    let acl = Arc::new(DiscordAclResolver::new(source, indexed.clone()));
    Features {
        channels: Some(Arc::new(ChannelListingService::new(indexed, acl))),
        ..Features::default()
    }
}

#[tokio::test]
async fn the_command_is_registered() {
    let desk = desk(&Answers::saying("ok")).await;
    let requests = desk.wire.requests();
    let mut registered = requests
        .iter()
        .filter(|request| request.method == "PUT")
        .flat_map(|request| request.body.as_array().unwrap());
    assert!(registered.any(|command| command["name"] == "channels"));
}

/// Read by everybody, the reply would tell which channels the caller can read.
#[tokio::test]
async fn the_reply_is_ephemeral() {
    let desk = Desk::start(&Answers::saying("ok"), |asks| asks, listing).await;
    desk.command(ALICE, "channels", &[]);
    let everything = desk.wire.nth(1).await;
    assert!(everything.ephemeral);
    assert!(everything.content.contains("<#100>") && everything.content.contains("<#200>"));

    desk.command(BOB, "channels", &[]);
    let less = desk.wire.nth(2).await;
    assert!(less.ephemeral);
    // Nor is it said that there is more.
    assert!(less.content.contains("(1)") && !less.content.contains("200"));
    assert_eq!(desk.deferrals(), [true, true]);
}

#[tokio::test]
async fn without_a_listing_the_command_says_so() {
    let desk = desk(&Answers::saying("ok")).await;
    desk.command(ALICE, "channels", &[]);
    let reply = desk.only().await;
    assert!(reply.ephemeral);
    assert_eq!(reply.content, CHANNELS_UNAVAILABLE);
}
