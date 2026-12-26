//! The process under test, assembled by the function `main` calls. Only its edges differ, so a
//! collaborator that is built and handed to nothing is missing here too.
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use cyberfriend_adapters::{
    accounts::cyberdyneauth,
    mcp_client::{
        config::ServerConfig,
        personal_auth::KeyedSessionFactory,
        session::{SessionFactory, ToolSession},
    },
    oidc_client::IssuerHttp,
};
use cyberfriend_core::app::{clock::Clock, configuration::Environment};
use cyberfriend_server::{composition::Edges, config::Settings, entrypoints::bot::assemble};

use super::{
    bot::E2EBot,
    budget::Stopwatch,
    discord::{Discord, GENERAL, LEADERSHIP},
    ingest::Capture,
    model::{Chat, HashEmbeddings, ScriptedChat},
    web::FakeWeb,
};
use crate::{composing, database::TestDatabase};

/// When every scenario starts.
pub const NOW: DateTime<Utc> = DateTime::from_timestamp(1_788_264_000, 0).unwrap();

/// A colleague's message about *their* project: the known wrong answer to any question about
/// somebody's own wallet or positions.
pub const COLLEAGUE_CRYPTO: &str = "Our project treasury 0xD5C95aF87F6e1E83507AC96b2eE4484B9AFEbDd5 holds the Uniswap liquidity for \
     the launch; the position is in range and the token price is on the roadmap";
pub const COFFEE: &str =
    "The coffee maker in the kitchen will be fixed on Friday by the facilities team";
pub const LEADERSHIP_SECRET: &str =
    "Layoffs plan: the reorganisation cuts the platform team in October";

/// Keys the hashes of email addresses.
pub const PROVISIONING_KEY: &str = "e2e-provisioning-email-key-0123456789";

/// Stands still until a scenario moves it.
#[derive(Clone)]
pub struct FakeClock(Arc<Mutex<DateTime<Utc>>>);

impl FakeClock {
    pub fn now(&self) -> DateTime<Utc> {
        *self.0.lock().unwrap()
    }

    pub fn set(&self, now: DateTime<Utc>) {
        *self.0.lock().unwrap() = now;
    }

    pub fn advance(&self, by: TimeDelta) -> DateTime<Utc> {
        let mut now = self.0.lock().unwrap();
        *now += by;
        *now
    }

    pub fn read(&self) -> Clock {
        let clock = self.clone();
        Arc::new(move || clock.now())
    }
}

/// A deployment with wallet and position lookups over a key that is none. Everything else is what a
/// deployment gets by default. What a scenario depends on is named here.
const DEFAULTS: [(&str, &str); 10] = [
    ("LLM_API_KEY", "e2e-key"),
    ("WALLET_TOOLS_ENABLED", "true"),
    ("INFURA_KEY", "e2e-infura"),
    ("WEB_TOOLS_ENABLED", "false"),
    ("MARKET_TOOLS_ENABLED", "false"),
    ("TRACING_ENABLED", "false"),
    ("NOTIFICATIONS_ENABLED", "true"),
    ("SCHEDULED_TASKS_ENABLED", "false"),
    ("FEDERATION_SERVERS", ""),
    ("CHAT_MODEL_CAPABILITIES", ""),
];

pub fn settings(changes: &[(&str, &str)]) -> Settings {
    composing::settings(&[&DEFAULTS, changes].concat())
}

/// A tool server nobody scripted: opening it is a request that leaves the process.
struct NoServers(Arc<FakeWeb>);

impl NoServers {
    fn refuse(&self, server: &ServerConfig) -> anyhow::Result<Arc<dyn ToolSession>> {
        self.0
            .refused
            .lock()
            .push(format!("the MCP server {}", server.name));
        anyhow::bail!("{} is not listening", server.name)
    }
}

#[async_trait]
impl SessionFactory for NoServers {
    async fn open(&self, server: &ServerConfig) -> anyhow::Result<Arc<dyn ToolSession>> {
        self.refuse(server)
    }
}

#[async_trait]
impl KeyedSessionFactory for NoServers {
    async fn open(&self, server: &ServerConfig, _: &str) -> anyhow::Result<Arc<dyn ToolSession>> {
        self.refuse(server)
    }
}

/// An issuer's client that reaches nothing: its proxy is a port where nobody listens.
fn no_issuer() -> IssuerHttp {
    let proxy = reqwest::Proxy::all("http://127.0.0.1:1").unwrap();
    let client = reqwest::Client::builder().proxy(proxy);
    IssuerHttp::new(client, cyberdyneauth::TIMEOUT).unwrap()
}

type Change = Box<dyn FnOnce(&mut Edges)>;

/// What to start.
#[derive(Default)]
pub struct Deployment {
    changes: Vec<(String, String)>,
    edges: Option<Change>,
    seeded: bool,
}

impl Deployment {
    /// The default one with these variables changed, over an empty archive.
    pub fn with(changes: &[(&str, &str)]) -> Self {
        let owned = |(name, value): &(&str, &str)| ((*name).to_owned(), (*value).to_owned());
        Self {
            changes: changes.iter().map(owned).collect(),
            ..Self::default()
        }
    }

    /// The archive holds three messages of a colleague who has left.
    #[must_use]
    pub fn seeded(mut self) -> Self {
        self.seeded = true;
        self
    }

    #[must_use]
    pub fn edges(mut self, change: impl FnOnce(&mut Edges) + 'static) -> Self {
        self.edges = Some(Box::new(change));
        self
    }

    pub async fn start(self) -> E2EBot {
        let stopwatch = Stopwatch::start();
        composing::capture_logs();
        let changes: Vec<(&str, &str)> = self
            .changes
            .iter()
            .map(|(n, v)| (n.as_str(), v.as_str()))
            .collect();
        let settings = settings(&changes);
        let database = TestDatabase::new().await;
        let chat = Arc::new(ScriptedChat::default());
        let web = Arc::new(FakeWeb::default());
        let clock = FakeClock(Arc::new(Mutex::new(NOW)));
        let width = usize::try_from(settings.embedding_dimensions).unwrap();
        let mut edges = Edges {
            chat: Arc::new(Chat(chat.clone())),
            summary_chat: chat.clone(),
            embeddings: Arc::new(HashEmbeddings(width)),
            pool: database.pool(),
            http: web.clone(),
            clock: clock.read(),
            voice_fetcher: web.clone(),
            sessions: Arc::new(NoServers(web.clone())),
            keyed_sessions: Arc::new(NoServers(web.clone())),
            federation_auth: Environment::new(),
            issuer: no_issuer(),
            account_provisioner: None,
        };
        if let Some(change) = self.edges {
            change(&mut edges);
        }
        let discord = Discord::start().await;
        let ingest = Capture::build(settings.clone(), &edges, &discord, &chat);
        let environ = Environment::new();
        let process = assemble(settings, edges, discord.connection(), &environ)
            .await
            .unwrap();
        let bot = E2EBot::connect(
            process, discord, chat, web, clock, ingest, database, stopwatch,
        )
        .await;
        if self.seeded {
            bot.seed_corpus(&[
                (GENERAL, COLLEAGUE_CRYPTO, NOW - TimeDelta::days(2)),
                (GENERAL, COFFEE, NOW - TimeDelta::days(1)),
                (LEADERSHIP, LEADERSHIP_SECRET, NOW - TimeDelta::hours(3)),
            ])
            .await;
        }
        bot
    }
}

/// A moment in UTC.
pub fn utc(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(year, month, day, hour, minute, 0)
        .unwrap()
}
