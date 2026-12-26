//! The answers of the Python release, from `parity/export_chain_fixtures.py`: a case is a
//! function's arguments and then its answer.
use std::collections::BTreeMap;

use cyberfriend_adapters::{
    chain::{
        aave, abi,
        liquidity_math::{
            amounts, apy_from_ray, fees_owed, price_at_tick, price_from_sqrt, sqrt_price_at_tick,
            sqrt_price_from_x96, whole,
        },
        positions_render::{amount, fee_tier},
    },
    market::quotes::{figure, money},
    web::results::{clean, clip, link},
};
use cyberfriend_core::pydecimal::{PyDecimal, dec};
use ruint::aliases::U256;
use serde_json::{Value, json};

/// The arguments of one case.
struct Given<'a>(&'a [Value]);

impl Given<'_> {
    fn text(&self, index: usize) -> &str {
        self.0[index].as_str().unwrap()
    }

    fn uint(&self, index: usize) -> U256 {
        U256::from_str_radix(self.text(index), 10).unwrap()
    }

    fn int(&self, index: usize) -> i32 {
        self.text(index).parse().unwrap()
    }

    fn decimal(&self, index: usize) -> PyDecimal {
        dec(self.text(index))
    }

    fn bytes(&self, index: usize) -> Vec<u8> {
        hex::decode(self.text(index)).unwrap()
    }
}

fn shown(value: &impl ToString) -> Value {
    value.to_string().into()
}

fn arithmetic(a: &PyDecimal, b: &PyDecimal) -> Value {
    let quotient = (!b.is_zero()).then(|| (a / b).to_string());
    json!([
        (a + b).to_string(),
        (a - b).to_string(),
        (a * b).to_string(),
        quotient.unwrap_or_default(),
    ])
}

/// In the order of the exporter's `FORMATS`.
fn formats(value: &PyDecimal) -> Value {
    json!([
        value.to_string(),
        value.plain(),
        value.plain_grouped(),
        value.fixed(0),
        value.fixed(2),
        value.grouped(2),
        value.grouped(4),
        value.significant(4),
        value.significant(6),
        value.scientific(2),
        value.percent(2),
    ])
}

fn aggregate3(calls: &Value) -> Value {
    let calls: Vec<(String, String)> = serde_json::from_value(calls.clone()).unwrap();
    let calls: Vec<_> = calls.iter().map(|(t, d)| (&**t, &**d)).collect();
    abi::aggregate3(&calls).unwrap().into()
}

fn decode_aggregate3(data: &[u8]) -> Value {
    let results = abi::decode_aggregate3(data).unwrap();
    json!(
        results
            .iter()
            .map(|r| r.as_ref().map(hex::encode))
            .collect::<Vec<_>>()
    )
}

fn account(data: &[u8]) -> Value {
    let read = aave::account(data).unwrap();
    let health = read.health_factor.map(|health| health.to_string());
    json!([
        read.collateral_usd.to_string(),
        read.debt_usd.to_string(),
        health
    ])
}

fn chain_answer(function: &str, given: &Given) -> Option<Value> {
    Some(match function {
        "sqrt_price_at_tick" => shown(&sqrt_price_at_tick(given.int(0))),
        "sqrt_price_from_x96" => shown(&sqrt_price_from_x96(given.uint(0))),
        "amounts" => {
            let held = amounts(given.uint(0), given.uint(1), given.int(2), given.int(3));
            json!([held.0.to_string(), held.1.to_string()])
        }
        "price_at_tick" => shown(&price_at_tick(given.int(0), given.int(1), given.int(2))),
        "price_from_sqrt" => shown(&price_from_sqrt(given.uint(0), given.int(1), given.int(2))),
        "fees_owed" => shown(&fees_owed(given.uint(0), given.uint(1), given.uint(2))),
        "whole" => shown(&whole(&given.decimal(0), given.int(1))),
        "apy_from_ray" => shown(&apy_from_ray(given.uint(0))),
        "account" => account(&given.bytes(0)),
        "uint" => abi::uint(given.uint(0)).into(),
        "int" => abi::int(given.int(0)).into(),
        "int24" => shown(&abi::int24(given.uint(0))),
        "as_address" => abi::as_address(given.uint(0)).into(),
        "aggregate3" => aggregate3(&given.0[0]),
        "words" => abi::words(&given.bytes(0)).iter().map(shown).collect(),
        "decode_aggregate3" => decode_aggregate3(&given.bytes(0)),
        "decode_address_array" => json!(abi::decode_address_array(&given.bytes(0)).ok()),
        "decode_string" => abi::decode_string(&given.bytes(0)).into(),
        _ => return None,
    })
}

fn text_answer(function: &str, given: &Given) -> Value {
    match function {
        "arithmetic" => arithmetic(&given.decimal(0), &given.decimal(1)),
        "formats" => formats(&given.decimal(0)),
        "amount" => amount(&given.decimal(0)).into(),
        "figure" => figure(&given.decimal(0)).into(),
        "money" => money(&given.decimal(0)).into(),
        "fee_tier" => fee_tier(given.text(0).parse().unwrap()).into(),
        "clean" => clean(given.text(0)).into(),
        "link" => link(given.text(0)).into(),
        "clip" => json!(clip(given.text(0), given.text(1).parse().unwrap())),
        other => panic!("nothing replays {other}"),
    }
}

#[test]
fn chain_functions_answer_as_in_python() {
    let functions: BTreeMap<String, Vec<Vec<Value>>> =
        serde_json::from_str(include_str!("../fixtures/chain.json")).unwrap();
    let mut differences = Vec::new();
    let mut replayed = 0;
    for (function, cases) in &functions {
        for case in cases {
            let (expected, arguments) = case.split_last().unwrap();
            let given = Given(arguments);
            let answer =
                chain_answer(function, &given).unwrap_or_else(|| text_answer(function, &given));
            if answer != *expected {
                let given = json!(arguments);
                differences.push(format!(
                    "{function}{given}\n  python {expected}\n  rust   {answer}"
                ));
            }
            replayed += 1;
        }
    }
    assert!(replayed > 1500, "{replayed}");
    let count = differences.len();
    assert!(
        count == 0,
        "{count} differences\n{}",
        differences.join("\n")
    );
}
