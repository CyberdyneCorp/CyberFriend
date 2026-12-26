//! The model handles, and what is verified about them before anything is served.
use std::{collections::BTreeSet, sync::Arc};

use cyberfriend_adapters::{
    http::{HttpClient, HttpError},
    llm::{
        chat::{CHAT_ONLY, ChatConfig, OpenAICompatibleChat},
        embeddings::OpenAICompatibleEmbeddings,
        endpoint::{ApiError, Endpoint},
    },
};
use cyberfriend_core::{
    app::reasoning::{
        capabilities::{LOOP_STAGES, MissingCapabilityError, ModelCapability, Stage},
        errors::ConfigurationError,
    },
    ports::sources::EmbeddingClient,
};

use super::{allowlist::quoted, bounds::count, edges::outbound_http};
use crate::config::Settings;

pub const EMBEDDING_PROBE: &str = "capability probe";

/// Every stage the bot can reach, by name.
///
/// The loop's stages and not the fixed path's: routing decides per request, so a model that cannot
/// plan would fail on the first question that happens to route to the loop.
pub fn answering_stages() -> Vec<Stage> {
    let mut stages = LOOP_STAGES.to_vec();
    stages.sort_unstable_by_key(|stage| stage.as_str());
    stages
}

/// What the deployment says its endpoint provides, or `None` for what is known about the model name.
///
/// The declaration narrows as well: only the operator knows that an endpoint cannot do structured
/// output. Only `chat` is added back, because the configured chat model has it by definition.
pub fn declared_capabilities(
    settings: &Settings,
) -> Result<Option<BTreeSet<ModelCapability>>, ConfigurationError> {
    let named = &settings.chat_model_capabilities;
    if named.is_empty() {
        return Ok(None);
    }
    let unknown: Vec<_> = named
        .iter()
        .filter(|name| ModelCapability::parse(name).is_none())
        .map(|name| quoted(name))
        .collect();
    if !unknown.is_empty() {
        let mut known = ModelCapability::ALL.map(ModelCapability::as_str);
        known.sort_unstable();
        return Err(ConfigurationError(format!(
            "unknown model capability {}; CHAT_MODEL_CAPABILITIES accepts {}",
            unknown.join(", "),
            known.join(", ")
        )));
    }
    let declared = named.iter().filter_map(|name| ModelCapability::parse(name));
    Ok(Some(declared.chain([ModelCapability::Chat]).collect()))
}

/// The endpoint behind `LLM_BASE_URL`, with its key.
pub(super) fn llm_endpoint(settings: &Settings, http: &Arc<dyn HttpClient>) -> Endpoint {
    Endpoint::new(
        http.clone(),
        &settings.llm_base_url,
        settings.llm_api_key.expose(),
    )
}

/// The answering handle. Fails, naming the capability, if the model cannot serve every stage.
pub fn build_chat_model(
    settings: &Settings,
    http: &Arc<dyn HttpClient>,
) -> anyhow::Result<OpenAICompatibleChat> {
    let config = ChatConfig {
        provides: declared_capabilities(settings)?,
        scoring_model: Some(settings.extraction_model.clone()),
        ..ChatConfig::new(&settings.chat_model, answering_stages())
    };
    Ok(OpenAICompatibleChat::new(
        llm_endpoint(settings, http),
        config,
    )?)
}

/// The cheap handle the summariser writes with. It asks for plain text, which every chat model
/// provides, so a summariser can never refuse the deployment.
pub fn build_summary_model(
    settings: &Settings,
    http: &Arc<dyn HttpClient>,
) -> Result<OpenAICompatibleChat, MissingCapabilityError> {
    let config = ChatConfig {
        provides: Some(CHAT_ONLY.into()),
        ..ChatConfig::new(&settings.extraction_model, [])
    };
    OpenAICompatibleChat::new(llm_endpoint(settings, http), config)
}

/// The embedding handle of a process that sends nothing else out.
pub fn build_embeddings(settings: &Settings) -> anyhow::Result<OpenAICompatibleEmbeddings> {
    Ok(embeddings_over(settings, &outbound_http()?)?)
}

/// The embedding handle, over a client the process already has.
pub fn embeddings_over(
    settings: &Settings,
    http: &Arc<dyn HttpClient>,
) -> Result<OpenAICompatibleEmbeddings, ConfigurationError> {
    Ok(OpenAICompatibleEmbeddings::new(
        llm_endpoint(settings, http),
        &settings.embedding_model,
        count("EMBEDDING_DIMENSIONS", settings.embedding_dimensions)?,
    ))
}

/// Asks the endpoint once, at startup, how wide its vectors are.
///
/// The first batch in production would otherwise be an insert into a `vector(n)` column, which
/// reports a type error and not a model mismatch.
pub async fn verify_embedding_width(
    embeddings: &dyn EmbeddingClient,
    model: &str,
    expected: usize,
) -> anyhow::Result<()> {
    let model = quoted(model);
    let vectors = match embeddings.embed(&[EMBEDDING_PROBE.to_owned()]).await {
        Ok(vectors) => vectors,
        // An unreachable endpoint is not a misconfigured one, and must not be reported as one.
        Err(error) if is_transport(&error) => return Err(error),
        Err(error) => {
            return Err(ConfigurationError(format!("embedding model {model}: {error}")).into());
        }
    };
    let Some(vector) = vectors.first() else {
        return Err(ConfigurationError(format!(
            "embedding model {model} returned no vector for a probe; the endpoint cannot be used \
             for retrieval"
        ))
        .into());
    };
    let width = vector.len();
    if width != expected {
        return Err(ConfigurationError(format!(
            "embedding model {model} returns {width} dimensions, but the schema pins {expected}; \
             changing the model requires a reindex"
        ))
        .into());
    }
    Ok(())
}

fn is_transport(error: &anyhow::Error) -> bool {
    error.is::<ApiError>() || error.is::<HttpError>() || error.is::<std::io::Error>()
}
