//! The answer path, from the corpus to the service the bot asks.
use std::{sync::Arc, time::Duration};

use cyberfriend_adapters::{
    discord::{
        acl::{DiscordAclResolver, DiscordAudienceResolver, GuildSource},
        profile::DiscordProfileResolver,
    },
    http::HttpClient,
    llm::{endpoint::Endpoint, transcription::OpenAICompatibleTranscriber},
};
use cyberfriend_core::{
    app::{
        alert_requests::AlertRequests,
        ask::AskService,
        asks::{answering::ObligationAnswerService, obligations::ObligationService},
        authorization::ConfirmationLedger,
        catchup::CatchUpService,
        clock::Clock,
        confirmation::{ConfirmationDesk, DEFAULT_RESPONSE_WINDOW},
        conversation::Conversations,
        documents::ports::ContentFetcher,
        facts::PersonalFactsService,
        limits::RateLimiter,
        personal_keys::PersonalKeys,
        reasoning::{
            contract::{NoRunTracer, RunTracer},
            ports::{ChatModel, RetrievalTool, ToolSurface},
            retrieval::{CorpusRetrieval, WithheldRetrieval, discord_urls},
            service::{AnswerServiceParts, ReasoningAnswerService, build_answer_service},
            stages::ModelSynthesizer,
            tracing::TracedAnswerService,
        },
        said_by::SaidByService,
        scope::ScopeProvider,
        self_description::{
            ALERTS, ALWAYS_AVAILABLE, Capabilities, Command, NOTIFICATIONS, SCHEDULED,
            SelfDescriptionAnswerService,
        },
        tracing_notice::TracingNotice,
        voice::{VoiceLimits, VoiceQuestions},
    },
    ports::{
        acl::{AclResolver, AudienceResolver},
        answers::{AnswerService, AskerProfileResolver},
        store::SearchBackend,
    },
};
use cyberfriend_postgres::{media_postgres::PostgresVoiceLedger, postgres::HybridSearch};
use sqlx::PgPool;

use super::{
    alerts::alerts_available,
    bounds::{count, seconds},
    edges::Edges,
    federation::{FederatedTools, build_federation, build_tool_proposer},
    models::{answering_stages, verify_embedding_width},
    obligations::{build_decision_answers, build_obligations},
    people::build_personal_keys,
    traces::build_tracer,
};
use crate::config::Settings;

/// The assembled answer path.
pub struct AnswerStack {
    pub search: Arc<dyn SearchBackend>,
    pub chat: Arc<dyn ChatModel>,
    /// What the bot asks a question of. Some questions are answered in front of `reasoning`, from
    /// rows or from configuration, and never reach retrieval.
    pub answers: Arc<dyn AnswerService>,
    pub reasoning: Arc<ReasoningAnswerService>,
    pub obligations: ObligationService,
    /// `None` without a working outbound surface. Carried so that the process can close its sessions
    /// and hand its ledger to the confirmation desk.
    pub federation: Option<FederatedTools>,
    /// `None` without `PERSONAL_SECRETS_KEY`: a key sent in a DM is then refused.
    pub personal_keys: Option<Arc<PersonalKeys>>,
    /// Carried so that a bare mention describes the same configuration as "what can you do?".
    pub capabilities: Capabilities,
    /// The tracer `answers` exports through, for the routes answered before that chain.
    pub tracer: Arc<dyn RunTracer>,
}

