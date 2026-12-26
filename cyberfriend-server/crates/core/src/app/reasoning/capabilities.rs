//! What each stage needs from the model, checked before anything serves.
//!
//! An OpenAI-compatible endpoint may front anything, and structured-output and tool-calling
//! behaviour vary materially. A stage that needs structured output from a model that only
//! approximates it fails on request four hundred, in production, with malformed JSON. So the
//! composition root declares what the deployed model provides, the enabled stages declare what they
//! need, and a mismatch is a boot failure naming the capability and the stages that wanted it.
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ModelCapability {
    Chat,
    /// Schema-constrained JSON, not "usually returns JSON if asked nicely".
    StructuredOutput,
    ToolCalling,
}

impl ModelCapability {
    pub const ALL: [Self; 3] = [Self::Chat, Self::StructuredOutput, Self::ToolCalling];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::StructuredOutput => "structured_output",
            Self::ToolCalling => "tool_calling",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|capability| capability.as_str() == text)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Stage {
    Route,
    Plan,
    Evaluate,
    Synthesize,
    Score,
    FederatedTools,
}

impl Stage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Route => "route",
            Self::Plan => "plan",
            Self::Evaluate => "evaluate",
            Self::Synthesize => "synthesize",
            Self::Score => "score",
            Self::FederatedTools => "federated_tools",
        }
    }

    pub fn capabilities(self) -> &'static [ModelCapability] {
        match self {
            // Routing is lexical, which is why routine questions do not pay for a model.
            Self::Route => &[],
            Self::Plan | Self::Evaluate | Self::Synthesize | Self::Score => {
                &[ModelCapability::Chat, ModelCapability::StructuredOutput]
            }
            Self::FederatedTools => &[ModelCapability::Chat, ModelCapability::ToolCalling],
        }
    }
}

pub const FIXED_PATH_STAGES: [Stage; 3] = [Stage::Route, Stage::Evaluate, Stage::Synthesize];
pub const LOOP_STAGES: [Stage; 4] = [
    Stage::Route,
    Stage::Evaluate,
    Stage::Synthesize,
    Stage::Plan,
];

/// The cheap handle's stages. Per-candidate scoring fires once per surviving candidate and needs
/// none of the deliberation the main judge does, so it runs on a second, cheaper model.
pub const SCORING_STAGES: [Stage; 1] = [Stage::Score];

/// Raised at construction. Names the capability, never just "unsupported".
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct MissingCapabilityError(pub String);

pub fn required_capabilities(stages: &[Stage]) -> BTreeSet<ModelCapability> {
    let needed = stages.iter().flat_map(|stage| stage.capabilities());
    needed.copied().collect()
}

/// Each missing capability, with the stages that wanted it.
pub fn missing_capabilities(
    stages: &[Stage],
    provides: &BTreeSet<ModelCapability>,
) -> BTreeMap<ModelCapability, BTreeSet<Stage>> {
    let mut wanted: BTreeMap<_, BTreeSet<_>> = BTreeMap::new();
    for stage in stages {
        for capability in stage.capabilities() {
            if !provides.contains(capability) {
                wanted.entry(*capability).or_default().insert(*stage);
            }
        }
    }
    wanted
}

/// Refuses to start when the configured model cannot serve an enabled stage.
pub fn validate_model_capabilities(
    model: &str,
    provides: &BTreeSet<ModelCapability>,
    stages: &[Stage],
) -> Result<(), MissingCapabilityError> {
    let missing = missing_capabilities(stages, provides);
    if missing.is_empty() {
        return Ok(());
    }
    let detail = |(capability, wanting): (&ModelCapability, &BTreeSet<Stage>)| {
        let mut names: Vec<_> = wanting.iter().map(|stage| stage.as_str()).collect();
        names.sort_unstable();
        let names = names.join(", ");
        format!("{} (required by {names})", capability.as_str())
    };
    let detail: Vec<_> = missing.iter().map(detail).collect();
    Err(MissingCapabilityError(format!(
        "model '{model}' is missing required capability: {}",
        detail.join("; ")
    )))
}
