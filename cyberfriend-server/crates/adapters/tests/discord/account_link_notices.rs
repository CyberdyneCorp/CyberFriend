//! The bot's half of a link: "Linked to a***@..., not you? [Unlink]".
//!
//! A notice is marked sent once the DM went out, or once it never can (the DM is closed, the account
//! is gone); a Discord blip leaves it for the next pass. The [Unlink] button is persistent, so it
//! works after a restart.
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_adapters::discord::{
    accounts::{LinkNotices, UNLINK_ID, UnlinkView},
    client::Client,
    views::{Call, call},
};
use cyberfriend_core::{
    app::{
        accounts::{AccountService, LinkAnnouncements},
        language::Language,
    },
    domain::identity::PersonRef,
    ports::accounts::{
        AccountCleanup, AccountStore, DiscordProfile, LinkCodeIssue, LinkNotice, LinkOutcome,
        NewLink, ProvisioningLimits, RedeemedCode, Reservation,
    },
    testing::{Shared, account_provisioner::RecordingProvisioner, fact_store::FakeFactStore},
};

use crate::{
    support::{GUILD, connected, connection_to, hurried, person},
    wire::{self, DiscordWire, Sent, Via},
};

const LEO: i64 = 7;

fn notice() -> LinkNotice {
    LinkNotice {
        person: person(LEO),
        sub: "sub-leo".to_owned(),
        email_hint: "l***@example.com".to_owned(),
    }
}

/// One link to tell about, and who was unlinked.
#[derive(Default)]
struct Links {
    marked: Shared<Vec<LinkNotice>>,
    unlinked: Shared<Vec<PersonRef>>,
}

#[async_trait]
impl AccountStore for Links {
    async fn unannounced_links(&self, _limit: usize) -> anyhow::Result<Vec<LinkNotice>> {
        let told = self.marked.get();
        Ok([notice()]
            .into_iter()
            .filter(|notice| !told.contains(notice))
            .collect())
    }

    async fn mark_announced(&self, notice: &LinkNotice, _: DateTime<Utc>) -> anyhow::Result<()> {
        self.marked.lock().push(notice.clone());
        Ok(())
    }

    async fn unlink(&self, person: &PersonRef) -> anyhow::Result<bool> {
        self.unlinked.lock().push(person.clone());
        Ok(true)
    }

    async fn last_requests(
        &self,
        _: &PersonRef,
        _: DateTime<Utc>,
    ) -> anyhow::Result<Vec<DateTime<Utc>>> {
        unreachable!()
    }

    async fn reserve(
        &self,
        _: &PersonRef,
        _: &[u8],
        _: i32,
        _: DateTime<Utc>,
        _: &ProvisioningLimits,
    ) -> anyhow::Result<Reservation> {
        unreachable!()
    }

    async fn release(&self, _: i64) -> anyhow::Result<()> {
        unreachable!()
    }

    async fn issue_link_code(
        &self,
        _: &PersonRef,
        _: &[u8],
        _: DateTime<Utc>,
        _: TimeDelta,
        _: usize,
    ) -> anyhow::Result<LinkCodeIssue> {
        unreachable!()
    }

    async fn redeem_link_code(
        &self,
        _: &[u8],
        _: DateTime<Utc>,
    ) -> anyhow::Result<Option<RedeemedCode>> {
        unreachable!()
    }

    async fn cleanup(
        &self,
        _: DateTime<Utc>,
        _: &ProvisioningLimits,
    ) -> anyhow::Result<AccountCleanup> {
        unreachable!()
    }

    async fn link(&self, _: &NewLink, _: DateTime<Utc>) -> anyhow::Result<LinkOutcome> {
        unreachable!()
    }

    async fn code_holder(
        &self,
        _: &[u8],
        _: DateTime<Utc>,
    ) -> anyhow::Result<Option<DiscordProfile>> {
        unreachable!()
    }

    async fn linked_person(&self, _: &str) -> anyhow::Result<Option<PersonRef>> {
        unreachable!()
    }

    async fn linked_profile(&self, _: &str) -> anyhow::Result<Option<DiscordProfile>> {
        unreachable!()
    }
}

