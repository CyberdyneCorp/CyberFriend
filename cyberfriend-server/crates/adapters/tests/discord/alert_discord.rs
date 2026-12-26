//! The alert prompt's expiry, and what `/alert list` says about each alert.
//!
//! The presses themselves are in `interactions`. Here: a prompt nobody answered retires its buttons,
//! and the listing makes silence legible (checked, failing, stopped) in both languages.
use std::time::Duration;

use chrono::{DateTime, TimeDelta, TimeZone as _, Utc};
use cyberfriend_adapters::discord::{
    alerts::{
        AlertConfirmView, CONFIRM_WINDOW, alert_listing, locale_language, reply_with_confirmation,
    },
    client::Client,
    model::{ChatMessage, Place},
    ui::View as _,
    views::call,
};
use cyberfriend_core::{
    app::alert_requests::AlertProposal,
    ports::alerts::{
        AlertKind, AlertLanguage, AlertState, LpProtocol, LpTarget, POSITION_CLOSED, PositionAlert,
    },
};

use crate::{
    support::{connection_to, pass, person, raw},
    wire::{DiscordWire, Via},
};

const EN: AlertLanguage = AlertLanguage::English;
const PT: AlertLanguage = AlertLanguage::Portuguese;
const LEO: i64 = 1;

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, 1, 12, 0, 0).unwrap()
}

fn proposal(language: AlertLanguage) -> AlertProposal {
    AlertProposal {
        person: person(LEO),
        language,
        alerts: Vec::new(),
        text: "Here's what I'll watch:".to_owned(),
    }
}

#[tokio::test]
async fn an_unanswered_prompt_expires_and_loses_its_buttons() {
    let discord = DiscordWire::start(&[]).await;
    let client = Client::new(connection_to(&discord)).unwrap();
    client.login().await.unwrap();
    let direct = discord.direct_channel(LEO);
    let asked = ChatMessage {
        place: Place::unknown(direct),
        guild_id: None,
        ..raw(5)
    };
    let confirm = call(|_| async { panic!("an expired prompt creates nothing") });

    reply_with_confirmation(client.outbox(), &asked, proposal(PT), confirm)
        .await
        .unwrap();
    let prompt = discord.nth(1).await;
    assert_eq!(prompt.labels(), ["Confirmar", "Cancelar"]);
    assert!(prompt.disabled.is_empty());

    pass(CONFIRM_WINDOW + Duration::from_secs(1)).await;
    let edit = discord.nth(2).await;
    assert_eq!((edit.via, edit.message_id), (Via::Edit, prompt.message_id));
    assert_eq!(
        edit.content,
        "Este pedido expirou e nada foi criado. Peça de novo se ainda quiser."
    );
    assert_eq!(edit.labels(), ["Confirmar", "Cancelar"]);
    assert_eq!(edit.disabled.len(), 2);
}

#[test]
fn the_buttons_are_live_until_somebody_answers() {
    let view = AlertConfirmView::new(proposal(EN), call(|_| async { Ok(String::new()) }));
    assert!(view.buttons().iter().all(|button| !button.disabled));
    assert_eq!(view.state().timeout(), Some(CONFIRM_WINDOW));
}

fn alert(id: i64) -> PositionAlert {
    PositionAlert {
        id,
        person: person(LEO),
        kind: AlertKind::AaveHealth,
        chain: Some("base".to_owned()),
        address: Some("0xdd8a0000000000000000000000000000000063d6".to_owned()),
        language: EN,
        state: AlertState::Ok,
        state_since: now() - TimeDelta::hours(2),
        created_at: now() - TimeDelta::hours(2),
        next_check_at: now(),
        address_source: None,
        lp: None,
        threshold: Some("1.3".parse().unwrap()),
        price: None,
        edge_percent: None,
        notify_return: false,
        pending_state: None,
        pending_count: 0,
        last_value: Some("1.43".parse().unwrap()),
        consecutive_failures: 0,
        last_checked_at: Some(now() - TimeDelta::minutes(3)),
        last_fired_at: None,
        disabled_at: None,
        disabled_reason: String::new(),
    }
}

fn closed(alert: PositionAlert) -> PositionAlert {
    let disabled_reason = POSITION_CLOSED.to_owned();
    PositionAlert {
        disabled_at: Some(now()),
        disabled_reason,
        ..alert
    }
}

#[test]
fn the_listing_says_what_each_alert_watches_and_whether_it_is_working() {
    let lp = LpTarget {
        protocol: LpProtocol::UniswapV3,
        token_id: "4558452".to_owned(),
        pool_ref: "0xpool".to_owned(),
        token0_symbol: "WETH".to_owned(),
        token1_symbol: "USDC".to_owned(),
        token0_decimals: 18,
        token1_decimals: 6,
        fee: 500,
    };
    let range = PositionAlert {
        kind: AlertKind::LpRange,
        lp: Some(lp),
        threshold: None,
        state: AlertState::Closed,
        ..alert(14)
    };
    let failing = PositionAlert {
        consecutive_failures: 12,
        ..alert(13)
    };
    let listing = alert_listing(&[alert(12), failing, closed(range)], EN);

    let lines: Vec<_> = listing.lines().collect();
    assert_eq!(lines[0], "**Your alerts (3):**");
    let first = "**12** - Aave health factor on Base below 1.30 - above the limit, HF 1.43 since \
                 <t:";
    assert!(lines[1].starts_with(first), "{}", lines[1]);
    assert!(lines[2].starts_with("  last checked <t:"));
    assert_eq!(lines[4], "  failing: 12 reads in a row could not be made");
    let third = "**14** - Uniswap v3 WETH/USDC 0.05% #4558452 on Base - closed";
    assert!(lines[5].starts_with(third), "{}", lines[5]);
    assert_eq!(lines[6], "  stopped - position closed");
    assert_eq!(*lines.last().unwrap(), "-# `/alert delete` stops one.");
}

#[test]
fn the_listing_in_portuguese() {
    let unchecked = PositionAlert {
        last_checked_at: None,
        ..alert(12)
    };
    let listing = alert_listing(&[closed(unchecked)], PT);
    let expected = "**12** - health factor no Aave na Base abaixo de 1,30 - acima do limite";
    assert!(listing.contains(expected), "{listing}");
    assert!(listing.contains("  parado - posição fechada"));
    assert!(alert_listing(&[], PT).starts_with("Você não tem alertas."));
}

#[test]
fn the_listing_language_follows_the_discord_client() {
    for (locale, expected) in [("pt-BR", PT), ("en-US", EN), ("PT", PT), ("", EN)] {
        assert_eq!(locale_language(locale), expected, "{locale}");
    }
}