/// Assembles everything between the corpus and an answer, over `edges`.
///
/// `personal_facts` says whether this process keeps them, so "what can you do?" only offers to
/// remember a name where something will.
///
/// The embedding width is checked first: it can refuse the deployment, and a slow handshake with a
/// tool server must not stand in front of that.
pub async fn build_answer_stack(
    settings: &Settings,
    personal_facts: bool,
    edges: &Edges,
) -> anyhow::Result<AnswerStack> {
    let pool = &edges.pool;
    let width = count("EMBEDDING_DIMENSIONS", settings.embedding_dimensions)?;
    verify_embedding_width(&*edges.embeddings, &settings.embedding_model, width).await?;

    let search: Arc<dyn SearchBackend> =
        Arc::new(HybridSearch::new(pool.clone(), edges.embeddings.clone()));
    let proposer = build_tool_proposer(settings, &*edges.chat);
    let calls_tools = proposer.is_some();
    let personal_keys = build_personal_keys(settings, pool).map(Arc::new);
    let federation = build_federation(settings, edges, proposer, personal_keys.clone()).await?;
    let tool_names: Vec<String> = federation.as_ref().map_or_else(Vec::new, |federation| {
        let names = federation.federation.registration().names();
        names.into_iter().collect()
    });
    let stages: Vec<_> = answering_stages().iter().map(|s| s.as_str()).collect();
    tracing::info!(
        chat_model = settings.chat_model,
        embedding_model = settings.embedding_model,
        embedding_dimensions = settings.embedding_dimensions,
        ?stages,
        federated_tools = ?tool_names,
        // Whether a run can call one of those, as opposed to being shown it.
        federated_tool_calls = calls_tools,
        ask_min_confidence = settings.ask_min_confidence,
        "composition.answer_stack"
    );
    let built_tracer = build_tracer(settings, pool, &edges.http)?;
    tracing::info!(enabled = built_tracer.is_some(), "composition.tracing");
    let tracer = built_tracer.unwrap_or_else(|| Arc::new(NoRunTracer));

    let chat: Arc<dyn ChatModel> = edges.chat.clone();
    let tools = federation
        .as_ref()
        .map(|federation| -> Arc<dyn ToolSurface> { federation.surface.clone() });
    let reasoning = Arc::new(build_answers(
        corpus_retrieval(settings, &search),
        chat.clone(),
        tools,
        edges.clock.clone(),
    ));
    let capabilities = deployment_capabilities(settings, tool_names, personal_facts);
    let answers = front_door(settings, edges, reasoning.clone(), &capabilities, &tracer)?;
    Ok(AnswerStack {
        search,
        chat,
        answers,
        reasoning,
        obligations: build_obligations(settings, pool)?,
        federation,
        personal_keys,
        capabilities,
        tracer,
    })
}

/// The services in front of the reasoning one, outermost first: the tracer, which sees every answer
/// whichever service gave it; the self-description, before anything can search the corpus for it; then
/// asks and decisions, which are a filter over rows that embedding the sentence would miss.
fn front_door(
    settings: &Settings,
    edges: &Edges,
    reasoning: Arc<ReasoningAnswerService>,
    capabilities: &Capabilities,
    tracer: &Arc<dyn RunTracer>,
) -> anyhow::Result<Arc<dyn AnswerService>> {
    let clock = || edges.clock.clone();
    let embeddings = edges.embeddings.clone();
    let decisions = build_decision_answers(settings, &edges.pool, embeddings, reasoning, clock());
    let obligations = build_obligations(settings, &edges.pool)?;
    let asked = ObligationAnswerService::new(obligations, Arc::new(decisions)).with_clock(clock());
    let described = SelfDescriptionAnswerService::new(Arc::new(asked), capabilities.clone());
    Ok(Arc::new(TracedAnswerService::new(
        Arc::new(described),
        tracer.clone(),
    )))
}

/// The answer service itself: both paths, over one retrieval tool. `tools` offers, proposes and
/// invokes as one object, so what decides what a run may call is what calls it.
pub fn build_answers(
    retrieval: Arc<dyn RetrievalTool>,
    chat: Arc<dyn ChatModel>,
    tools: Option<Arc<dyn ToolSurface>>,
    clock: Clock,
) -> ReasoningAnswerService {
    let parts = AnswerServiceParts {
        tools,
        clock: Some(clock),
        ..AnswerServiceParts::default()
    };
    build_answer_service(retrieval, chat, parts)
}

