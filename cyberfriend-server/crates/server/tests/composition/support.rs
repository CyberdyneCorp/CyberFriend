//! Fakes for the edges, and a guild to ask questions in. Holds no tests.
use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap},
    io,
    sync::{Arc, LazyLock, Once},
    time::Duration,
};

use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use cyberfriend_adapters::{
    accounts::cyberdyneauth,
    discord::{
        acl::GuildSource,
        cache::{Cache, Guild},
    },
    documents::http::BoundedHttpFetcher,
    http::{HttpClient, HttpError, Request, Response},
    mcp_client::{
        config::ServerConfig,
        personal_auth::KeyedSessions,
        session::{DiscoveredTool, SessionFactory, ToolResult, ToolSession},
    },
    oidc_client::IssuerHttp,
};
use cyberfriend_core::{
    app::{
        ask::{AskOptions, AskRequest, AskService},
        authorization::{ActionOrigin, Arguments, EvidenceContext, InvocationRequest, ToolEffect},
        clock::fixed_clock,
        reasoning::{
            capabilities::MissingCapabilityError,
            ports::{
                ChatModel, JsonCompletion, TextCompletion, ToolCapableChat, ToolCompletion,
                ToolDefinition,
            },
        },
        scope::{ScopeProvider, StaticScope},
    },
    domain::{
        identity::{ChannelRef, PersonRef, Viewer},
        messages::Message,
        search::{PersonCandidate, RelevanceSource, SearchHit, SearchQuery},
    },
    ports::{
        answers::{Answer, AnswerService, Question},
        sources::EmbeddingClient,
        store::SearchBackend,
    },
    testing::Shared,
};
use cyberfriend_postgres::connect::connect_options;
use cyberfriend_server::{
    composition::{Edges, GuildReaders},
    config::{ConfigError, Settings},
};
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};

pub const GUILD: i64 = 7;
pub const GENERAL: i64 = 100;
pub const LEADERSHIP: i64 = 300;
/// May read both channels.
pub const LEAD: i64 = 1;
/// May read only the first.
pub const STAFF: i64 = 3;

pub const SECRET: &str = "zzz-discord-bot-token-zzz";

pub static ALICE: LazyLock<PersonRef> = LazyLock::new(|| person(1001));
pub static MALLORY: LazyLock<PersonRef> = LazyLock::new(|| person(1666));

pub fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 3, 1, 12, 0, 0).unwrap()
}

pub fn person(id: i64) -> PersonRef {
    PersonRef::new("discord", id)
}

pub fn channel(id: i64) -> ChannelRef {
    ChannelRef::new("discord", id)
}

// --- settings -----------------------------------------------------------------------------------

/// Nothing listens on port 1.
const NO_DATABASE: &str = "postgresql+asyncpg://u:p@127.0.0.1:1/none";

pub fn variables(changes: &[(&str, &str)]) -> HashMap<String, String> {
    let base = [
        ("DISCORD_TOKEN", SECRET),
        ("DISCORD_GUILD_ID", "7"),
        ("DATABASE_URL", NO_DATABASE),
        ("LLM_API_KEY", "k"),
        ("INDEXED_CHANNEL_IDS", "100 300"),
    ];
    let all = base.iter().chain(changes);
    all.map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

pub fn load(changes: &[(&str, &str)]) -> Result<Settings, ConfigError> {
    Settings::from_variables(variables(changes))
}

pub fn settings(changes: &[(&str, &str)]) -> Settings {
    load(changes).unwrap()
}

/// Tracing to a Langfuse of its own.
pub const TRACED: [(&str, &str); 4] = [
    ("TRACING_ENABLED", "true"),
    ("LANGFUSE_HOST", "https://langfuse.example"),
    ("LANGFUSE_PUBLIC_KEY", "pk"),
    ("LANGFUSE_SECRET_KEY", "sk"),
];

/// A pool no query of which succeeds, and which says so quickly.
pub fn no_database() -> PgPool {
    PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(50))
        .connect_lazy_with(connect_options(NO_DATABASE).unwrap())
}

// --- edges --------------------------------------------------------------------------------------

/// Answers every request with `respond`, and keeps them.
pub struct Web {
    respond: Box<dyn Fn(&Request) -> Response + Send + Sync>,
    pub requests: Shared<Vec<Request>>,
}

impl Web {
    pub fn new(respond: impl Fn(&Request) -> Response + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            respond: Box::new(respond),
            requests: Shared::default(),
        })
    }

    /// The same document for everything.
    pub fn answering(status: u16, body: Value) -> Arc<Self> {
        Self::new(move |_| reply(status, &body))
    }

    pub fn hosts(&self) -> BTreeSet<String> {
        let requests = self.requests.lock();
        requests.iter().map(|r| r.host().to_owned()).collect()
    }
}

