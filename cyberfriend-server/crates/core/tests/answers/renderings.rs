//! Every reply written in code, from the inputs of `parity/areas/answers.py`.
use std::{collections::BTreeMap, sync::Arc};

use cyberfriend_core::{
    app::{
        alert_intent::alert_intent,
        alert_requests::{Requester, alerts_unavailable},
        alerts::{self, Firing, FiringKind, Reading, render_alert},
        ask::indexing_pointer,
        catchup::period_note,
        currency::{Conversion, beside, currency_name, money, rate_note},
        fact_replies::{self, Forgotten},
        facts::FactResult,
        feature_request_news::status_message,
        language::Language,
        localise::{PORTUGUESE, PREFIXES_PORTUGUESE, localised},
        routing::{AGE, Period, WHERE_YOURE_FROM},
        self_description::{
            ALERTS, ALWAYS_AVAILABLE, Capabilities, Command, NOTIFICATIONS, SCHEDULED,
            typed_command_reply,
        },
        suggestion_intent::proposal_text,
    },
    domain::{
        currency::{Currency, supported, supported_codes},
        identity::ChannelRef,
    },
    ports::{
        alerts::{
            AlertKind, AlertLanguage, AlertState, HealthCandidate, HealthObservation, LpCandidate,
            LpObservation, LpProtocol, LpTarget, NewAlert, PositionAlert, PriceDirection,
            PriceObservation, PriceTarget, TargetsRead,
        },
        answers::Answer,
        facts::{FactKind, FactRejection, InvalidFact, PersonalFact, PersonalFacts, StoredFact},
        feature_requests::{RequestStatus, StatusNews},
        privacy::HeldKey,
    },
    pydecimal::dec as amount,
};

use crate::{
    python_answers::outcome,
    support::{
        alerts::{Chain, Prices, RuledStore, dec, requests_over},
        person, utc,
    },
};

type Texts = BTreeMap<String, String>;

const LANGUAGES: [Language; 3] = [Language::English, Language::Portuguese, Language::Unknown];
const PLACES: [(&str, bool); 2] = [("dm", true), ("channel", false)];
const NOW: &str = "2026-09-24T18:00:00Z";

pub async fn renderings() -> Texts {
    let mut texts = Texts::new();
    news(&mut texts);
    catch_up_notes(&mut texts);
    for language in LANGUAGES {
        let mut put = |name: String, text: String| {
            texts.insert(format!("{}/{name}", language.as_str()), text);
        };
        facts(language, &mut put);
        for (place, direct) in PLACES {
            facts_shown(language, place, direct, &mut put);
        }
        fixed(language, &mut put);
        currencies(language, &mut put);
    }
    for language in [AlertLanguage::English, AlertLanguage::Portuguese] {
        let mut put = |name: String, text: String| {
            texts.insert(format!("alert/{}/{name}", language.as_str()), text);
        };
        alert_figures(language, &mut put);
        fired_alerts(language, &mut put);
        conversations(language, &mut put).await;
    }
    texts
}

// --- facts ----------------------------------------------------------------

const SAVED: [&str; 2] = [
    "0xa11ce5d0c4f27b9e6308d1f5a2e4b7c96d0875e0",
    "0xdd8a0000000000000000000000000000000063d6",
];

const SAMPLES: [(FactKind, &str); 11] = [
    (FactKind::FullName, "Leonardo Moreira"),
    (FactKind::PreferredName, "Leo"),
    (FactKind::PreferredLanguage, "portuguese"),
    (FactKind::PreferredCurrency, "BRL"),
    (FactKind::Email, "leo_a@example.com"),
    (FactKind::Phone, "+55 11 91234-5678"),
    (FactKind::HomeAddress, "Rua das Flores, 123"),
    (FactKind::BirthDate, "1990-07-17"),
    (FactKind::EthWallet, SAVED[0]),
    (FactKind::EthWallet, SAVED[1]),
    (
        FactKind::BtcWallet,
        "bc1qar0srrr7xfkvy5l643lydnw9re59gtzzwf5mdq",
    ),
];