fn accounts(store: &Arc<Links>) -> Arc<AccountService> {
    let provisioner = Arc::new(RecordingProvisioner::default());
    let facts = Arc::new(FakeFactStore::default());
    let url = "https://admin.example.com/";
    Arc::new(AccountService::new(
        store.clone(),
        provisioner,
        facts,
        &[b'k'; 32],
        url,
    ))
}

fn portuguese() -> Call<PersonRef, Language> {
    call(|_| async { Ok(Language::Portuguese) })
}

/// Announces once; how many notices are done with.
async fn announce(discord: &DiscordWire, store: &Arc<Links>) -> usize {
    let client = Client::new(connection_to(discord)).unwrap();
    client.login().await.unwrap();
    let announcements = LinkAnnouncements::new(store.clone());
    let outbox = client.outbox().clone();
    let notices = LinkNotices::new(announcements, accounts(store), outbox, portuguese());
    notices.announce().await.unwrap()
}

async fn a_discord() -> DiscordWire {
    let guild = wire::guild(GUILD, wire::READ, &[], &[], &[]);
    let discord = DiscordWire::start(&[guild]).await;
    discord.knows_user(LEO, "leo");
    discord
}

async fn told(discord: &DiscordWire, store: &Arc<Links>) -> Sent {
    assert_eq!(announce(discord, store).await, 1);
    discord.nth(1).await
}

#[tokio::test]
async fn the_notice_names_the_masked_email_and_offers_unlink() {
    let (discord, store) = (a_discord().await, Arc::<Links>::default());
    let sent = told(&discord, &store).await;
    assert_eq!(
        (sent.via, sent.channel_id),
        (Via::Dm, discord.direct_channel(LEO))
    );
    for part in [
        r"l\*\*\*@example.com",
        "Desvincular",
        "https://admin.example.com/#/me",
    ] {
        assert!(sent.content.contains(part), "{}", sent.content);
    }
    assert_eq!(
        sent.buttons,
        [("Desvincular".to_owned(), UNLINK_ID.to_owned())]
    );
    // The id Python has given the button since it was introduced.
    assert_eq!(UNLINK_ID, "cyberfriend:account:unlink");
    assert_eq!(store.marked.get(), [notice()]);
}

fn opening_a_dm() -> &'static str {
    "/users/@me/channels"
}

#[tokio::test]
async fn a_closed_dm_is_not_retried() {
    let (discord, store) = (a_discord().await, Arc::<Links>::default());
    discord.fail_next("POST", opening_a_dm(), 403);
    assert_eq!(announce(&discord, &store).await, 1);
    assert!(discord.sent().is_empty());
    assert_eq!(store.marked.get(), [notice()]);
}

/// The client itself has given up by then.
#[tokio::test]
async fn a_discord_blip_is_tried_again() {
    for status in [500, 429] {
        let (discord, store) = (a_discord().await, Arc::<Links>::default());
        for _ in 0..5 {
            discord.fail_next("POST", opening_a_dm(), status);
        }
        assert_eq!(hurried(announce(&discord, &store)).await, 0, "{status}");
        assert_eq!(store.marked.get(), [], "{status}");
    }
}

/// A notice sent before a restart, by this release or by the Python one, still unlinks.
#[tokio::test]
async fn the_button_works_after_a_restart() {
    let (discord, store) = (a_discord().await, Arc::<Links>::default());
    let sent = told(&discord, &store).await;

    let restarted = connected(&discord).await;
    let view = UnlinkView::new(accounts(&store), portuguese(), Language::English);
    restarted.views().register(view);
    discord.press(LEO, &sent, "Desvincular");

    let edited = discord.nth(2).await;
    assert_eq!(
        (edited.via, edited.message_id),
        (Via::Edit, sent.message_id)
    );
    assert!(edited.labels().is_empty(), "the button goes");
    let answer = discord.nth(3).await;
    assert_eq!(
        answer.content,
        "Desvinculado. Aquela conta CyberdyneAuth não acessa mais seus dados."
    );
    assert_eq!(store.unlinked.get(), [person(LEO)]);
}
