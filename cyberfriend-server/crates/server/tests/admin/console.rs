//! The harness: the real application (the real routes, guards and `ConfigurationEditor`) over
//! in-memory ports, so a test runs the code path a request takes in production.
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use cyberfriend_adapters::mcp_client::{
    config::ServerConfig, registry::ServerDiscovery, session::DiscoveredTool,
};
use cyberfriend_core::{
    admin::{
        audit::{ChangeKind, ChangeRecord, ChangeRecordStore, InMemoryChangeRecord},
        auth::{InMemoryOperatorTokens, Operator, OperatorTokens},
    },
    app::{
        authorization::ToolEffect,
        configuration::{ConfigurationEditor, RuntimeConfiguration},
        optout::OptOutService,
        tokens::InMemoryTokenStore,
        usage::UsageService,
    },
    ports::{
        configuration::{ConfigurationStore, StoredSetting},
        feature_requests::{
            FeatureRequestTriage, RequestStatus, SourceKind, TriageChange, TriageEntry, TriagePage,
            TriageRefusal, Triaged,
        },
    },
    testing::{
        Shared, configuration_store::FakeConfigurationStore, optout_registry::FakeRegistry,
        usage_directory::FakeUsageDirectory, usage_source::FakeUsageSource,
    },
};
use cyberfriend_server::{
    admin::{
        handlers::{
            queries::{
                ChannelDirectory, ChannelEvidence, CorpusStatus, IngestionProgress,
                OptOutDirectory, OptOutEntry, StatusSnapshot,
            },
            services::{AdminServices, ServerProbe},
        },
        oidc::service::SignIn,
        server::{Console, build_app},
        user::routes::UserArea,
    },
    entrypoints::admin::environment_baseline,
};
use serde_json::Value;

use crate::browser::{Browser, Call};

/// When everything the harness holds happened.
pub fn at() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap()
}

pub fn operator(name: &str) -> Operator {
    Operator::new(name).unwrap()
}

/// Variables, as a process holds them.
pub fn environ(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    let owned = |(name, value): &(&str, &str)| (name.to_string(), value.to_string());
    pairs.iter().map(owned).collect()
}

/// A deployment's editable settings. The console is never given a credential, so none is here.
const ENVIRON: [(&str, &str); 5] = [
    ("INDEXED_CHANNEL_IDS", "100 200"),
    ("FEDERATION_SERVERS", "issues=https://issues.internal/mcp"),
    ("FEDERATION_TOOL_ALLOWLIST", "issues:search_issues:ro"),
    ("FEDERATION_CREDENTIAL_HOLDERS", "issues=discord:7"),
    ("ASK_MIN_CONFIDENCE", "0.6"),
];

// --- fakes -----------------------------------------------------------------

/// The stored settings, and the name shown beside each edit.
#[derive(Default)]
pub struct Settings {
    pub stored: FakeConfigurationStore,
    pub displays: Shared<Vec<Option<String>>>,
}

#[async_trait]
impl ConfigurationStore for Settings {
    async fn load(&self) -> anyhow::Result<Vec<StoredSetting>> {
        self.stored.load().await
    }

    async fn put(
        &self,
        key: &str,
        raw: &str,
        operator: &str,
        display: Option<&str>,
    ) -> anyhow::Result<()> {
        self.displays.lock().push(display.map(str::to_owned));
        self.stored.put(key, raw, operator, display).await
    }

    async fn clear(&self, key: &str, operator: &str, display: Option<&str>) -> anyhow::Result<()> {
        self.stored.clear(key, operator, display).await
    }

    async fn record_refusal(
        &self,
        key: &str,
        operator: &str,
        reason: &str,
        display: Option<&str>,
    ) -> anyhow::Result<()> {
        let stored = &self.stored;
        stored.record_refusal(key, operator, reason, display).await
    }
}

/// The corpus as the console sees it.
struct Corpus {
    status: StatusSnapshot,
    channels: Vec<ChannelEvidence>,
    optouts: Vec<OptOutEntry>,
}

#[async_trait]
impl CorpusStatus for Corpus {
    async fn snapshot(&self) -> StatusSnapshot {
        self.status.clone()
    }
}

#[async_trait]
impl ChannelDirectory for Corpus {
    async fn channels(&self) -> anyhow::Result<Vec<ChannelEvidence>> {
        Ok(self.channels.clone())
    }
}

#[async_trait]
impl OptOutDirectory for Corpus {
    async fn opted_out(&self) -> anyhow::Result<Vec<OptOutEntry>> {
        Ok(self.optouts.clone())
    }
}

/// What each federated server offers. One without an entry cannot be reached.
pub type Offers = BTreeMap<String, Vec<DiscoveredTool>>;

#[derive(Default)]
pub struct FakeProbe {
    offers: Offers,
    pub calls: Shared<Vec<String>>,
}

