//! The egress guard must be unskippable and work in every script.
//!
//! Tests of the invoker's half are in the adapters crate.
use std::collections::BTreeSet;

use cyberfriend_core::{
    app::{
        disclosure::enforce_audience,
        egress::{
            EgressRefused, EgressRequest, ProvenancedQuery, RefusalReason, authorized,
            current_authorization, keep_asker_words,
        },
    },
    domain::{
        audience::{Audience, DeliveryMode},
        identity::{ChannelRef, Channels, PersonRef, Viewer},
    },
    ports::answers::{Answer, Citation},
};

use super::egress::guard;

fn unauthorized(provider: &str) -> EgressRefused {
    EgressRefused {
        reason: RefusalReason::Unauthorized,
        provider: provider.into(),
    }
}

/// A provider reached by a path that bypassed the guard has no clearance to find.
#[tokio::test]
async fn a_provider_without_clearance_is_refused() {
    assert_eq!(
        current_authorization("wikipedia"),
        Err(unauthorized("wikipedia"))
    );
}

#[tokio::test]
async fn clearance_is_not_transferable_between_providers() {
    let query = ProvenancedQuery::from_asker("who wrote Dune");
    let request = EgressRequest::new(PersonRef::new("discord", 1), query, "wikipedia");
    let clearance = guard().0.authorize(&request).unwrap();
    authorized(clearance, async {
        assert_eq!(
            current_authorization("wikipedia").unwrap().text(),
            "who wrote Dune"
        );
        assert_eq!(
            current_authorization("serpapi"),
            Err(unauthorized("serpapi"))
        );
        // Nothing that outlives the dispatch keeps the clearance.
        let spawned = tokio::spawn(async { current_authorization("wikipedia") });
        assert_eq!(spawned.await.unwrap(), Err(unauthorized("wikipedia")));
    })
    .await;
    assert_eq!(
        current_authorization("wikipedia"),
        Err(unauthorized("wikipedia"))
    );
}

/// An ASCII-only word class finds nothing outside Latin, and then a foreign term passes unseen.
#[test]
fn a_foreign_term_is_refused_in_every_script() {
    for (asked, foreign) in [
        ("espresso machine", "salary"),
        ("кофемашина сломана", "зарплата"),
        ("μηχανή καφέ", "μισθός"),
        ("آلة القهوة", "راتب"),
        ("מכונת קפה", "משכורת"),
        ("咖啡机 坏了", "工资"),
        ("コーヒーメーカー", "給料"),
    ] {
        let query = |text: &str| ProvenancedQuery {
            text: text.into(),
            ..ProvenancedQuery::from_asker(asked)
        };
        assert!(query(asked).rooted_in_asker(), "{asked}");
        assert!(
            !query(&format!("{asked} {foreign}")).rooted_in_asker(),
            "{asked}"
        );
        assert_eq!(keep_asker_words(foreign, asked), "", "{asked}");
    }
}

/// It belongs to no channel, and a dropped citation suppresses the whole answer.
#[test]
fn a_web_citation_is_not_judged_by_channel_membership() {
    let general = Channels::from([ChannelRef::new("discord", 1)]);
    let asker = PersonRef::new("discord", 10);
    let web = Citation {
        source_system: "web".into(),
        ..Citation::corpus(
            ChannelRef::new("web", 0),
            0,
            "Wikipedia",
            "Frank Herbert",
            "https://en.wikipedia.org/wiki/Dune",
        )
    };
    let answer = Answer {
        citations: vec![web.clone()],
        ..Answer::new("Frank Herbert.")
    };
    let audience = Audience {
        mode: DeliveryMode::PublicChannel,
        members: BTreeSet::from([asker.clone()]),
        readable_channels: general.clone(),
        destination: Some(ChannelRef::new("discord", 1)),
    };
    let viewer = Viewer {
        person: asker,
        visible_channels: general,
    };
    let scoped = enforce_audience(answer, &audience, &viewer, &Channels::new());
    assert_eq!(scoped.answer.citations, [web]);
    assert_eq!(scoped.answer.text, "Frank Herbert.");
}

/// Asked "who wrote the novel Dune", the model proposed "Dune novel author".
#[test]
fn words_the_asker_did_not_write_are_dropped() {
    assert_eq!(
        keep_asker_words("Dune novel author", "Who wrote the novel Dune ?"),
        "Dune novel"
    );
}

#[test]
fn trimming_cannot_let_content_through() {
    assert_eq!(
        keep_asker_words("acme salary bands 2026 Dune", "who wrote Dune"),
        "Dune"
    );
}
