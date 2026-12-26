//! A wallet's recent rows from a Blockscout explorer, read-only and keyless.
//!
//! `/api/v2/advanced-filters`, not `/addresses/{a}/transactions`: the address list holds only
//! transactions the wallet itself sent, and an EIP-7702 smart account's actions are usually sent by a
//! relayer. Advanced filters return top-level transactions, internal value transfers and token
//! transfers in one list, filtered by time on the server.
//!
//! Its cursor has a trap. `next_page_params` comes back with some fields null: leaving them out
//! returns the first page again, forever, and sending "None" is an HTTP 422. An empty string is what
//! the server accepts -- and a cursor that repeats anyway ends the read rather than looping.
//!
//! The internal-transactions endpoint is not used: it took 44 s or timed out on the same wallets.
use std::collections::{BTreeMap, BTreeSet, HashSet};

use chrono::{DateTime, Utc};
use cyberfriend_core::pytext;
use serde_json::{Map, Value};

use crate::http::{HttpClient, Request};

/// Fifty rows a page. The busiest week in twenty months of a real wallet was 71 rows; four pages is
/// a month of that, and hitting the cap is said, never silently cut.
pub const MAX_PAGES: usize = 4;
pub const ROWS_PER_PAGE: usize = 50;
pub const MAX_ROWS: usize = MAX_PAGES * ROWS_PER_PAGE;

/// `multicall(bytes[])`, how the Uniswap v3 position manager is usually called.
pub const MULTICALL: &str = "0xac9650d8";

pub type Row = Map<String, Value>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rows {
    pub items: Vec<Row>,
    /// More rows existed than [`MAX_PAGES`] pages hold.
    pub truncated: bool,
    /// The newest block the explorer has indexed, when it said.
    pub indexed_until: Option<DateTime<Utc>>,
}

/// `next_page_params` as query parameters, a null sent as an empty string.
pub fn next_cursor(following: &Map<String, Value>) -> Vec<(String, String)> {
    let text = |value: &Value| match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        other => other.to_string(),
    };
    let pair = |(key, value): (&String, &Value)| (key.clone(), text(value));
    following.iter().map(pair).collect()
}

/// When a row or a block was made.
pub fn moment(text: &str) -> Result<DateTime<Utc>, chrono::ParseError> {
    Ok(DateTime::parse_from_rfc3339(text)?.to_utc())
}

async fn get(client: &dyn HttpClient, request: Request) -> anyhow::Result<Value> {
    Ok(client.send(request).await?.successful()?.parse()?)
}

/// The objects in a page's `items`.
fn items(body: &mut Value) -> impl Iterator<Item = Row> + use<> {
    let items = match body["items"].take() {
        Value::Array(items) => items,
        _ => Vec::new(),
    };
    items.into_iter().filter_map(|item| match item {
        Value::Object(row) => Some(row),
        _ => None,
    })
}

/// Every row in or out of `address` between `start` and `end`, newest first.
pub async fn activity_rows(
    client: &dyn HttpClient,
    explorer: &str,
    address: &str,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    max_pages: usize,
) -> anyhow::Result<Rows> {
    let stamp = |moment: DateTime<Utc>| moment.format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let url = format!("{explorer}/api/v2/advanced-filters");
    let first = Request::get(&url)?.query([
        ("from_address_hashes_to_include", address),
        ("to_address_hashes_to_include", address),
        ("address_relation", "or"),
        ("age_from", &stamp(start)),
        ("age_to", &stamp(end)),
    ]);
    let mut request = first.clone();
    let mut rows = Rows::default();
    let mut seen = HashSet::new();
    for _ in 0..max_pages {
        let mut body = get(client, request).await?;
        rows.items.extend(items(&mut body));
        let cursor = body["next_page_params"].as_object().map(next_cursor);
        let Some(cursor) = cursor.filter(|cursor| !cursor.is_empty()) else {
            return Ok(rows);
        };
        request = first.clone().query(cursor.iter().map(|(k, v)| (k, v)));
        let key: BTreeSet<_> = cursor.into_iter().collect();
        if !seen.insert(key) {
            // The same page again: the loop the null-field trap causes.
            break;
        }
    }
    rows.truncated = true;
    Ok(rows)
}

/// When the newest block the explorer has indexed was made, or `None`.
///
/// An explorer can stop indexing and still report "finished": Arbitrum's was two days behind the
/// chain while claiming it, so a position minted in those two days read as "no activity". Unknown
/// freshness is reported as nothing.
pub async fn indexed_until(client: &dyn HttpClient, explorer: &str) -> Option<DateTime<Utc>> {
    let request = Request::get(&format!("{explorer}/api/v2/blocks")).ok()?;
    let body = get(client, request.query([("type", "block")])).await.ok()?;
    moment(body["items"][0]["timestamp"].as_str()?).ok()
}

/// The inner selectors of the wallet's recent multicalls, by transaction hash.
///
/// Only the address list carries `decoded_input`, and only for transactions the wallet sent, so this
/// is one page of it, read only when a position manager multicall is in the rows. What it tells
/// apart -- decrease plus collect, or collect alone -- the token flows cannot.
pub async fn multicall_selectors(
    client: &dyn HttpClient,
    explorer: &str,
    address: &str,
) -> anyhow::Result<BTreeMap<String, BTreeSet<String>>> {
    let request = Request::get(&format!(
        "{explorer}/api/v2/addresses/{address}/transactions"
    ))?;
    let mut body = get(client, request.query([("filter", "from")])).await?;
    let mut found = BTreeMap::new();
    for item in items(&mut body) {
        let selectors = inner_selectors(item.get("decoded_input"));
        if !selectors.is_empty() {
            let hash = item.get("hash").and_then(Value::as_str).unwrap_or_default();
            found.insert(hash.to_lowercase(), selectors);
        }
    }
    Ok(found)
}

/// The selectors inside a decoded `multicall`, from its first parameter that is a list.
fn inner_selectors(decoded: Option<&Value>) -> BTreeSet<String> {
    let multicall = MULTICALL.strip_prefix("0x");
    let Some(decoded) = decoded.filter(|d| d["method_id"].as_str() == multicall) else {
        return BTreeSet::new();
    };
    let parameters = decoded["parameters"].as_array().into_iter().flatten();
    let calls = parameters.filter_map(|p| p["value"].as_array()).next();
    let calls = calls.into_iter().flatten().filter_map(Value::as_str);
    calls
        .map(|call| pytext::head(call, 10).to_lowercase())
        .collect()
}
