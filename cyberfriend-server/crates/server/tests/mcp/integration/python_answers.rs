//! The answers of the Python release to some five hundred requests, byte for byte except for the
//! layout of JSON. `parity/compare_mcp.py --record` writes the fixture, from the seed used here.
use std::sync::Arc;

use axum::{body::Body, http::Request};
use cyberfriend_core::{domain::identity::PersonRef, testing::acl_resolver::FakeAcl};
use cyberfriend_postgres::postgres::HybridSearch;
use cyberfriend_server::mcp::{
    auth::{Authenticator, PostgresTokenStore},
    server::{Served, build_app},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    database::{DIMENSIONS, Embeddings, TestDatabase},
    support::{Answer, GUILD, channels, send},
};

const SHOWN_HEADERS: [&str; 5] = [
    "content-type",
    "www-authenticate",
    "allow",
    "location",
    "mcp-session-id",
];

/// `compare_mcp.py` says why under the same names.
const KNOWN_DIFFERENCES: [&str; 2] = [
    "body: NaN",
    r#"'search_messages' {"query": "deployment", "limit": 1e+300}"#,
];

#[derive(Deserialize)]
#[serde(untagged)]
enum Step {
    Request(Exchange),
    Permissions { visible: Value },
    Database { sql: String },
}

#[derive(Deserialize)]
struct Exchange {
    name: String,
    method: String,
    path: String,
    body: String,
    headers: Vec<(String, String)>,
    answer: Value,
}

impl Exchange {
    fn request(&self) -> Request<Body> {
        let request = Request::builder().method(&*self.method).uri(&self.path);
        let mut request = self.headers.iter().fold(request, |request, (name, value)| {
            // The HTTP library takes off the space around a value.
            request.header(name, value.trim_matches(' ').as_bytes())
        });
        if !self.headers.iter().any(|(name, _)| name == "host") {
            request = request.header("host", "mcp.example.com");
        }
        request.body(Body::from(self.body.clone())).unwrap()
    }

    fn shown(&self, answer: &Answer) -> Value {
        let headers = SHOWN_HEADERS.iter().filter_map(|&name| {
            let value = answer.headers.get(name)?.to_str().unwrap();
            Some((name.to_owned(), json!(value)))
        });
        let mut shown = json!({
            "status": answer.status.as_u16(),
            "headers": Value::Object(headers.collect()),
        });
        // The HTTP library drops the body of an answer to HEAD, below what is tested here.
        let is_head = self.method == "HEAD";
        let body = if is_head { &[] } else { answer.body.as_ref() };
        let kind = shown["headers"]["content-type"].as_str().unwrap_or("");
        if !body.is_empty() && kind.starts_with("application/json") {
            shown["json"] = serde_json::from_slice(body).unwrap();
        } else {
            shown["text"] = std::str::from_utf8(body).unwrap().into();
        }
        shown
    }
}

fn permit(acl: &FakeAcl, visible: &Value) {
    acl.visible.lock().clear();
    for (person, ids) in visible.as_object().unwrap() {
        let person = PersonRef::new("discord", person.parse().unwrap());
        let ids: Vec<i64> = serde_json::from_value(ids.clone()).unwrap();
        acl.let_read(&person, ids.into_iter().flat_map(|id| channels([id])));
    }
}

#[tokio::test]
async fn every_recorded_request_is_answered_as_by_python() {
    let steps = include_str!("../../fixtures/mcp_exchanges.json");
    let steps: Vec<Step> = serde_json::from_str(steps).unwrap();
    let db = TestDatabase::new().await;
    db.run(include_str!("../../fixtures/mcp_seed.sql")).await;
    let acl = Arc::new(FakeAcl::default());
    permit(&acl, &json!({"1001": [100, 500], "1002": [100, 300, 500]}));

    let vector: Vec<f32> = (0..DIMENSIONS).map(|i| 0.001 * (i % 7) as f32).collect();
    let embeddings = Embeddings(move |_: &str| Ok(vector.clone()));
    let search = HybridSearch::new(db.pool(), Arc::new(embeddings));
    let tokens = Arc::new(PostgresTokenStore::new(db.pool()));
    let app = build_app(Served {
        allowed_hosts: ["mcp.example.com", "localhost:*"].map(str::to_owned).into(),
        ..Served::new(
            Arc::new(search),
            Authenticator::new(tokens, acl.clone()),
            GUILD,
        )
    });

    let mut asked = 0;
    let mut different = Vec::new();
    for step in &steps {
        match step {
            Step::Permissions { visible } => permit(&acl, visible),
            Step::Database { sql } => db.run(sql).await,
            Step::Request(exchange) => {
                asked += 1;
                let ours = exchange.shown(&send(&app, exchange.request()).await);
                if ours != exchange.answer {
                    let (name, theirs) = (exchange.name.as_str(), &exchange.answer);
                    different.push((name, format!("{name}\npython {theirs}\nrust   {ours}")));
                }
            }
        }
    }
    assert!(asked > 480, "{asked}");
    let names: Vec<_> = different.iter().map(|(name, _)| *name).collect();
    let mut expected = KNOWN_DIFFERENCES.to_vec();
    expected.sort_by_key(|known| names.iter().position(|name| name == known));
    let shown: Vec<_> = different.iter().map(|(_, shown)| shown.as_str()).collect();
    assert_eq!(names, expected, "{}", shown.join("\n"));
}