fn corpus_retrieval(settings: &Settings, search: &Arc<dyn SearchBackend>) -> Arc<CorpusRetrieval> {
    let urls = discord_urls(settings.discord_guild_id);
    Arc::new(CorpusRetrieval::new(search.clone(), urls))
}

/// The commands this deployment registers. Listing one whose feature is off tells somebody to use a
/// command Discord will not show them.
pub fn available_commands(settings: &Settings) -> Vec<Command> {
    let mut commands = ALWAYS_AVAILABLE.to_vec();
    if settings.notifications_enabled {
        commands.push(NOTIFICATIONS);
    }
    if settings.scheduled_tasks_enabled {
        commands.extend(SCHEDULED);
    }
    if alerts_available(settings) {
        commands.extend(ALERTS);
    }
    commands
}

/// What "what can you do?" describes.
///
/// `external_tools` are the registered names, not the settings that asked for them: a wallet tool
/// switched on without an Infura key is not registered, and must not be promised.
pub fn deployment_capabilities(
    settings: &Settings,
    external_tools: Vec<String>,
    personal_facts: bool,
) -> Capabilities {
    let is_traced = settings.tracing_enabled;
    Capabilities {
        external_tools,
        commands: available_commands(settings),
        personal_facts,
        // Without extraction "what do I need to do?" would only ever hear that nothing was asked.
        obligations: settings.ask_extraction_enabled,
        voice_questions: settings.voice_questions_enabled,
        trace_retention_days: is_traced.then_some(settings.trace_retention_days),
    }
}

/// "What did I miss in #x". It narrows the viewer it is handed and never widens it.
pub fn build_catch_up(
    settings: &Settings,
    search: &Arc<dyn SearchBackend>,
    chat: Arc<dyn ChatModel>,
    clock: Clock,
) -> CatchUpService {
    let writer = Arc::new(ModelSynthesizer::new(chat, clock.clone()));
    CatchUpService::new(corpus_retrieval(settings, search), writer).with_clock(clock)
}

/// "What did Ana say about X last week", with the search backend as the name lookup too.
pub fn build_said_by(
    settings: &Settings,
    search: &Arc<dyn SearchBackend>,
    chat: Arc<dyn ChatModel>,
    clock: Clock,
) -> SaidByService {
    let writer = Arc::new(ModelSynthesizer::new(chat, clock.clone()));
    let retrieval = corpus_retrieval(settings, search);
    SaidByService::new(retrieval, writer, search.clone(), settings.answer_timezone)
        .with_clock(clock)
}

/// Voice questions in DMs, or `None` when the switch is off: nothing is then built that could reach
/// the transcription endpoint.
pub fn build_voice_questions(
    settings: &Settings,
    pool: &PgPool,
    http: &Arc<dyn HttpClient>,
    fetcher: Arc<dyn ContentFetcher>,
    clock: Clock,
) -> anyhow::Result<Option<VoiceQuestions>> {
    let key = settings.media_api_key.as_ref();
    let Some(key) = key.filter(|_| settings.voice_questions_enabled) else {
        return Ok(None);
    };
    let person_minutes = settings.voice_person_monthly_minutes;
    let overall_minutes = settings.media_audio_monthly_minutes;
    let limits = VoiceLimits {
        max_seconds: settings.voice_max_seconds,
        max_bytes: count("VOICE_MAX_BYTES", settings.voice_max_bytes)?,
        person_monthly_seconds: person_minutes.saturating_mul(60),
        overall_monthly_seconds: overall_minutes.saturating_mul(60),
    };
    tracing::info!(
        model = settings.media_audio_model,
        max_seconds = limits.max_seconds,
        person_monthly_minutes = person_minutes,
        monthly_minutes = overall_minutes,
        "composition.voice_questions"
    );
    let timeout: Duration = seconds("MEDIA_TIMEOUT_SECONDS", settings.media_timeout_seconds)?;
    let endpoint =
        Endpoint::new(http.clone(), &settings.media_base_url, key.expose()).with_timeout(timeout);
    let transcriber = OpenAICompatibleTranscriber::new(endpoint, &settings.media_audio_model);
    let ledger = Arc::new(PostgresVoiceLedger::new(pool.clone()));
    let voice = VoiceQuestions::new(Arc::new(transcriber), fetcher, ledger, limits, timeout);
    Ok(Some(voice.with_clock(clock)))
}