fn held(samples: &[(FactKind, &str)]) -> PersonalFacts {
    let stored = |(kind, value): &(FactKind, &str)| StoredFact {
        fact: PersonalFact::new(*kind, value).unwrap(),
        updated_at: utc(NOW),
    };
    PersonalFacts {
        facts: samples.iter().map(stored).collect(),
    }
}

fn saved(count: usize) -> Vec<String> {
    SAVED[..count].iter().map(|w| (*w).to_owned()).collect()
}

fn refused(kind: FactKind, reason: FactRejection) -> FactResult {
    FactResult::Rejected(InvalidFact { kind, reason })
}

fn facts(language: Language, put: &mut impl FnMut(String, String)) {
    use fact_replies as r;
    for (name, reply) in [
        ("rememberable", r::rememberable(language)),
        ("unsupported", r::unsupported(language)),
        ("about_someone_else", r::about_someone_else(language)),
        ("others_refused", r::others_refused(language)),
        ("unavailable", r::unavailable(language)),
        ("email_note", r::email_channel_note(language)),
        ("forget_which", r::forget_which_reply(&saved(2), language)),
        (
            "forgotten/everything",
            r::fact_forgotten_reply(Forgotten::Everything, language),
        ),
        (
            "forgotten/wallets",
            r::fact_forgotten_reply(Forgotten::AllWallets, language),
        ),
        ("key/forgotten", r::key_forgotten_reply(language)),
    ] {
        put(name.into(), reply);
    }
    for kind in FactKind::ALL {
        let name = kind.as_str();
        put(format!("label/{name}"), r::label(kind, language).into());
        put(format!("possessive/{name}"), r::possessive(kind, language));
        let forgotten = r::fact_forgotten_reply(Forgotten::Kind(kind), language);
        put(format!("forgotten/{name}"), forgotten);
        let one = r::fact_forgotten_reply(Forgotten::OneOf(kind), language);
        put(format!("forgotten/{name}/one"), one);
        let missed = r::fact_set_reply(&FactResult::NotStored(kind), true, language);
        put(format!("set/{name}/not_stored"), missed);
        for reason in [
            FactRejection::Empty,
            FactRejection::TooLong,
            FactRejection::Malformed,
            FactRejection::DisallowedCharacters,
            FactRejection::TooMany,
        ] {
            let reply = r::fact_set_reply(&refused(kind, reason), true, language);
            put(format!("set/{name}/{}", reason.as_str()), reply);
        }
    }
}

fn facts_shown(
    language: Language,
    place: &str,
    direct: bool,
    put: &mut impl FnMut(String, String),
) {
    use fact_replies as r;
    let stored: Vec<_> = SAMPLES.iter().map(|(k, v)| outcome(*k, v)).collect();
    let malformed = FactKind::ALL.map(|kind| refused(kind, FactRejection::Malformed));
    let mut with_missed = stored.clone();
    with_missed.push(FactResult::NotStored(FactKind::Email));
    let many: [(&str, &[FactResult], &[&str]); 4] = [
        ("stored", &stored, &[AGE, WHERE_YOURE_FROM]),
        ("refused", &malformed, &[]),
        ("only_age", &stored[..1], &[AGE]),
        ("not_stored", &with_missed, &[]),
    ];
    for (name, results, not_kept) in many {
        let reply = r::facts_set_reply(results, not_kept, direct, language);
        put(format!("set_many/{name}/{place}"), reply);
    }
    for (index, result) in stored.iter().enumerate() {
        let reply = r::fact_set_reply(result, direct, language);
        put(format!("set/{index}/{place}"), reply);
    }

    let key = HeldKey {
        service: "cyberwealth".into(),
        last4: "9f3a".into(),
        connected_at: utc(NOW),
    };
    let keys = [("key", Some(&key)), ("no_key", None)];
    let everything = held(if direct { &SAMPLES } else { &SAMPLES[..4] });
    for (name, facts) in [("everything", everything), ("nothing", held(&[]))] {
        for (key_name, key) in keys {
            let reply = r::facts_shown_reply(&facts, direct, language, key);
            put(format!("shown/{name}/{key_name}/{place}"), reply);
        }
        for kind in FactKind::ALL {
            let reply = r::fact_shown_reply(&facts, direct, language, kind);
            put(format!("shown/{name}/{}/{place}", kind.as_str()), reply);
        }
    }
    let preferred = held(&SAMPLES[1..2]);
    let reply = r::fact_shown_reply(&preferred, direct, language, FactKind::FullName);
    put(format!("shown/preferred_name/{place}"), reply);
    for (key_name, key) in keys {
        let reply = r::key_shown_reply(key, direct, language);
        put(format!("key/{key_name}/{place}"), reply);
    }
}