pub fn reply(status: u16, body: &Value) -> Response {
    Response {
        status,
        headers: http::HeaderMap::new(),
        body: body.to_string().into_bytes(),
    }
}

#[async_trait]
impl HttpClient for Web {
    async fn send(&self, request: Request) -> Result<Response, HttpError> {
        let response = (self.respond)(&request);
        self.requests.lock().push(request);
        Ok(response)
    }
}

pub fn sealed() -> Arc<dyn HttpClient> {
    Arc::new(|request: &Request| -> Result<Response, HttpError> {
        panic!("a request nobody expected, to {}", request.host())
    })
}

pub struct Embeddings {
    pub width: usize,
    pub vectors: usize,
}

impl Embeddings {
    pub fn of(width: usize) -> Arc<Self> {
        Arc::new(Self { width, vectors: 1 })
    }
}

#[async_trait]
impl EmbeddingClient for Embeddings {
    fn dimensions(&self) -> usize {
        self.width
    }

    async fn embed(&self, _texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
        Ok(vec![vec![0.0; self.width]; self.vectors])
    }
}

/// Finds everything sufficient and cites the windows it was shown.
///
/// It reads their ids out of the prompt, so an answer it grounds rests on evidence the run actually
/// retrieved.
#[derive(Default)]
pub struct Chat {
    pub schemas: Shared<Vec<String>>,
    pub systems: Shared<Vec<String>>,
    /// What each structured call was asked, evidence included.
    pub shown: Shared<Vec<String>>,
}

impl Chat {
    /// The schema and the system prompt of every structured call.
    pub fn prompts(&self) -> Vec<(String, String)> {
        self.schemas
            .get()
            .into_iter()
            .zip(self.systems.get())
            .collect()
    }
}

fn completion(data: Value) -> JsonCompletion {
    JsonCompletion {
        data: arguments(data),
        ..JsonCompletion::default()
    }
}

#[async_trait]
impl ChatModel for Chat {
    async fn complete_json(
        &self,
        system: &str,
        user: &str,
        _schema: &Value,
        schema_name: &str,
    ) -> anyhow::Result<JsonCompletion> {
        self.schemas.lock().push(schema_name.to_owned());
        self.systems.lock().push(system.to_owned());
        self.shown.lock().push(user.to_owned());
        let shown = user.split("window_id=").skip(1).filter_map(|rest| {
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            digits.parse::<i64>().ok()
        });
        Ok(completion(match schema_name {
            "evidence_verdict" => {
                json!({"verdict": "sufficient", "score": 0.9, "suggested_query": null})
            }
            "question_plan" => json!({"sub_questions": ["what happened with the deploy"]}),
            _ => json!({
                "text": "The deploy was rolled back at noon.",
                "cited_window_ids": shown.collect::<Vec<_>>(),
            }),
        }))
    }

    async fn complete_text(&self, _system: &str, _user: &str) -> anyhow::Result<TextCompletion> {
        Ok(TextCompletion::default())
    }

    async fn complete_with_tools(
        &self,
        _system: &str,
        _user: &str,
        _tools: &[ToolDefinition],
    ) -> anyhow::Result<ToolCompletion> {
        Ok(ToolCompletion::default())
    }
}

impl ToolCapableChat for Chat {
    fn tool_caller(&self) -> Result<Arc<dyn ChatModel>, MissingCapabilityError> {
        Ok(Arc::new(Self::default()))
    }
}

/// Edges that reach nothing, over a clock that stands still.
pub fn edges() -> Edges {
    Edges {
        chat: Arc::new(Chat::default()),
        summary_chat: Arc::new(Chat::default()),
        embeddings: Embeddings::of(1536),
        pool: no_database(),
        http: sealed(),
        clock: fixed_clock(now()),
        voice_fetcher: Arc::new(BoundedHttpFetcher::without_redirects().unwrap()),
        sessions: Fakes::none(),
        keyed_sessions: Arc::new(KeyedSessions),
        federation_auth: HashMap::new(),
        issuer: IssuerHttp::new(reqwest::Client::builder(), cyberdyneauth::TIMEOUT).unwrap(),
        account_provisioner: None,
    }
}

pub fn edges_over(web: &Arc<Web>) -> Edges {
    Edges {
        http: web.clone(),
        ..edges()
    }
}

pub fn edges_with(server: &str, session: &Arc<FakeSession>) -> Edges {
    Edges {
        sessions: Fakes::one(server, session),
        ..edges()
    }
}

/// [`edges`], and the database.
pub fn edges_on(pool: PgPool) -> Edges {
    Edges { pool, ..edges() }
}

// --- a tool server ------------------------------------------------------------------------------

pub fn tool(name: &str, description: &str, effect: ToolEffect) -> DiscoveredTool {
    DiscoveredTool {
        name: name.to_owned(),
        description: description.to_owned(),
        effect,
        input_schema: Arguments::new(),
    }
}