/// Who may read what, and who is asking, resolved from live guild state.
///
/// Until the gateway connects that state is empty, so everything resolves to nobody and nothing.
#[derive(Clone)]
pub struct GuildReaders {
    pub acl: Arc<dyn AclResolver>,
    pub audiences: Arc<dyn AudienceResolver>,
    /// Only ever asked about the asker.
    pub profiles: Arc<dyn AskerProfileResolver>,
}

impl GuildReaders {
    /// Both resolvers over one scope: with two, one of them could go on reading a channel the other
    /// has stopped reading.
    pub fn over(guild: GuildSource, scope: Arc<dyn ScopeProvider>) -> Self {
        let source = guild.clone();
        Self {
            acl: Arc::new(DiscordAclResolver::new(guild.clone(), scope.clone())),
            audiences: DiscordAudienceResolver::new(guild, scope),
            profiles: Arc::new(DiscordProfileResolver::new(Arc::new(move || {
                source.guild()
            }))),
        }
    }
}

/// What an [`AskService`] can do beyond answering. Each part left out makes a feature unavailable,
/// never an answer wider.
#[derive(Default)]
pub struct AskParts {
    /// Lets the withheld-evidence notice search what the asker can read and the audience cannot.
    pub search: Option<Arc<dyn SearchBackend>>,
    /// The federation's own ledger. A desk over another one collects approvals that nothing checks.
    pub confirmations: Option<Arc<ConfirmationLedger>>,
    pub conversations: Option<Arc<Conversations>>,
    pub facts: Option<Arc<PersonalFactsService>>,
    pub personal_keys: Option<Arc<PersonalKeys>>,
    pub catchup: Option<Arc<CatchUpService>>,
    pub said_by: Option<Arc<SaidByService>>,
    pub alerts: Option<Arc<AlertRequests>>,
    /// The answer stack's tracer, for the routes answered before it.
    pub tracer: Option<Arc<dyn RunTracer>>,
    pub tracing_notice: Option<Arc<TracingNotice>>,
}

/// The use case the bot serves, over whichever answer service it is given.
pub fn build_ask_service(
    readers: GuildReaders,
    answers: Arc<dyn AnswerService>,
    parts: AskParts,
    clock: Clock,
) -> AskService {
    let limiter = Arc::new(RateLimiter::default());
    let mut asks = AskService::new(readers.acl, readers.audiences, answers, limiter)
        .with_profiles(readers.profiles)
        .with_clock(clock.clone());
    if let Some(tracer) = parts.tracer {
        asks = asks.with_tracer(tracer);
    }
    if let Some(search) = parts.search {
        asks = asks.with_withheld_probe(Arc::new(WithheldRetrieval::new(search)));
    }
    if let Some(ledger) = parts.confirmations {
        asks = asks.with_desk(ConfirmationDesk::new(
            ledger,
            DEFAULT_RESPONSE_WINDOW,
            clock,
        ));
    }
    if let Some(conversations) = parts.conversations {
        asks = asks.with_conversations(conversations);
    }
    if let Some(facts) = parts.facts {
        asks = asks.with_facts(facts);
    }
    if let Some(keys) = parts.personal_keys {
        asks = asks.with_personal_keys(keys);
    }
    if let Some(catchup) = parts.catchup {
        asks = asks.with_catchup(catchup);
    }
    if let Some(said_by) = parts.said_by {
        asks = asks.with_said_by(said_by);
    }
    if let Some(alerts) = parts.alerts {
        asks = asks.with_alerts(alerts);
    }
    if let Some(notice) = parts.tracing_notice {
        asks = asks.with_tracing_notice(notice);
    }
    asks
}