#[async_trait]
impl ServerProbe for FakeProbe {
    async fn probe(&self, server: &ServerConfig) -> ServerDiscovery {
        self.calls.lock().push(server.name.clone());
        let offered = self.offers.get(&server.name).cloned();
        ServerDiscovery {
            name: server.name.clone(),
            outcome: offered.ok_or_else(|| "connection refused".into()),
        }
    }
}

pub fn tool(name: &str, effect: ToolEffect) -> DiscoveredTool {
    DiscoveredTool {
        name: name.into(),
        description: "ignored".into(),
        effect,
        input_schema: Default::default(),
    }
}

/// The console's triage port over a map of rows.
#[derive(Default)]
pub struct FakeTriage {
    pub rows: Shared<BTreeMap<i64, TriageEntry>>,
    pub changes: Shared<Vec<(i64, TriageChange, String)>>,
}

#[async_trait]
impl FeatureRequestTriage for FakeTriage {
    async fn triage_page(
        &self,
        status: Option<RequestStatus>,
        offset: usize,
        limit: usize,
    ) -> anyhow::Result<TriagePage> {
        let rows = self.rows.lock();
        let matching = || {
            let newest_first = rows.values().rev();
            newest_first.filter(|row| status.is_none_or(|wanted| row.status == wanted))
        };
        Ok(TriagePage {
            entries: matching().skip(offset).take(limit).cloned().collect(),
            total: matching().count() as i64,
        })
    }

    async fn triage(
        &self,
        request_id: i64,
        change: &TriageChange,
        actor: &str,
        now: DateTime<Utc>,
    ) -> anyhow::Result<Result<Triaged, TriageRefusal>> {
        let mut rows = self.rows.lock();
        let Some(before) = rows.get(&request_id).cloned() else {
            return Ok(Err(TriageRefusal::NotFound));
        };
        if let Some(Some(target)) = change.duplicate_of
            && !rows.contains_key(&target)
        {
            return Ok(Err(TriageRefusal::UnknownDuplicate));
        }
        let after = TriageEntry {
            status: change.status.unwrap_or(before.status),
            admin_note: change
                .admin_note
                .clone()
                .unwrap_or_else(|| before.admin_note.clone()),
            duplicate_of: change.duplicate_of.unwrap_or(before.duplicate_of),
            updated_at: now,
            updated_by: Some(actor.into()),
            ..before.clone()
        };
        rows.insert(request_id, after.clone());
        let mut changes = self.changes.lock();
        changes.push((request_id, change.clone(), actor.into()));
        Ok(Ok(Triaged { before, after }))
    }
}

pub fn suggestion(id: i64) -> TriageEntry {
    TriageEntry {
        id,
        text: "dark mode".into(),
        language: Some("en".into()),
        status: RequestStatus::New,
        admin_note: None,
        duplicate_of: None,
        source_kind: SourceKind::Command,
        person_name: "Sam".into(),
        same_text_elsewhere: 0,
        created_at: at(),
        updated_at: at(),
        updated_by: None,
    }
}

pub fn healthy() -> StatusSnapshot {
    StatusSnapshot {
        database_reachable: true,
        ingestion: Some(IngestionProgress {
            messages: 1200,
            windows: 140,
            newest_message_at: Some(at()),
            channels_with_cursor: 2,
            channels_backfilled: 1,
            channels_pending_rebuild: 0,
        }),
        embedding_backlog: Some(7),
        indexed_channels: Some(2),
    }
}

// --- the harness -----------------------------------------------------------

/// What a test changes about the console before it is built.
pub struct Setup {
    pub rows: Vec<StoredSetting>,
    pub offers: Offers,
    pub channels: Vec<ChannelEvidence>,
    pub optouts: Vec<OptOutEntry>,
    pub status: StatusSnapshot,
    pub oidc_configured: bool,
    pub sign_in: Option<Arc<SignIn>>,
    pub user_area: Option<Arc<UserArea>>,
    pub suggestions: Vec<TriageEntry>,
    pub usage: Option<UsageService>,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            offers: Offers::new(),
            channels: Vec::new(),
            optouts: Vec::new(),
            status: healthy(),
            oidc_configured: false,
            sign_in: None,
            user_area: None,
            suggestions: Vec::new(),
            usage: None,
        }
    }
}

/// One built console, its ports, a browser on it, and Ana's credential.
pub struct TestConsole {
    pub client: Browser,
    pub services: AdminServices,
    pub tokens: Arc<InMemoryOperatorTokens>,
    pub store: Arc<Settings>,
    pub changes: Arc<InMemoryChangeRecord>,
    pub probe: Arc<FakeProbe>,
    pub mcp_tokens: Arc<InMemoryTokenStore>,
    pub optouts: Arc<FakeRegistry>,
    pub feature_requests: Arc<FakeTriage>,
    pub credential: String,
}

