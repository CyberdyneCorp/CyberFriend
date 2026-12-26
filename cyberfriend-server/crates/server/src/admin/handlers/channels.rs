//! Which channels are archived, and what the corpus says about each one.
//!
//! Adding a channel starts archiving what people say in it. Removing one stops ingestion and leaves
//! what was stored, which is why the answer says so rather than implying a deletion.
//!
//! The console holds no Discord token, by design, so it cannot ask whether the bot can read a
//! channel. It reports whether the agent ever stored a message from it, and says that is what it
//! knows. It reports rather than refuses: a channel nobody has posted in yet looks exactly like one
//! the bot cannot read.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use axum::{http::StatusCode, response::Response};
use cyberfriend_core::app::configuration::INDEXED_CHANNEL_IDS;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::{
    queries::ChannelEvidence,
    services::AdminServices,
    settings::joined,
    support::{Refused, account_id, acting, body_of, changed, moment, ok, path_int},
};
use crate::admin::{auth::Actor, http::Request, routing::Route};

/// Worded as the fact it is. "The bot cannot read this channel" is a claim the console cannot make.
pub const NEVER_READ: &str = "the agent has never stored a message from this channel";

pub const STALE_SCOPE: &str =
    "the stored indexing scope could not be read, so nothing was changed; try again shortly";

struct Channels {
    services: Arc<AdminServices>,
    /// Serialises this console's own read-refresh-write cycles, so two requests in flight cannot
    /// each start from the same scope and lose one edit.
    scope_lock: Mutex<()>,
}

pub fn routes(services: &Arc<AdminServices>) -> Vec<Route> {
    let channels = Arc::new(Channels {
        services: Arc::clone(services),
        scope_lock: Mutex::new(()),
    });
    vec![
        Route::new(&channels, &["GET"], "/api/channels", list),
        Route::new(&channels, &["POST"], "/api/channels", add),
        Route::new(&channels, &["DELETE"], "/api/channels/{id}", remove),
    ]
}

/// Every channel in scope, plus every channel the corpus knows about. One in scope without messages
/// was just added and wants the warning; one with messages that left the scope is still being served.
async fn list(channels: Arc<Channels>, _: Request) -> anyhow::Result<Response> {
    let evidence = channels.services.channels.channels().await?;
    let evidence: BTreeMap<i64, _> = evidence.into_iter().map(|c| (c.channel_id, c)).collect();
    let scope = channels.scope();
    let ids: BTreeSet<i64> = scope.iter().chain(evidence.keys()).copied().collect();
    let views = ids
        .into_iter()
        .map(|id| view(id, evidence.get(&id), scope.contains(&id)));
    Ok(ok(&views.collect()))
}

async fn add(channels: Arc<Channels>, mut request: Request) -> anyhow::Result<Response> {
    let operator = acting(&request)?;
    let channel_id = account_id(&body_of(&mut request).await?, "id")?;
    let evidence = channels.services.channels.channel(channel_id).await?;
    {
        let _held = channels.scope_lock.lock().await;
        let scope = channels.fresh_scope().await?;
        if scope.contains(&channel_id) {
            let detail = format!("{channel_id} is already indexed");
            return Err(Refused::with_status(StatusCode::CONFLICT, detail).into());
        }
        // The new one last, as an operator would append it.
        let words = scope.iter().chain([&channel_id]);
        channels.store_scope(joined(words), &operator).await?;
    }
    tracing::info!(
        channel_id,
        read_by_bot = evidence.as_ref().is_some_and(ChannelEvidence::read_by_bot),
        operator = operator.name,
        "admin.channel_added"
    );
    let detail = format!(
        "{channel_id} is now in indexing scope; ingestion picks it up at the next configuration \
         refresh"
    );
    let channel = view(channel_id, evidence.as_ref(), true);
    Ok(changed(
        INDEXED_CHANNEL_IDS.spec.key,
        &detail,
        json!({"channel": channel}),
    ))
}

async fn remove(channels: Arc<Channels>, request: Request) -> anyhow::Result<Response> {
    let operator = acting(&request)?;
    let channel_id = path_int(&request, "id")?;
    {
        let _held = channels.scope_lock.lock().await;
        let mut scope = channels.fresh_scope().await?;
        if !scope.remove(&channel_id) {
            let detail = format!("{channel_id} is not in indexing scope");
            return Err(Refused::with_status(StatusCode::NOT_FOUND, detail).into());
        }
        channels.store_scope(joined(&scope), &operator).await?;
    }
    tracing::info!(channel_id, "admin.channel_removed");
    let detail = format!(
        "{channel_id} leaves indexing scope at the next configuration refresh. Messages already \
         archived from it stay archived; removing them is retention or an opt-out, not a scope \
         change."
    );
    Ok(changed(INDEXED_CHANNEL_IDS.spec.key, &detail, json!({})))
}

impl Channels {
    fn scope(&self) -> BTreeSet<i64> {
        let current = self.services.configuration.current();
        current.get(&INDEXED_CHANNEL_IDS)
    }

    /// The stored scope as of now, for a write that replaces the whole set.
    ///
    /// Discord's `/index` and `/unindex` write the same row between refreshes. Writing from the
    /// cached copy would put back a channel a moderator just removed, or drop one they just added.
    /// When the read fails nothing is written.
    async fn fresh_scope(&self) -> anyhow::Result<BTreeSet<i64>> {
        let report = self.services.configuration.refresh().await;
        if !report.applied {
            return Err(Refused::with_status(StatusCode::SERVICE_UNAVAILABLE, STALE_SCOPE).into());
        }
        Ok(self.scope())
    }

    async fn store_scope(&self, scope: String, operator: &Actor) -> anyhow::Result<()> {
        let key = INDEXED_CHANNEL_IDS.spec.key;
        let display = operator.display.as_deref();
        let services = &self.services;
        services
            .editor
            .set(key, &scope, &operator.name, display)
            .await?;
        services.configuration.refresh().await;
        Ok(())
    }
}

fn view(channel_id: i64, evidence: Option<&ChannelEvidence>, indexed: bool) -> Value {
    let read = evidence.is_some_and(ChannelEvidence::read_by_bot);
    json!({
        // Text: a browser's number would round it, and the console would delete another channel.
        "id": channel_id.to_string(),
        "name": evidence.map_or("", |e| &e.name),
        "indexed": indexed,
        "readable_by_bot": read,
        "messages": evidence.map_or(0, |e| e.messages),
        "last_message_at": moment(evidence.and_then(|e| e.last_message_at)),
        "evidence": (!read).then_some(NEVER_READ),
    })
}
