//! Stored settings, and why each value is what it is.
//!
//! **Provenance is returned with every value.** A setting edited in the console but overridden by an
//! environment variable looks exactly like one that did not save.
//!
//! **Some settings are refused here although they are editable.** The federation servers, the tool
//! allowlist and the indexing scope each have their own endpoint, with a check that a raw edit would
//! walk past: `PUT /api/settings/federation_tool_allowlist` with `issues:delete_repo:enable-mutation`
//! would enable a state-changing tool with no confirmation and no escalation recorded.
use std::sync::Arc;

use axum::response::Response;
use cyberfriend_core::{
    admin::audit::refused,
    app::configuration::{ConfigurationRefused, SettingView},
    ports::configuration::{SettingSource, SettingValue},
    pyjson, pytext,
};
use serde_json::{Value, json};

use super::{
    services::AdminServices,
    support::{Refused, acting, body_of, moment, ok, value_field},
};
use crate::admin::{http::Request, routing::Route};

/// Settings whose own endpoint probes, confirms or reports before writing them.
pub const MANAGED_ELSEWHERE: [(&str, &str); 3] = [
    ("federation_servers", "/api/federation/servers"),
    ("federation_tool_allowlist", "/api/federation/allowlist"),
    ("indexed_channel_ids", "/api/channels"),
];

fn managed_by(key: &str) -> Option<&'static str> {
    let managed = MANAGED_ELSEWHERE.iter().find(|(name, _)| *name == key);
    managed.map(|(_, endpoint)| *endpoint)
}

pub fn routes(services: &Arc<AdminServices>) -> Vec<Route> {
    vec![
        Route::new(services, &["GET"], "/api/settings", list),
        Route::new(services, &["PUT"], "/api/settings/{key}", put),
    ]
}

/// From the values in force rather than from the store: what the agent is using is the question.
async fn list(services: Arc<AdminServices>, _: Request) -> anyhow::Result<Response> {
    let settings = services.configuration.current().explain();
    Ok(ok(&settings.iter().map(view).collect()))
}

async fn put(services: Arc<AdminServices>, mut request: Request) -> anyhow::Result<Response> {
    let key = request.param("key").to_owned();
    let operator = acting(&request)?;
    let raw = value_field(&body_of(&mut request).await?)?;

    if let Some(endpoint) = managed_by(&pytext::strip(&key).to_lowercase()) {
        let reason = format!(
            "{key} is edited through {endpoint}, which validates the change first; a direct edit \
             would store configuration nothing has checked"
        );
        // Recorded, not merely refused: "somebody tried to write the allowlist directly" is the
        // entry that matters when the same tool turns up enabled a week later.
        let change = refused(&operator, &key, &reason, None, None);
        services.record(change).await?;
        return Err(Refused::new(reason).into());
    }

    let display = operator.display.as_deref();
    let edited = services.editor.set(&key, &raw, &operator.name, display);
    if let Err(error) = edited.await {
        // The editor has recorded its refusal already, without the attempted value.
        return Err(match error.downcast::<ConfigurationRefused>() {
            Ok(refused) => Refused::new(refused.to_string()).into(),
            Err(error) => error,
        });
    }

    // So that the very next read shows what was just written.
    services.configuration.refresh().await;
    tracing::info!(
        setting = key,
        operator = operator.name,
        "admin.setting_changed"
    );
    let settings = services.configuration.current().explain();
    let written = settings.iter().find(|view| view.key == key);
    // Unreachable: the editor refuses an unknown key before anything is written.
    let written = written.ok_or_else(|| Refused::new(format!("{key} is not a setting")))?;
    Ok(ok(&view(written)))
}

fn view(setting: &SettingView) -> Value {
    let resolved = &setting.resolved;
    let endpoint = managed_by(setting.key);
    json!({
        "key": setting.key,
        "value": jsonable(&resolved.value),
        // The same value as an operator types it and the store holds it.
        "text": setting_text(&resolved.value),
        "source": wire_source(resolved.source),
        "editable": endpoint.is_none(),
        "managed_by": endpoint,
        "summary": setting.summary,
        "updated_by": resolved.updated_by,
        "updated_at": moment(resolved.updated_at),
    })
}

/// Provenance as the console spells it.
fn wire_source(source: SettingSource) -> &'static str {
    match source {
        SettingSource::Database => "db",
        SettingSource::Environment => "env",
        SettingSource::Default => "default",
    }
}

/// A value with its shape kept. Members of a list are strings: a Discord id is 64 bits and a
/// browser's number is not, so an id sent as a number comes back rounded.
fn jsonable(value: &SettingValue) -> Value {
    match value {
        SettingValue::ChannelIds(ids) => {
            let mut ids: Vec<String> = ids.iter().map(i64::to_string).collect();
            ids.sort_unstable();
            json!(ids)
        }
        SettingValue::Words(words) => json!(words),
        SettingValue::Flag(flag) => json!(flag),
        SettingValue::Integer(number) => json!(number),
        SettingValue::Number(number) => json!(number),
    }
}

/// The value as an operator would type it, and as the store holds it.
pub fn setting_text(value: &SettingValue) -> String {
    match value {
        SettingValue::ChannelIds(ids) => joined(ids),
        SettingValue::Words(words) => words.join(" "),
        SettingValue::Flag(flag) => flag.to_string(),
        SettingValue::Integer(number) => number.to_string(),
        SettingValue::Number(number) => pyjson::float(*number),
    }
}

/// Channel ids as the store holds them.
pub fn joined<'a>(ids: impl IntoIterator<Item = &'a i64>) -> String {
    let ids: Vec<String> = ids.into_iter().map(i64::to_string).collect();
    ids.join(" ")
}
