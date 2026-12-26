//! The answers of the Python release, from `parity/export_fixtures.py intents`.
use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use chrono_tz::{America, Tz};
use cyberfriend_core::{
    app::{
        alert_intent, asks::resolution, people, periods, routing, routing_crypto, timespan,
        wallet_activity,
    },
    domain::{currency, identity::PersonRef, search::PersonCandidate},
    pytext,
};
use rust_decimal::Decimal;
use serde_json::{Map, Value, json};

/// An answer that depends on the earlier questions.
type AfterOthers = fn(&str, &[String]) -> Value;

const CLOCKS: [(&str, &str, Tz); 5] = [
    ("", "2026-09-24T18:00:00Z", America::Sao_Paulo),
    ("_month_end", "2026-10-01T01:00:00Z", America::Sao_Paulo),
    ("_new_year", "2029-01-01T12:00:00Z", America::Sao_Paulo),
    (
        "_skipped_midnight",
        "2018-11-05T12:00:00Z",
        America::Sao_Paulo,
    ),
    ("_long_day", "2026-11-02T17:00:00Z", America::New_York),
];

const ADDRESS: &str = "0xa11Ce5d0C4F27B9E6308d1f5a2E4B7C96D0875e0";

fn before() -> [(&'static str, Vec<String>); 3] {
    let asked = |questions: &[&str]| questions.iter().map(|q| (*q).to_owned()).collect();
    let pools = format!("liquidity pools of {ADDRESS}");
    let balance = format!("saldo de {ADDRESS}?");
    [
        ("_after_address", asked(&[&pools, "obrigado"])),
        (
            "_after_activity",
            asked(&["what is BTC at?", "o que minha carteira fez essa semana?"]),
        ),
        (
            "_after_price",
            asked(&[&balance, "a", "b", "c", "how much is 100 USD in BRL?"]),
        ),
    ]
}

fn people() -> Vec<PersonCandidate> {
    let names = [
        "João Silva",
        "Joao Silveira",
        "Leo",
        "leo",
        "Leonardo Moreira",
        "Ana",
        "Ana Maria",
        "Bea",
    ];
    let person = |(id, name): (i64, &str)| PersonCandidate {
        ref_: PersonRef::new("discord", id),
        display: name.into(),
    };
    (0..).zip(names).map(person).collect()
}

fn instant(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn span(found: Option<timespan::Span>) -> Value {
    json!(found.map(|s| json!([instant(s.start), instant(s.end), s.label])))
}

fn period(found: Option<routing::Period>) -> Value {
    json!(found.map(|p| json!([p.days_back, p.days_wide])))
}

fn cut(text: &str, now: DateTime<Utc>, tz: Tz) -> Value {
    match timespan::cut_span(text, now, tz) {
        None => json!("refused"),
        Some(cut) if cut.span.is_none() => Value::Null,
        Some(cut) => json!([cut.folded, cut.typed, span(cut.span)]),
    }
}

fn unless(found: String, plain: &str) -> Value {
    json!((found != plain).then_some(found))
}

fn decision(text: &str, now: DateTime<Utc>, tz: Tz) -> Value {
    let found = routing::decision_question(text, now, tz);
    json!(found.map(|d| json!([d.topic, span(d.span), d.language.as_str()])))
}

fn fact(text: &str) -> Value {
    let Some(found) = routing::fact_intent(text) else {
        return Value::Null;
    };
    let sets: Vec<_> = found.sets.iter().map(|(k, v)| (k.as_str(), v)).collect();
    json!([
        found.action.as_str(),
        found.kind.map(|k| k.as_str()),
        found.value,
        sets,
        found.not_kept,
        found.all_wallets
    ])
}

fn market(text: &str, codes: &[&str]) -> Value {
    let found = routing::market_question(text, codes);
    json!(found.map(|m| json!([m.kind.as_str(), m.advisory])))
}

fn follow_up(text: &str, previous: &[String]) -> Value {
    let found = routing::market_follow_up(text, previous, &currency::supported_codes());
    json!(found.map(|f| json!([
        f.question.kind.as_str(),
        f.question.advisory,
        f.subject,
        f.text_for(text)
    ])))
}

fn defi(text: &str, previous: &[String]) -> Value {
    let found = routing::defi_question(text, previous);
    json!(found.map(|d| json!([d.kind.as_str(), d.address, d.carried])))
}

fn portfolio(text: &str, previous: &[String]) -> Value {
    let found = routing::portfolio_question(text, previous);
    json!(found.map(|p| json!([p.addresses, p.mine, p.carried])))
}

fn activity(text: &str, previous: &[String]) -> Value {
    let found = wallet_activity::activity_question(text, previous);
    json!(found.map(|a| json!([a.address, a.carried])))
}

fn window(text: &str, now: DateTime<Utc>) -> Value {
    let found = wallet_activity::activity_window(text, now);
    let shown = json!([instant(found.start), instant(found.end), found.clamped]);
    json!(found.named.then_some(shown))
}

fn crypto(text: &str, previous: &[String]) -> Value {
    let found = routing_crypto::crypto_route(text, previous);
    json!(found.map(|c| json!([c.route.as_str(), c.addresses, c.mine, c.carried, c.asked])))
}

fn alert(text: &str, previous: &[String]) -> Value {
    let Some(found) = alert_intent::alert_intent(text, previous) else {
        return Value::Null;
    };
    let decimal = |value: Option<Decimal>| value.map(|v| v.to_string());
    json!([
        found.kind.as_str(),
        decimal(found.threshold),
        found.chain,
        found.address,
        found.token_id,
        decimal(found.edge_percent),
        found.asset,
        found.direction.map(|d| d.as_str()),
        decimal(found.level),
        found.earlier_address,
    ])
}

fn amount(text: &str) -> Value {
    let digits = text.chars().all(|c| c.is_numeric() || ".,".contains(c));
    let written = digits && text.starts_with(char::is_numeric);
    let amount = written.then(|| alert_intent::parse_amount(text)).flatten();
    json!(amount.map(|a| a.to_string()))
}

fn phrases(text: &str) -> Vec<String> {
    let folded = timespan::fold(text);
    let today = NaiveDate::from_ymd_opt(2026, 9, 24).unwrap();
    let phrases = timespan::span_phrases(&folded, today);
    phrases.into_iter().map(|p| folded[p].to_owned()).collect()
}

fn matching(name: &str) -> Vec<i64> {
    let found = people::matching(name, people(), 3);
    found.iter().map(|p| p.ref_.platform_user_id).collect()
}

/// What needs neither a clock nor an earlier question.
fn answers_alone(text: &str) -> Value {
    let lowered = pytext::collapse(&text.to_lowercase());
    let signals = routing::signals_in(text);
    let signals: Vec<_> = signals.iter().map(|s| s.as_str()).collect();
    let obligation = routing::obligation_question(text);
    let after = |question: &str, asked: AfterOthers| asked(question, &[text.to_owned()]);
    let then_ok = [text.to_owned(), "ok".to_owned()];
    json!({
        "fold": unless(timespan::fold(text), &lowered),
        "cut_topic": unless(timespan::cut_topic(text), &pytext::collapse(text)),
        "names_unresolved_time": timespan::names_unresolved_time(&timespan::fold(text)),
        "span_phrases": phrases(text),
        "signals_in": signals,
        "several_lookups": !routing::single_lookup(text),
        "obligation_question": obligation.map(|o| json!([o.intent.as_str(), period(o.period)])),
        "named_period": period(routing::named_period(text)),
        "self_description_question": routing::self_description_question(text),
        "time_question": routing::time_question(text),
        "explicit_web_search": routing::explicit_web_search(text),
        "mcp_change_request": routing::mcp_change_request(text),
        "indexing_request": routing::indexing_request(text),
        "fact_intent": fact(text),
        "states_own_contact": routing::states_own_contact(text),
        "asks_for_advice": routing::asks_for_advice(text),
        "market_question": market(text, &[]),
        "market_question_with_codes": market(text, &currency::supported_codes()),
        "and_now": after("and now?", follow_up),
        "wallet_question": routing::wallet_question(text).map(|w| [w.address]),
        "wallet_reference": routing::wallet_reference(text),
        "defi_question": defi(text, &[]),
        "portfolio_question": portfolio(text, &[]),
        "and_in_total": after("e no total?", portfolio),
        "asker_typed_address": routing::asker_typed_address(&then_ok),
        "recent_chain_address": routing::recent_chain_address(&then_ok),
        "portuguese_period": period(periods::portuguese_period(text)),
        "activity_question": activity(text, &[]),
        "activity_period": period(wallet_activity::activity_period(text)),
        "activity_window": window(text, CLOCKS[0].1.parse().unwrap()),
        "and_yesterday": after("e ontem?", activity),
        "crypto_route": crypto(text, &[]),
        "that_wallet": crypto("essa carteira", &then_ok),
        "alert_intent": alert(text, &[]),
        "parse_amount": amount(text),
        "normalise_name": unless(resolution::normalise_name(text), &lowered),
        "people_matching": matching(text),
    })
}

/// Every answer but null, false and [], which the fixtures leave out.
fn answers(text: &str, before: &[(&str, Vec<String>)]) -> Map<String, Value> {
    let Value::Object(mut all) = answers_alone(text) else {
        unreachable!()
    };
    for (suffix, now, tz) in CLOCKS {
        let now = now.parse().unwrap();
        let parsed = span(timespan::parse_span(text, now, tz));
        all.insert(format!("parse_span{suffix}"), parsed);
        all.insert(format!("cut_span{suffix}"), cut(text, now, tz));
        all.insert(
            format!("decision_question{suffix}"),
            decision(text, now, tz),
        );
    }
    let with_history: [(&str, AfterOthers); 6] = [
        ("market_follow_up", follow_up),
        ("defi_question", defi),
        ("portfolio_question", portfolio),
        ("activity_question", activity),
        ("crypto_route", crypto),
        ("alert_intent", alert),
    ];
    for (suffix, previous) in before {
        for (name, asked) in with_history {
            all.insert(format!("{name}{suffix}"), asked(text, previous));
        }
    }
    all.retain(|_, value| ![json!(null), json!(false), json!([])].contains(value));
    all
}

/// The names whose answers differ, with both.
fn difference(text: &str, python: &Map<String, Value>, rust: &Map<String, Value>) -> String {
    let mut lines = vec![format!("{text:?}")];
    let names = python
        .keys()
        .chain(rust.keys().filter(|n| !python.contains_key(*n)));
    for name in names.filter(|name| python.get(*name) != rust.get(*name)) {
        lines.push(format!("  {name}"));
        lines.push(format!("    python {:?}", python.get(name)));
        lines.push(format!("    rust   {:?}", rust.get(name)));
    }
    lines.join("\n")
}

#[test]
fn text_functions_answer_as_in_python() {
    let cases: Vec<(String, Map<String, Value>)> =
        serde_json::from_str(include_str!("../fixtures/intents.json")).unwrap();
    assert!(cases.len() > 1000);
    let before = before();
    let threads = std::thread::available_parallelism().map_or(1, usize::from);
    let differences: Vec<String> = std::thread::scope(|scope| {
        let compare = |cases: &[(String, Map<String, Value>)]| -> Vec<String> {
            cases
                .iter()
                .map(|(text, python)| (text, python, answers(text, &before)))
                .filter(|(_, python, rust)| *python != rust)
                .map(|(text, python, rust)| difference(text, python, &rust))
                .collect()
        };
        let running: Vec<_> = cases
            .chunks(cases.len().div_ceil(threads))
            .map(|part| scope.spawn(move || compare(part)))
            .collect();
        running
            .into_iter()
            .flat_map(|t| t.join().unwrap())
            .collect()
    });
    assert!(
        differences.is_empty(),
        "{} of {} texts differ\n{}",
        differences.len(),
        cases.len(),
        differences.join("\n")
    );
}
