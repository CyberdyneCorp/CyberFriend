//! Langfuse, as far as traces are exported, searched and deleted.
use std::{sync::Arc, time::Duration};

use cyberfriend_adapters::http::{Request, Response};
use cyberfriend_core::testing::Shared;
use reqwest::Method;
use serde_json::{Value, json};

use super::{
    Deployment, E2EBot,
    bot::{PATIENCE, person_ref},
    console,
};
use crate::chain::{body, client};

pub const LANGFUSE: &str = "langfuse.e2e.test";

/// The variables that turn tracing on.
pub const TRACED: [(&str, &str); 4] = [
    ("TRACING_ENABLED", "true"),
    ("LANGFUSE_HOST", "https://langfuse.e2e.test"),
    ("LANGFUSE_PUBLIC_KEY", "pk-e2e"),
    ("LANGFUSE_SECRET_KEY", "sk-e2e"),
];

/// Accepts exports, lists the traces it holds, and answers a deletion with `delete_status`.
pub struct Langfuse {
    pub held: Shared<Vec<Value>>,
    pub delete_status: Shared<u16>,
}

impl Langfuse {
    /// Those of one user, or those that expire: by environment, tag and name.
    fn listed(&self, request: &Request) -> Vec<Value> {
        let asked = |name: &str| request.param(name);
        let is = |trace: &Value, key: &str, wanted: Option<String>| {
            wanted.is_none_or(|wanted| trace[key] == wanted)
        };
        let mut held = self.held.get();
        if let Some(user) = asked("userId") {
            held.retain(|trace| trace["userId"] == user);
            return held;
        }
        let environment = asked("environment").expect("every environment was searched");
        held.retain(|trace| {
            let tags = trace["tags"].as_array().cloned().unwrap_or_default();
            trace["environment"] == environment
                && asked("tags").is_none_or(|tag| tags.contains(&json!(tag)))
                && is(trace, "name", asked("name"))
        });
        held
    }

    fn answer(&self, request: &Request) -> Response {
        match (&request.method, self.delete_status.get()) {
            (&Method::POST, _) => Response::json(207, &json!({"successes": [], "errors": []})),
            (&Method::GET, _) => {
                let page =
                    json!({"data": self.listed(request), "meta": {"page": 1, "totalPages": 1}});
                Response::json(200, &page)
            }
            (_, 200) => Response::json(200, &json!({"message": "Traces deleted"})),
            (_, refused) => Response::json(refused, &json!({"message": "Invalid request data"})),
        }
    }
}

/// The process with tracing on, over a seeded archive, and what it traces to.
pub async fn traced() -> (E2EBot, Arc<Langfuse>) {
    traced_with(&[]).await
}

pub async fn traced_with(changes: &[(&str, &str)]) -> (E2EBot, Arc<Langfuse>) {
    let bot = Deployment::with(&[&TRACED[..], changes].concat())
        .seeded()
        .start()
        .await;
    let langfuse = Arc::new(Langfuse {
        held: Shared::default(),
        delete_status: Shared::new(200),
    });
    let answering = langfuse.clone();
    bot.web.script(
        LANGFUSE,
        client(move |request| Ok(answering.answer(request))),
    );
    (bot, langfuse)
}

impl E2EBot {
    fn langfuse(&self, method: &Method) -> Vec<Value> {
        let sent = self.web.sent_to(LANGFUSE).into_iter();
        sent.filter(|request| request.method == method)
            .map(|request| body(&request))
            .collect()
    }

    /// Every event of every batch exported so far.
    pub fn traced_events(&self, kind: &str) -> Vec<Value> {
        let batches = self.langfuse(&Method::POST);
        let events = batches
            .iter()
            .flat_map(|batch| batch["batch"].as_array().unwrap());
        events
            .filter(|event| event["type"] == kind)
            .map(|event| event["body"].clone())
            .collect()
    }

    /// Every trace exported so far.
    pub fn traces(&self) -> Vec<Value> {
        self.traced_events("trace-create")
    }

    /// The one trace exported so far.
    pub fn trace(&self) -> Value {
        let traces = self.traces();
        assert_eq!(traces.len(), 1, "{traces:#?}");
        traces[0].clone()
    }

    /// The traces of each deletion asked for, in order.
    pub fn deleted_traces(&self) -> Vec<Vec<String>> {
        let ids = |asked: Value| {
            let mut ids: Vec<String> = serde_json::from_value(asked["traceIds"].clone()).unwrap();
            ids.sort();
            ids
        };
        self.langfuse(&Method::DELETE)
            .into_iter()
            .map(ids)
            .collect()
    }

    /// Runs the job of ingest that deletes what is marked, until nothing is.
    pub async fn traces_withdrawn(&self) {
        let done = async {
            while self.pending_deletions().await > 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            ended = self.ingest.run_job("trace_withdrawal") => panic!("the job ended: {ended:?}"),
            done = tokio::time::timeout(PATIENCE, done) => {
                done.expect("a trace still waits to be deleted");
            }
        }
    }

    /// How many traces wait to be deleted.
    pub async fn pending_deletions(&self) -> i64 {
        let waiting = "SELECT count(*) FROM trace_export \
                       WHERE deletion_requested_at IS NOT NULL AND deleted_at IS NULL";
        self.database().value(waiting).await
    }

    /// What `POST /api/optouts` runs, over the services the admin process builds. Returns how many
    /// traces it marked.
    pub async fn admin_opt_out(&self, person_id: i64) -> i64 {
        let environ = [(
            "DATABASE_URL".to_owned(),
            console::database_url(self.database()).await,
        )];
        let console = console::build(&environ.into(), self.web.clone());
        let optouts = &console.services.optouts;
        let report = optouts
            .opt_out(&person_ref(person_id), "console:e2e")
            .await
            .unwrap();
        console.pool.close().await;
        self.idle_again().await;
        report.traces
    }
}
