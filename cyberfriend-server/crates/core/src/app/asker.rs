//! The asker's own profile and facts, rendered for a prompt as data.
//!
//! A nickname is text any member types for themselves, so both are attacker-controlled the moment
//! they reach a prompt. They are rendered the way evidence is: behind a delimiter whose id is drawn
//! for this render, with delimiter-shaped spans neutralised, as a JSON object, so a nickname
//! containing "\nroles: [admin]" stays one string value.
//!
//! The renderer takes the whole [`Question`] so it can refuse a profile that belongs to anyone but
//! the asker. Facts carry their owner and are held to the same rule. Contact details reach a prompt
//! only in a direct message, where the one reader is their owner; whoever fills [`AskerFacts`]
//! leaves them out of a channel prompt.
//!
//! Facts arrive out of band, through [`answering_with_facts`], because `Question` is the answer
//! port's shape.
use serde_json::{Map, Value};

pub use super::reasoning::prompts::ASKER_NOTICE;
use super::reasoning::stages::{as_untrusted, fence_id};
use crate::{
    domain::identity::PersonRef,
    ports::answers::{AskerProfile, Question},
    pyjson,
};

// The adapter caps too; this is the boundary that holds whatever adapter produced the profile.
pub const MAX_FIELD_CHARS: usize = 100;
pub const MAX_ROLES: usize = 20;

/// The asker's facts a prompt may carry, and whose they are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskerFacts {
    pub person: PersonRef,
    pub preferred_name: Option<String>,
    pub preferred_language: Option<String>,
    /// An ISO 4217 code: what the tools add a second figure in.
    pub preferred_currency: Option<String>,
    pub full_name: Option<String>,
    // Direct messages only from here on; never set for a channel prompt.
    pub email: Option<String>,
    pub phone: Option<String>,
    pub home_address: Option<String>,
    pub birth_date: Option<String>,
    pub eth_wallets: Vec<String>,
    pub btc_wallets: Vec<String>,
}

impl AskerFacts {
    pub fn new(person: PersonRef) -> Self {
        Self {
            person,
            preferred_name: None,
            preferred_language: None,
            preferred_currency: None,
            full_name: None,
            email: None,
            phone: None,
            home_address: None,
            birth_date: None,
            eth_wallets: Vec::new(),
            btc_wallets: Vec::new(),
        }
    }

    /// What is set, by name, each value capped and defanged.
    fn fields(&self) -> Map<String, Value> {
        let single = [
            ("preferred_name", &self.preferred_name),
            ("preferred_language", &self.preferred_language),
            ("preferred_currency", &self.preferred_currency),
            ("full_name", &self.full_name),
            ("email", &self.email),
            ("phone", &self.phone),
            ("home_address", &self.home_address),
            ("birth_date", &self.birth_date),
        ];
        // A list per wallet kind: joined into one string, five addresses would overrun the
        // per-field cap and be cut mid-address.
        let several = [
            ("eth_wallets", &self.eth_wallets),
            ("btc_wallets", &self.btc_wallets),
        ];
        let single = single
            .into_iter()
            .filter_map(|(name, value)| Some((name.to_owned(), field(value.as_ref()?))));
        let several = several
            .into_iter()
            .filter(|(_, values)| !values.is_empty())
            .map(|(name, values)| (name.to_owned(), values.iter().map(|v| field(v)).collect()));
        single.chain(several).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.fields().is_empty()
    }
}

tokio::task_local! {
    static FACTS: Option<AskerFacts>;
}

/// Makes `facts` the asker's facts while `answer` runs, so the next asker never inherits them.
///
/// Holds for everything `answer` awaits, but not for a task it spawns.
pub async fn answering_with_facts<F: Future>(facts: Option<AskerFacts>, answer: F) -> F::Output {
    FACTS.scope(facts, answer).await
}

pub fn current_facts() -> Option<AskerFacts> {
    FACTS.try_with(Clone::clone).ok().flatten()
}

fn field(value: &str) -> Value {
    as_untrusted(value, MAX_FIELD_CHARS).into()
}

pub fn open_asker_delimiter(fence_id: &str) -> String {
    format!("<<<ASKER fence={fence_id}>>>")
}

pub fn close_asker_delimiter(fence_id: &str) -> String {
    format!("<<<END ASKER fence={fence_id}>>>")
}

fn payload(profile: Option<&AskerProfile>, facts: Option<&AskerFacts>) -> String {
    let mut fields = Map::new();
    if let Some(profile) = profile {
        let nickname = profile.nickname.as_deref().filter(|name| !name.is_empty());
        let roles = profile.role_names.iter().take(MAX_ROLES);
        fields.insert("display_name".into(), field(&profile.display_name));
        fields.insert("nickname".into(), nickname.map_or(Value::Null, field));
        fields.insert("role_names".into(), roles.map(|name| field(name)).collect());
    }
    fields.extend(facts.into_iter().flat_map(AskerFacts::fields));
    pyjson::dumps_unicode(&fields)
}

/// The asker's profile and facts as a fenced block, or "" when there are none.
///
/// Also "" when the profile is for a different person than the asker, which is a wiring bug and is
/// refused rather than rendered. Callers put [`ASKER_NOTICE`] in the system prompt and this block in
/// the user prompt.
pub fn render_asker_context(question: &Question) -> String {
    let asker = &question.asker.person;
    let profile = question.asker_profile.as_ref();
    if let Some(profile) = profile
        && profile.person != *asker
    {
        tracing::warn!(
            asker = asker.platform_user_id,
            profile = profile.person.platform_user_id,
            "asker.profile_mismatch"
        );
        return String::new();
    }
    let facts = owned_facts(asker);
    if profile.is_none() && facts.is_none() {
        return String::new();
    }
    let fence_id = fence_id();
    format!(
        "{}\n{}\n{}",
        open_asker_delimiter(&fence_id),
        payload(profile, facts.as_ref()),
        close_asker_delimiter(&fence_id)
    )
}

/// The current facts, if they are the asker's own and say anything.
fn owned_facts(asker: &PersonRef) -> Option<AskerFacts> {
    let facts = current_facts().filter(|facts| !facts.is_empty())?;
    if facts.person != *asker {
        // Another person's name must never be how this asker is addressed.
        tracing::warn!(
            asker = asker.platform_user_id,
            facts = facts.person.platform_user_id,
            "asker.facts_mismatch"
        );
        return None;
    }
    Some(facts)
}