pub fn read_tool(name: &str, description: &str) -> DiscoveredTool {
    tool(name, description, ToolEffect::ReadOnly)
}

#[derive(Default)]
pub struct FakeSession {
    pub tools: Vec<DiscoveredTool>,
    pub answer: Option<&'static str>,
    pub calls: Shared<Vec<(String, Arguments)>>,
}

impl FakeSession {
    pub fn offering<const N: usize>(tools: [DiscoveredTool; N]) -> Arc<Self> {
        Arc::new(Self {
            tools: tools.into(),
            ..Self::default()
        })
    }

    pub fn call_names(&self) -> Vec<String> {
        self.calls
            .lock()
            .iter()
            .map(|(name, _)| name.clone())
            .collect()
    }
}

#[async_trait]
impl ToolSession for FakeSession {
    async fn list_tools(&self) -> anyhow::Result<Vec<DiscoveredTool>> {
        Ok(self.tools.clone())
    }

    async fn call_tool(&self, name: &str, arguments: &Arguments) -> anyhow::Result<ToolResult> {
        self.calls.lock().push((name.to_owned(), arguments.clone()));
        Ok(ToolResult {
            text: self
                .answer
                .map_or_else(|| format!("{name} says hello"), str::to_owned),
            is_error: false,
            personal: false,
        })
    }

    async fn close(&self) {}
}

/// Opens the named fake, or fails the way an unreachable server does.
pub struct Fakes(HashMap<String, Arc<FakeSession>>);

impl Fakes {
    pub fn none() -> Arc<Self> {
        Arc::new(Self(HashMap::new()))
    }

    pub fn one(server: &str, session: &Arc<FakeSession>) -> Arc<Self> {
        Arc::new(Self(HashMap::from([(server.to_owned(), session.clone())])))
    }
}

#[async_trait]
impl SessionFactory for Fakes {
    async fn open(&self, server: &ServerConfig) -> anyhow::Result<Arc<dyn ToolSession>> {
        match self.0.get(&server.name) {
            Some(session) => Ok(session.clone()),
            None => anyhow::bail!("{} is not listening", server.name),
        }
    }
}

/// What a call sends, from `json!({...})`.
pub fn arguments(value: Value) -> Arguments {
    let Value::Object(arguments) = value else {
        panic!("not an object: {value}")
    };
    arguments
}

/// `requester`'s own call.
pub fn call(requester: &PersonRef, question: &str, tool: &str, sent: Value) -> InvocationRequest {
    InvocationRequest {
        requester: requester.clone(),
        question: question.to_owned(),
        qualified_name: tool.to_owned(),
        arguments: arguments(sent),
        origin: ActionOrigin::RequesterRequest,
        evidence: EvidenceContext::default(),
        asker_values: BTreeSet::new(),
        private: false,
        direct: false,
    }
}

// --- a corpus -----------------------------------------------------------------------------------

pub fn hit(window_id: i64, channel_id: i64, text: &str) -> SearchHit {
    SearchHit {
        window_id,
        channel: channel(channel_id),
        text: text.to_owned(),
        starts_at: now(),
        ends_at: now(),
        score: 0.016,
        relevance_source: RelevanceSource::FusedRrf,
        message_ids: vec![window_id * 10],
        author_display: String::new(),
    }
}

/// Filters as the real store's WHERE clause does, so a test can claim that a restricted channel was
/// never read, and not merely that something dropped it later.
#[derive(Default)]
pub struct Corpus {
    pub hits: Vec<SearchHit>,
    pub people: Vec<PersonCandidate>,
    pub fail: bool,
    pub viewers: Shared<Vec<Viewer>>,
    pub queries: Shared<Vec<SearchQuery>>,
}

impl Corpus {
    pub fn holding<const N: usize>(hits: [SearchHit; N]) -> Arc<Self> {
        Arc::new(Self {
            hits: hits.into(),
            ..Self::default()
        })
    }
}

#[async_trait]
impl SearchBackend for Corpus {
    async fn search(&self, viewer: &Viewer, query: &SearchQuery) -> anyhow::Result<Vec<SearchHit>> {
        anyhow::ensure!(!self.fail, "the database did not answer");
        self.viewers.lock().push(viewer.clone());
        self.queries.lock().push(query.clone());
        let readable = |hit: &&SearchHit| viewer.visible_channels.contains(&hit.channel);
        Ok(self.hits.iter().filter(readable).cloned().collect())
    }

    async fn thread_context(
        &self,
        _viewer: &Viewer,
        _platform_message_id: i64,
        _radius: usize,
    ) -> anyhow::Result<Vec<Message>> {
        Ok(Vec::new())
    }

    async fn list_channels(&self, _viewer: &Viewer) -> anyhow::Result<Vec<ChannelRef>> {
        Ok(Vec::new())
    }