impl Setup {
    pub async fn build(self) -> TestConsole {
        let tokens = Arc::new(InMemoryOperatorTokens::default());
        let issued = tokens.issue(&operator("ana"), "laptop").await.unwrap();
        let store = Arc::new(Settings::default());
        store.stored.rows.set(self.rows);
        let baseline = environment_baseline(&environ(&ENVIRON));
        let configuration = Arc::new(RuntimeConfiguration::new(store.clone(), baseline));
        configuration.refresh().await;
        let changes = Arc::new(InMemoryChangeRecord::default());
        let probe = Arc::new(FakeProbe {
            offers: self.offers,
            calls: Shared::default(),
        });
        let optouts = Arc::new(FakeRegistry::default());
        let mcp_tokens = Arc::new(InMemoryTokenStore::default());
        let suggestions = self.suggestions.into_iter().map(|row| (row.id, row));
        let feature_requests = Arc::new(FakeTriage {
            rows: Shared::new(suggestions.collect()),
            changes: Shared::default(),
        });
        let corpus = Arc::new(Corpus {
            status: self.status,
            channels: self.channels,
            optouts: self.optouts,
        });
        let usage = self.usage.unwrap_or_else(|| {
            let source = Arc::new(FakeUsageSource::default());
            UsageService::new(source, Arc::new(FakeUsageDirectory::default()), Some(90))
        });
        let services = AdminServices {
            configuration,
            editor: ConfigurationEditor::new(store.clone()),
            changes: changes.clone(),
            status: corpus.clone(),
            channels: corpus.clone(),
            optout_directory: corpus,
            optouts: Arc::new(OptOutService::new(
                optouts.clone(),
                Some(optouts.clone()),
                Some(optouts.clone()),
            )),
            mcp_tokens: mcp_tokens.clone(),
            probe: probe.clone(),
            feature_requests: feature_requests.clone(),
            usage: Arc::new(usage),
        };
        let app = build_app(Console {
            oidc_configured: self.oidc_configured,
            sign_in: self.sign_in,
            user_area: self.user_area,
            ..Console::new(services.clone(), tokens.clone())
        });
        TestConsole {
            client: Browser::new(app.unwrap()),
            services,
            tokens,
            store,
            changes,
            probe,
            mcp_tokens,
            optouts,
            feature_requests,
            credential: issued.token,
        }
    }
}

impl TestConsole {
    pub async fn new() -> Self {
        Setup::default().build().await
    }

    /// The same ports behind a console built otherwise.
    pub fn rebuilt(&self, change: impl FnOnce(&mut Console)) -> Browser {
        let mut console = Console::new(self.services.clone(), self.tokens.clone());
        change(&mut console);
        Browser::new(build_app(console).unwrap())
    }

    // Calls with Ana's token.

    pub fn get(&self, path: &str) -> Call<'_> {
        self.client.get(path).bearer(&self.credential)
    }

    pub fn post(&self, path: &str, body: &Value) -> Call<'_> {
        let call = self.client.post(path).bearer(&self.credential);
        call.json(body)
    }

    pub fn put(&self, path: &str, body: &Value) -> Call<'_> {
        let call = self.client.put(path).bearer(&self.credential);
        call.json(body)
    }

    pub fn patch(&self, path: &str, body: &Value) -> Call<'_> {
        let call = self.client.patch(path).bearer(&self.credential);
        call.json(body)
    }

    pub fn delete(&self, path: &str) -> Call<'_> {
        self.client.delete(path).bearer(&self.credential)
    }

    // What came of it.

    /// The change record, newest first.
    pub async fn recorded(&self) -> Vec<ChangeRecord> {
        self.changes.recent(100).await.unwrap()
    }

    /// The settings with an entry of this kind, oldest first.
    pub async fn kinds(&self, kind: ChangeKind) -> Vec<String> {
        let entries = self.recorded().await.into_iter().rev();
        let of_kind = entries.filter(|entry| entry.kind == kind);
        of_kind.map(|entry| entry.setting).collect()
    }

    /// What is stored under `key`.
    pub fn stored(&self, key: &str) -> Option<String> {
        let rows = self.store.stored.rows.lock();
        let row = rows.iter().find(|row| row.key == key);
        row.map(|row| row.raw.clone())
    }

    /// The rows of `/api/settings` by key.
    pub async fn settings(&self) -> BTreeMap<String, Value> {
        by_key(&self.get("/api/settings").send().await.json(), "key")
    }

    /// One setting in force, in the text form the store holds. Read through the API: a setting nobody
    /// edited is in force from the environment and has no stored row.
    pub async fn value(&self, key: &str) -> String {
        self.settings().await[key]["text"].as_str().unwrap().into()
    }

    pub async fn audit(&self) -> Vec<Value> {
        let answer = self.get("/api/audit").send().await;
        answer.json().as_array().unwrap().clone()
    }
}

/// A listing's rows by one of their fields.
pub fn by_key(rows: &Value, key: &str) -> BTreeMap<String, Value> {
    let rows = rows.as_array().unwrap().iter();
    rows.map(|row| (row[key].as_str().unwrap().to_owned(), row.clone()))
        .collect()
}