// --- the assistant itself, money and fixed replies --------------------------

const SERVERS: [&str; 8] = [
    "market_crypto",
    "market_index",
    "market_fx",
    "wikipedia",
    "serpapi",
    "chain_balances",
    "defi_positions",
    "context7",
];

fn every_command() -> Vec<Command> {
    [&ALWAYS_AVAILABLE[..], &[NOTIFICATIONS], &SCHEDULED, &ALERTS].concat()
}

fn tools(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn capabilities() -> Vec<(String, Capabilities)> {
    let mut all = vec![
        ("default".into(), Capabilities::default()),
        (
            "bare".into(),
            Capabilities {
                commands: Vec::new(),
                obligations: false,
                ..Capabilities::default()
            },
        ),
        (
            "everything".into(),
            Capabilities {
                external_tools: SERVERS.iter().map(|s| format!("{s}:tool")).collect(),
                commands: every_command(),
                personal_facts: true,
                voice_questions: true,
                trace_retention_days: Some(30),
                ..Capabilities::default()
            },
        ),
        (
            "unknown_servers".into(),
            Capabilities {
                external_tools: tools(&[
                    "wikipedia:search",
                    "serpapi:google",
                    "coingecko:price",
                    "yahoo-finance:quote",
                    "alphavantage:quote",
                    "frankfurter:rates",
                    "chain:balances",
                    "defi:positions",
                    "cyberwealth:portfolio",
                    "github:issues",
                ]),
                trace_retention_days: Some(1),
                ..Capabilities::default()
            },
        ),
    ];
    all.extend(SERVERS.map(|server| {
        let only = Capabilities {
            external_tools: vec![format!("{server}:tool")],
            personal_facts: true,
            ..Capabilities::default()
        };
        (format!("only/{server}"), only)
    }));
    all.extend(every_command().into_iter().map(|command| {
        let only = Capabilities {
            commands: vec![command],
            ..Capabilities::default()
        };
        (format!("command/{}", command.name), only)
    }));
    all
}

fn fixed(language: Language, put: &mut impl FnMut(String, String)) {
    put("indexing_pointer".into(), indexing_pointer(language));
    let replies = PORTUGUESE.iter().chain(&PREFIXES_PORTUGUESE);
    for (index, (english, _)) in replies.enumerate() {
        let shown = |text: String| localised(Answer::new(text), language).text;
        put(format!("localised/{index}"), shown((*english).into()));
        put(
            format!("localised/{index}/more"),
            shown(format!("{english} x")),
        );
    }
    for command in every_command() {
        let reply = typed_command_reply(&command, language);
        put(format!("command/{}", command.name), reply);
    }
    for (name, described) in capabilities() {
        for (place, direct) in PLACES {
            let reply = described.describe(language, direct);
            put(format!("describe/{name}/{place}"), reply);
        }
    }
    for length in [1, 299, 300, 301, 500] {
        let quoted = format!("aé \n{}", "x".repeat(length));
        let reply = proposal_text(&quoted, language);
        put(format!("proposal/{length}"), reply);
    }
}

const AMOUNTS: [&str; 13] = [
    "0",
    "0.004",
    "0.005",
    "0.015",
    "0.5",
    "1",
    "2.5",
    "999.995",
    "1234.565",
    "61234.5",
    "-3.455",
    "1234567890.125",
    "0.00000123",
];

fn currencies(language: Language, put: &mut impl FnMut(String, String)) {
    for code in supported_codes() {
        let currency: &'static Currency = supported(code).unwrap();
        let name = currency_name(code, language).unwrap();
        put(format!("currency/{code}"), name);
        for figure in AMOUNTS {
            let shown = money(&amount(figure), currency, language);
            put(format!("money/{code}/{figure}"), shown);
        }
        for rate in ["5.4321", "0.92", "149.5", "1387.25005", "0.00005"] {
            let conversion = Conversion {
                currency,
                rate: amount(rate),
                language,
            };
            put(format!("rate/{code}/{rate}"), rate_note(Some(&conversion)));
            let shown = AMOUNTS.map(|figure| beside(Some(&conversion), &amount(figure)));
            put(format!("beside/{code}/{rate}"), shown.join(" | "));
        }
    }
}

fn news(texts: &mut Texts) {
    for status in RequestStatus::ALL {
        for code in [None, Some("pt"), Some("en"), Some("es")] {
            for length in [3, 200, 201] {
                let news = StatusNews {
                    request_id: 7,
                    person: person(1),
                    status,
                    previous: "new".into(),
                    language: code.map(str::to_owned),
                    text: format!("a  b\n{}", "é".repeat(length)),
                };
                let name = format!(
                    "news/{}/{}/{length}",
                    status.as_str(),
                    code.unwrap_or("None")
                );
                texts.insert(name, status_message(&news));
            }
        }
    }
}

fn catch_up_notes(texts: &mut Texts) {
    let channel = ChannelRef::new("discord", 100);
    let bounded = |days_back, days_wide| Period {
        days_wide: Some(days_wide),
        ..Period::since(days_back)
    };
    for period in [
        Period::since(0),
        bounded(1, 1),
        Period::since(7),
        bounded(14, 7),
    ] {
        for (named, spelled) in [(true, "True"), (false, "False")] {
            let note = period_note(&channel, period.bounds(utc(NOW)), named);
            texts.insert(format!("note/{}/{spelled}", period.days_back), note);
        }
    }
}

// --- alerts ---------------------------------------------------------------

fn v3() -> LpTarget {
    LpTarget {
        protocol: LpProtocol::UniswapV3,
        token_id: "4558452".into(),
        pool_ref: "0xpool".into(),
        token0_symbol: "WETH".into(),
        token1_symbol: "USDC".into(),
        token0_decimals: 18,
        token1_decimals: 6,
        fee: 500,
    }
}

fn v4() -> LpTarget {
    LpTarget {
        protocol: LpProtocol::UniswapV4,
        token_id: "210171".into(),
        pool_ref: "0xpoolid".into(),
        token0_symbol: "ETH".into(),
        fee: 0x0080_0000,
        ..v3()
    }
}

fn alert_figures(language: AlertLanguage, put: &mut impl FnMut(String, String)) {
    put("unavailable".into(), alerts_unavailable(language));
    for value in [
        "0",
        "0.5",
        "0.000012345678",
        "0.99999999",
        "1",
        "1.05",
        "3.45",
        "3.55",
        "12.25",
        "999.995",
        "2674.741636",
        "100000",
        "1234567.891",
        "-0.25",
        "-1234.5",
    ] {
        let figure = dec(value);
        put(format!("number/{value}"), alerts::number(figure, language));
        put(
            format!("dollars/{value}"),
            alerts::dollars(figure, language),
        );
        put(format!("level/{value}"), alerts::level(figure, language));
        put(
            format!("percent/{value}"),
            alerts::percent(figure, language),
        );
    }
    for fee in [0, 1, 100, 500, 3000, 10_000, 12_345, 100_000, 0x0080_0000] {
        put(format!("fee/{fee}"), alerts::fee_tier(fee, language));
    }
}

fn stored(new: NewAlert) -> PositionAlert {
    let new = NewAlert {
        chain: Some("arbitrum".into()),
        address: Some(SAVED[0].into()),
        ..new
    };
    PositionAlert::created(7, new, utc(NOW), utc(NOW))
}

fn firings(language: AlertLanguage) -> Vec<(String, Firing)> {
    let new = |kind| NewAlert::new(person(1), kind, language);
    let mut all = Vec::new();
    let reading = LpObservation {
        owned: true,
        liquidity: 10,
        tick: -197_404,
        tick_lower: -197_920,
        tick_upper: -197_070,
        price: dec("2674.7416"),
        price_lower: dec("2540.2318"),
        price_upper: dec("2765.5820"),
        base_symbol: "ETH".into(),
        quote_symbol: "USDC".into(),
    };
    for (name, target) in [("v3", v3()), ("v4", v4())] {
        for kind in [
            FiringKind::NearEdge,
            FiringKind::OutOfRange,
            FiringKind::BackInRange,
            FiringKind::Closed,
        ] {
            let alert = stored(NewAlert {
                lp: Some(target.clone()),
                ..new(AlertKind::LpRange)
            });
            let reading = Reading::Lp(reading.clone());
            let firing = Firing {
                kind,
                alert,
                reading,
            };
            all.push((format!("{name}/{}", kind.as_str()), firing));
        }
    }
    for factor in [Some("1.2"), Some("0.98765432"), None] {
        for kind in [FiringKind::HealthBelow, FiringKind::HealthRecovered] {
            let alert = stored(NewAlert {
                threshold: Some(dec("1.30")),
                ..new(AlertKind::AaveHealth)
            });
            let reading = Reading::Health(HealthObservation {
                health_factor: factor.map(dec),
                collateral_usd: dec("12345.678"),
                debt_usd: dec("0.5"),
            });
            let firing = Firing {
                kind,
                alert,
                reading,
            };
            let name = format!("{}/{}", factor.unwrap_or("None"), kind.as_str());
            all.push((name, firing));
        }
    }
    for direction in [PriceDirection::Above, PriceDirection::Below] {
        for level in ["100000", "2500.5"] {
            let mut alert = stored(NewAlert {
                price: Some(PriceTarget {
                    asset: "BTC".into(),
                    direction,
                    level: dec(level),
                }),
                ..new(AlertKind::Price)
            });
            alert.chain = None;
            let firing = Firing {
                kind: FiringKind::PriceCrossed,
                alert,
                reading: Reading::Price(quote("100123.456")),
            };
            all.push((format!("{}/{level}", direction.as_str()), firing));
        }
    }
    all
}

fn quote(price: &str) -> PriceObservation {
    PriceObservation {
        asset: "BTC".into(),
        price: dec(price),
        as_of: utc(NOW),
        source: "Chainlink".into(),
    }
}

fn fired_alerts(language: AlertLanguage, put: &mut impl FnMut(String, String)) {
    let reader = match language {
        AlertLanguage::English => Language::English,
        AlertLanguage::Portuguese => Language::Portuguese,
    };
    let in_reais = Conversion {
        currency: supported("BRL").unwrap(),
        rate: amount("5.4321"),
        language: reader,
    };
    for (name, firing) in firings(language) {
        let plain = render_alert(&firing, alerts::DEFAULT_SWEEP_SECONDS, None);
        put(format!("fired/{name}"), plain);
        let converted = render_alert(&firing, 90.0, Some(&in_reais));
        put(format!("fired/{name}/converted"), converted);
    }
}

fn candidate(chain: &str, target: LpTarget, state: AlertState, price: &str) -> LpCandidate {
    LpCandidate {
        chain: chain.into(),
        target,
        state,
        tick: -197_404,
        price: dec(price),
        price_lower: dec("2156.02"),
        price_upper: dec("3149.50"),
        base_symbol: "WETH".into(),
        quote_symbol: "USDC".into(),
    }
}

fn reads() -> [(&'static str, TargetsRead); 3] {
    let health = |chain: &str, factor: Option<&str>| HealthCandidate {
        chain: chain.into(),
        health_factor: factor.map(dec),
    };
    let down = TargetsRead {
        unreachable: tools(&["ethereum", "base"]),
        ..TargetsRead::default()
    };
    let found = TargetsRead {
        lp: vec![
            candidate("base", v3(), AlertState::InRange, "2674.99"),
            candidate("arbitrum", v4(), AlertState::OutOfRange, "3200"),
        ],
        health: vec![
            health("base", Some("1.43")),
            health("ethereum", Some("1.1")),
            health("arbitrum", None),
        ],
        unreachable: tools(&["ethereum"]),
        incomplete: tools(&["base"]),
    };
    [
        ("nothing", TargetsRead::default()),
        ("down", down),
        ("found", found),
    ]
}

/// Wallets saved, asked in a direct message, alerts allowed, known to the store.
type Settings = (usize, bool, usize, bool);

const SETTINGS: [(&str, Settings); 6] = [
    ("one", (1, true, 10, true)),
    ("none", (0, true, 10, true)),
    ("several", (2, true, 10, true)),
    ("channel_at_two", (1, false, 2, true)),
    ("channel_at_one", (1, false, 1, true)),
    ("stranger", (1, true, 10, false)),
];

const REQUESTS: [&str; 15] = [
    "alert me if my health factor drops below 1.3",
    "me avisa se o health factor cair abaixo de 0,5",
    "me avisa se meu health factor cair",
    "alert me if my health factor on base drops below 1.3",
    "alert me when my LP goes out of range",
    "alert me when my LP position #4558452 goes out of range",
    "alert me when my LP position #99 on base goes out of range",
    "alert me when my LP is within 5% of the edge",
    "alert me when my LP is within 30% of the edge",
    "alert me when my LP is within 90% of the edge",
    "alert me when BTC goes above 100k",
    "alert me when BTC drops below 99000",
    "alert me when BTC hits 70000.5",
    "alert me when ETH goes above 4000",
    "alert me if BTC price drops below",
];

/// Asked, confirmed, asked again, and the first proposal confirmed a second time.
async fn conversation(
    language: AlertLanguage,
    (wallets, direct, cap, known): Settings,
    read: &TargetsRead,
    request: &str,
    priced: bool,
) -> Vec<String> {
    let intent = alert_intent(request, &[]).unwrap();
    let who = person(1);
    let store = RuledStore::new(
        cap,
        if known {
            std::slice::from_ref(&who)
        } else {
            &[]
        },
    );
    let chain = Arc::new(Chain {
        found: read.clone(),
        ..Chain::default()
    });
    let mut flow = requests_over(&store, &chain);
    if priced {
        let up = !read.lp.is_empty();
        flow = flow.with_prices(Prices::new(up.then(|| quote("98000.5"))));
    }
    let wallets = saved(wallets);
    let from = Requester {
        person: &who,
        saved_wallets: &wallets,
        language,
        direct,
    };
    let first = flow.propose(&intent, from).await.unwrap();
    let Some(proposal) = first.proposal else {
        return vec![first.text];
    };
    let confirmed = flow.confirm(&proposal).await.unwrap();
    let again = flow.propose(&intent, from).await.unwrap();
    let repeated = flow.confirm(&proposal).await.unwrap();
    vec![first.text, confirmed, again.text, repeated]
}

async fn conversations(language: AlertLanguage, put: &mut impl FnMut(String, String)) {
    let reads = reads();
    for (name, settings) in SETTINGS {
        for (read, found) in &reads {
            for request in REQUESTS {
                let said = conversation(language, settings, found, request, true).await;
                put(format!("{name}/{read}/{request}"), said.join("\n===\n"));
            }
        }
    }
    let (_, found) = &reads[2];
    let unpriced = conversation(language, SETTINGS[0].1, found, REQUESTS[10], false).await;
    put("unpriced".into(), unpriced.join("\n"));
}