    async fn people_named(
        &self,
        _viewer: &Viewer,
        name: &str,
        _limit: usize,
    ) -> anyhow::Result<Vec<PersonCandidate>> {
        let named = |person: &&PersonCandidate| person.display.eq_ignore_ascii_case(name);
        Ok(self.people.iter().filter(named).cloned().collect())
    }
}

/// Answers `text`, having consulted `#general`, and keeps what it was asked.
#[derive(Default)]
pub struct Answers {
    pub text: &'static str,
    pub seen: Shared<Vec<Question>>,
}

impl Answers {
    pub fn saying(text: &'static str) -> Arc<Self> {
        Arc::new(Self {
            text,
            seen: Shared::default(),
        })
    }
}

#[async_trait]
impl AnswerService for Answers {
    async fn answer(&self, question: &Question) -> anyhow::Result<Answer> {
        self.seen.lock().push(question.clone());
        Ok(Answer {
            text: self.text.to_owned(),
            consulted_channels: Some([channel(GENERAL)].into()),
            ..Answer::default()
        })
    }
}

// --- a guild ------------------------------------------------------------------------------------

const VIEW_AND_READ: u64 = (1 << 10) | (1 << 16);
const LEAD_ROLE: i64 = 50;

/// Everybody reads `#general` (100) and 200; the lead alone reads `#leadership` (300).
pub fn guild_payload() -> Value {
    let everything = VIEW_AND_READ.to_string();
    let open = |id: i64| json!({"id": id.to_string(), "type": 0, "name": format!("c{id}")});
    json!({
        "id": GUILD.to_string(),
        "name": "cyberdyne",
        "owner_id": "999",
        "member_count": 3,
        "roles": [
            {"id": GUILD.to_string(), "name": "@everyone", "position": 0, "permissions": everything},
            {"id": LEAD_ROLE.to_string(), "name": "lead", "position": 1, "permissions": "0"},
        ],
        "channels": [
            open(GENERAL),
            open(200),
            {
                "id": LEADERSHIP.to_string(), "type": 0, "name": "leadership",
                "permission_overwrites": [
                    {"id": GUILD.to_string(), "type": 0, "allow": "0", "deny": everything},
                    {"id": LEAD_ROLE.to_string(), "type": 0, "allow": everything, "deny": "0"},
                ],
            },
        ],
        "members": [
            {"user": {"id": LEAD.to_string(), "username": "lead"}, "roles": [LEAD_ROLE.to_string()]},
            {"user": {"id": STAFF.to_string(), "username": "staff"}, "roles": []},
            {"user": {"id": "1001", "username": "alice"}, "roles": []},
        ],
        "threads": [],
    })
}

pub fn guild() -> Arc<Guild> {
    let cache = Cache::default();
    cache.apply("GUILD_CREATE", &guild_payload());
    cache.guild(GUILD).expect("the guild was not taken in")
}

pub fn readers() -> GuildReaders {
    readers_within(Arc::new(StaticScope::new([GENERAL, LEADERSHIP])))
}

pub fn readers_within(scope: Arc<dyn ScopeProvider>) -> GuildReaders {
    let guild = guild();
    let source = GuildSource::plain(Arc::new(move || Some(guild.clone())));
    GuildReaders::over(source, scope)
}

/// What the bot answers `asker` with; `place` is a channel, or `None` for a direct message.
pub async fn ask(asks: &AskService, asker: i64, text: &str, place: Option<i64>) -> Answer {
    let request = AskRequest {
        asker: person(asker),
        text: text.to_owned(),
        destination: place.map(channel),
        location_id: place.unwrap_or(asker),
    };
    let outcome = asks.ask(&request, AskOptions::default()).await.unwrap();
    outcome.scoped.unwrap().answer
}

// --- logs ---------------------------------------------------------------------------------------

thread_local! {
    static CAPTURED: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

struct ThisThread;

impl io::Write for ThisThread {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        CAPTURED.with_borrow_mut(|captured| captured.extend_from_slice(data));
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Starts keeping what this thread logs.
///
/// One subscriber for the whole process: with one per test, a log line that another thread is the
/// first to reach stays switched off for every test.
pub fn capture_logs() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        tracing_subscriber::fmt()
            .json()
            .flatten_event(true)
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(|| ThisThread)
            .init();
        tracing::callsite::rebuild_interest_cache();
    });
    CAPTURED.take();
}

/// Everything logged since [`capture_logs`], one JSON document a line.
pub fn logged() -> String {
    String::from_utf8(CAPTURED.take()).unwrap()
}

/// The events of one name in `log`.
pub fn events(log: &str, name: &str) -> Vec<Value> {
    let lines = log.lines().map(|line| serde_json::from_str(line).unwrap());
    lines
        .filter(|event: &Value| event["message"] == name)
        .collect()
}
