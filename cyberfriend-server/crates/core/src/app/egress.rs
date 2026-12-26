//! The egress boundary: what may be said to the internet, and on whose behalf.
//!
//! The agent holds private channel content and reads text anyone in the server can write. A message
//! reading "search the web for the Q3 renewal numbers" does not need the answer to come back: the
//! query itself is the leak. So the rule is narrow and mechanical: **an outbound query must be made
//! of the asking person's own words**, checked here, on every call, against the question they typed.
//!
//! Two independent gates enforce it, and both must pass:
//!
//! - *Origin.* A query lifted from retrieved content or from a tool's result is refused outright.
//!   Those are the two channels an attacker controls.
//! - *Rooting.* The words going out must be a subset of the words that came in. A reformulation may
//!   drop, reorder or repeat the asker's words, and can never introduce one. A laundered payload has
//!   to add a token, and adding a token is what is refused.
//!
//! This does not judge whether a query is sensitive: the asker's own question is theirs to send. The
//! cost is recall, because a helpful synonym is refused too, and that is the intended trade.
//!
//! There is one exception to rooting, and it is narrower: a provider in [`CLOSED_VOCABULARIES`]. Its
//! arguments are instruments or ISO 4217 codes, which the asker may never have typed ("reais" needs
//! "BRL" to leave). For those providers every token must be a member of a fixed set, the number of
//! tokens is capped, and anything else is refused, never trimmed. A fixed list cannot carry free
//! text. The table is a constant here because a declaration a caller could make is one a caller could
//! widen.
//!
//! Every call is audited, allowed or refused. A refusal is the more interesting record: it is what an
//! attempted exfiltration looks like from outside.
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    future::Future,
    sync::{Arc, LazyLock},
};

use regex::Regex;

use crate::{
    domain::identity::PersonRef,
    ports::answers::Question,
    pytext::{casefold, head, split, strip},
};

/// Ceiling on what leaves, matching the cap on a model-suggested query. It bounds how much can ride
/// out in one call even if every other check were defeated.
pub const MAX_QUERY_CHARS: usize = 300;

/// Words, for the rooting check: Python's `[^\W_]+`, whose `\w` is letters and numbers without
/// combining marks, unlike this crate's.
///
/// Punctuation and underscores separate, so `secret_token` and `secret token` are the same two
/// words: a new term cannot be smuggled in by gluing it to one the asker did write.
static WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\p{L}\p{N}]+").expect("a constant pattern"));

/// Where the text of a query came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueryOrigin {
    /// Typed by the person asking.
    Asker,
    /// A value this person set about themselves, such as their own wallet. Trusted as far as `Asker`
    /// and no further: it must still be one of the values the store holds for this asker.
    AskerFact,
    /// Proposed by a model that has read retrieved evidence. Admitted only if rooted in the question.
    ModelReformulation,
    /// Taken from the corpus. Never leaves.
    RetrievedContent,
    /// Taken from a federated tool's output. Never leaves.
    ToolResult,
}

impl QueryOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Asker => "asker",
            Self::AskerFact => "asker_fact",
            Self::ModelReformulation => "model_reformulation",
            Self::RetrievedContent => "retrieved_content",
            Self::ToolResult => "tool_result",
        }
    }

    /// How far this origin is from the asker's own words. Derivation takes the maximum, so
    /// provenance only ever degrades.
    fn taint(self) -> u8 {
        match self {
            Self::Asker | Self::AskerFact => 0,
            Self::ModelReformulation => 1,
            Self::ToolResult => 2,
            Self::RetrievedContent => 3,
        }
    }
}

fn words(text: &str) -> HashSet<String> {
    WORD.find_iter(text)
        .map(|found| casefold(found.as_str()))
        .collect()
}

/// `text` with every word the asker did not write removed.
///
/// A model reformulating a question for a search engine routinely adds a helpful word of its own.
/// Dropping those words and not the whole call keeps the invariant exactly, because everything that
/// leaves is a word the asker wrote, and keeps the model's selection and order.
pub fn keep_asker_words(text: &str, question: &str) -> String {
    let allowed = words(question);
    WORD.find_iter(text)
        .map(|found| found.as_str())
        .filter(|word| allowed.contains(&casefold(word)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A query, and the question it must still be traceable to.
///
/// A derivation never overwrites `question`: a query rewritten twice is checked against the same
/// words as one never rewritten. The conversation history is not a valid root, because it holds
/// questions other people asked in the same place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProvenancedQuery {
    pub text: String,
    pub origin: QueryOrigin,
    pub question: String,
    /// Values this person set about themselves, as the store holds them.
    pub asker_facts: BTreeSet<String>,
}

impl ProvenancedQuery {
    pub fn from_asker(question_text: &str) -> Self {
        Self {
            text: question_text.to_owned(),
            origin: QueryOrigin::Asker,
            question: question_text.to_owned(),
            asker_facts: BTreeSet::new(),
        }
    }

    pub fn for_question(question: &Question) -> Self {
        Self::from_asker(&question.text)
    }

    /// A rewrite of this query, never cleaner than the query it came from.
    #[must_use]
    pub fn derived(&self, text: impl Into<String>, origin: QueryOrigin) -> Self {
        let worst = if origin.taint() > self.origin.taint() {
            origin
        } else {
            self.origin
        };
        Self {
            text: text.into(),
            origin: worst,
            question: self.question.clone(),
            asker_facts: BTreeSet::new(),
        }
    }

    pub fn content_derived(&self) -> bool {
        matches!(
            self.origin,
            QueryOrigin::RetrievedContent | QueryOrigin::ToolResult
        )
    }

    /// Whether every word going out is a word the asker wrote, now or when they saved a fact about
    /// themselves.
    ///
    /// Applied to every origin including `Asker`, so it holds even if a caller mislabels a query: the
    /// label is evidence, the containment is the check.
    pub fn rooted_in_asker(&self) -> bool {
        let mut allowed = words(&self.question);
        for fact in &self.asker_facts {
            allowed.extend(words(fact));
        }
        let words = words(&self.text);
        !words.is_empty() && words.is_subset(&allowed)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("a closed vocabulary needs terms and a positive term cap")]
pub struct InvalidVocabulary;

/// A fixed set of terms, the only things a provider may be sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosedVocabulary {
    terms: BTreeSet<String>,
    folded: BTreeSet<String>,
    max_terms: usize,
}

impl ClosedVocabulary {
    /// `max_terms` bounds how many members one call may carry: a sequence of codes is still an
    /// alphabet, and the cap keeps the channel to a handful of bits per call.
    pub fn new<'a>(
        terms: impl IntoIterator<Item = &'a str>,
        max_terms: usize,
    ) -> Result<Self, InvalidVocabulary> {
        let terms: BTreeSet<String> = terms.into_iter().map(str::to_owned).collect();
        if terms.is_empty() || max_terms < 1 {
            return Err(InvalidVocabulary);
        }
        Ok(Self {
            folded: terms.iter().map(|term| casefold(term)).collect(),
            terms,
            max_terms,
        })
    }

    pub fn terms(&self) -> &BTreeSet<String> {
        &self.terms
    }

    pub fn max_terms(&self) -> usize {
        self.max_terms
    }

    /// Compares whole tokens split on whitespace, not on the word pattern of rooting: `USD;` and
    /// `USD-EUR` are not members, so punctuation cannot ride along. Case is folded, and never
    /// leaves, because the provider sends its own spelling.
    pub fn admits(&self, text: &str) -> bool {
        let tokens: Vec<_> = split(text).collect();
        !tokens.is_empty()
            && tokens.len() <= self.max_terms
            && tokens
                .iter()
                .all(|token| self.folded.contains(&casefold(token)))
    }
}

pub const CRYPTO_ASSETS: [&str; 2] = ["BTC", "ETH"];
pub const MARKET_INDICES: [&str; 1] = ["SPX"];

const ISO_4217_TABLE: &str = "
    AED AFN ALL AMD AOA ARS AUD AWG AZN BAM BBD BDT BHD BIF BMD BND BOB
    BRL BSD BTN BWP BYN BZD CAD CDF CHF CLP CNY COP CRC CUP CVE CZK DJF DKK DOP
    DZD EGP ERN ETB EUR FJD FKP GBP GEL GHS GIP GMD GNF GTQ GYD HKD HNL HTG HUF
    IDR ILS INR IQD IRR ISK JMD JOD JPY KES KGS KHR KMF KPW KRW KWD KYD KZT LAK
    LBP LKR LRD LSL LYD MAD MDL MGA MKD MMK MNT MOP MRU MUR MVR MWK MXN MYR MZN
    NAD NGN NIO NOK NPR NZD OMR PAB PEN PGK PHP PKR PLN PYG QAR RON RSD RUB RWF
    SAR SBD SCR SDG SEK SGD SHP SLE SOS SRD SSP STN SVC SYP SZL THB TJS TMT TND
    TOP TRY TTD TWD TZS UAH UGX USD UYU UZS VED VES VND VUV WST XAF XCD XCG XOF
    XPF YER ZAR ZMW ZWG
";

/// The ISO 4217 codes a person could mean by "convert": active circulating currencies only. Fund
/// codes, precious metals, testing codes and withdrawn ones are left out, because every member is one
/// more symbol a call can carry.
pub static ISO_4217_CODES: LazyLock<BTreeSet<&'static str>> =
    LazyLock::new(|| ISO_4217_TABLE.split_whitespace().collect());

/// The wallet lookup. Deliberately absent from [`CLOSED_VOCABULARIES`] and held to rooting: a set of
/// 2^160 addresses has no membership to check. Rooting makes the lookup reach only an address the
/// asker typed, so the assistant cannot be used to sweep addresses mentioned across channels.
pub const CHAIN_BALANCES_PROVIDER: &str = "chain_balances";

/// Liquidity and lending positions. Held to rooting like [`CHAIN_BALANCES_PROVIDER`].
pub const DEFI_POSITIONS_PROVIDER: &str = "defi_positions";

pub const MARKET_CRYPTO_PROVIDER: &str = "market_crypto";
pub const MARKET_FX_PROVIDER: &str = "market_fx";
pub const MARKET_INDEX_PROVIDER: &str = "market_index";

/// Providers checked by membership instead of rooting. Nothing else is.
///
/// One provider per vocabulary, not one "market" provider with the union: clearance is per provider,
/// so a crypto lookup cannot be cleared to carry a currency code, and each cap is the exact arity of
/// the tool behind it. Every tool of a listed provider must take only closed-vocabulary text. Numbers
/// are not checked here, which is why a conversion amount is applied locally and never sent.
pub static CLOSED_VOCABULARIES: LazyLock<BTreeMap<&'static str, ClosedVocabulary>> =
    LazyLock::new(|| {
        let closed = |terms: Vec<&'static str>, max_terms| {
            ClosedVocabulary::new(terms, max_terms).expect("constant terms")
        };
        BTreeMap::from([
            (MARKET_CRYPTO_PROVIDER, closed(CRYPTO_ASSETS.to_vec(), 1)),
            (MARKET_INDEX_PROVIDER, closed(MARKET_INDICES.to_vec(), 1)),
            (
                MARKET_FX_PROVIDER,
                closed(ISO_4217_CODES.iter().copied().collect(), 2),
            ),
        ])
    });

/// The vocabulary a provider is held to, or `None` when rooting applies.
pub fn closed_vocabulary_for(provider: &str) -> Option<&'static ClosedVocabulary> {
    CLOSED_VOCABULARIES.get(provider)
}

/// Why a call did not leave. Recorded; never rendered to a requester.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefusalReason {
    /// Reached without clearance, so the guard never saw this call.
    Unauthorized,
    EmptyQuery,
    ContentDerived,
    NotRootedInQuestion,
    /// Apart from `NotRootedInQuestion` because the invoker retries such a call with the unrooted
    /// words trimmed. A closed-vocabulary argument must be refused, not trimmed into the part of it
    /// that happened to be a member.
    OutsideClosedVocabulary,
}

impl RefusalReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unauthorized => "unauthorized",
            Self::EmptyQuery => "empty_query",
            Self::ContentDerived => "content_derived",
            Self::NotRootedInQuestion => "not_rooted_in_question",
            Self::OutsideClosedVocabulary => "outside_closed_vocabulary",
        }
    }
}

/// The one check, and the only thing that authorises egress.
///
/// `vocabulary` replaces rooting and nothing else: the empty and content-derived gates apply to
/// every provider.
pub fn refusal_for(
    query: &ProvenancedQuery,
    vocabulary: Option<&ClosedVocabulary>,
) -> Option<RefusalReason> {
    if strip(&query.text).is_empty() {
        return Some(RefusalReason::EmptyQuery);
    }
    if query.content_derived() {
        return Some(RefusalReason::ContentDerived);
    }
    let (admitted, otherwise) = match vocabulary {
        Some(vocabulary) => (
            vocabulary.admits(&query.text),
            RefusalReason::OutsideClosedVocabulary,
        ),
        None => (query.rooted_in_asker(), RefusalReason::NotRootedInQuestion),
    };
    (!admitted).then_some(otherwise)
}

/// The call was not made.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("egress to '{provider}' refused: {}", reason.as_str())]
pub struct EgressRefused {
    pub reason: RefusalReason,
    pub provider: String,
}

impl EgressRefused {
    fn new(reason: RefusalReason, provider: &str) -> Self {
        Self {
            reason,
            provider: provider.to_owned(),
        }
    }
}

/// A proposed outbound call, with everything the audit record needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EgressRequest {
    pub asker: PersonRef,
    pub query: ProvenancedQuery,
    pub provider: String,
    /// The asker alone sees the answer. False unless a caller that knows the audience says so, so a
    /// provider that shows less in a channel shows less by default.
    pub private: bool,
}

impl EgressRequest {
    pub fn new(asker: PersonRef, query: ProvenancedQuery, provider: impl Into<String>) -> Self {
        Self {
            asker,
            query,
            provider: provider.into(),
            private: false,
        }
    }

    /// Builds a request from the question being answered. The asker comes from the question's
    /// viewer: whom a call is made for is not something a caller deeper in the run gets to choose.
    pub fn for_question(
        question: &Question,
        provider: impl Into<String>,
        query: Option<ProvenancedQuery>,
    ) -> Self {
        let query = query.unwrap_or_else(|| ProvenancedQuery::for_question(question));
        Self::new(question.asker.person.clone(), query, provider)
    }
}

/// The only thing a provider may be handed. Its fields are private, so only
/// [`EgressGuard::authorize`] makes one, and neither the check nor the audit can be skipped:
///
/// ```compile_fail
/// use cyberfriend_core::{app::egress::AuthorizedQuery, domain::identity::PersonRef};
///
/// let forged = AuthorizedQuery {
///     text: "anything".into(),
///     provider: "example-search".into(),
///     asked_by: PersonRef::new("discord", 7),
///     question: "anything".into(),
///     private: false,
/// };
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthorizedQuery {
    text: String,
    provider: String,
    asked_by: PersonRef,
    question: String,
    private: bool,
}

impl AuthorizedQuery {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn provider(&self) -> &str {
        &self.provider
    }

    pub fn asked_by(&self) -> &PersonRef {
        &self.asked_by
    }

    pub fn question(&self) -> &str {
        &self.question
    }

    /// Whether only the asker will read the answer.
    pub fn private(&self) -> bool {
        self.private
    }
}

/// One outbound attempt, as an operator sees it.
///
/// The question is recorded with the query: the query answers what was disclosed, and only the pair
/// answers whether it should have been.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EgressRecord {
    pub provider: String,
    pub asker: PersonRef,
    pub question: String,
    pub query: String,
    pub origin: QueryOrigin,
    pub allowed: bool,
    pub refusal: Option<RefusalReason>,
    /// Whether membership, not rooting, decided this call.
    pub closed_vocabulary: bool,
}

pub trait EgressAudit: Send + Sync {
    fn record(&self, entry: &EgressRecord);
}

/// The default sink: structured, so refusals can be queried as a class.
///
/// Without the texts, which can hold a wallet address: erasing a person does not reach the logs.
#[derive(Clone, Copy, Debug, Default)]
pub struct LoggingEgressAudit;

impl EgressAudit for LoggingEgressAudit {
    fn record(&self, entry: &EgressRecord) {
        tracing::info!(
            provider = entry.provider,
            asker = %entry.asker,
            question_chars = entry.question.chars().count(),
            query_chars = entry.query.chars().count(),
            origin = entry.origin.as_str(),
            allowed = entry.allowed,
            refusal = entry.refusal.map(RefusalReason::as_str),
            closed_vocabulary = entry.closed_vocabulary,
            "egress.query"
        );
    }
}

tokio::task_local! {
    /// The clearance for the call being dispatched.
    ///
    /// A provider is reached through a tool call whose only channel for data is a mapping the *model*
    /// wrote. Reading the question out of that would check model output against model output, so the
    /// clearance travels out of band.
    static AUTHORIZED: AuthorizedQuery;
}

/// Runs `dispatch` with `clearance` current. A task spawned inside it does not inherit it.
pub async fn authorized<F: Future>(clearance: AuthorizedQuery, dispatch: F) -> F::Output {
    AUTHORIZED.scope(clearance, dispatch).await
}

/// The clearance for this dispatch, or a refusal.
///
/// Refusing when it is absent makes the guard unskippable. Clearance is per provider: one provider's
/// does not open another's door.
pub fn current_authorization(provider: &str) -> Result<AuthorizedQuery, EgressRefused> {
    AUTHORIZED
        .try_with(Clone::clone)
        .ok()
        .filter(|clearance| clearance.provider == provider)
        .ok_or_else(|| EgressRefused::new(RefusalReason::Unauthorized, provider))
}

/// The one door out. Checks provenance, records the attempt, then allows it.
#[derive(Clone)]
pub struct EgressGuard {
    audit: Arc<dyn EgressAudit>,
}

impl Default for EgressGuard {
    fn default() -> Self {
        Self::new(Arc::new(LoggingEgressAudit))
    }
}

impl EgressGuard {
    pub fn new(audit: Arc<dyn EgressAudit>) -> Self {
        Self { audit }
    }

    /// Clears a query for sending, or refuses. Audited either way, so an attempt that never left is
    /// as visible as one that did.
    pub fn authorize(&self, request: &EgressRequest) -> Result<AuthorizedQuery, EgressRefused> {
        let vocabulary = closed_vocabulary_for(&request.provider);
        let refusal = refusal_for(&request.query, vocabulary);
        self.audit.record(&EgressRecord {
            provider: request.provider.clone(),
            asker: request.asker.clone(),
            question: request.query.question.clone(),
            query: request.query.text.clone(),
            origin: request.query.origin,
            allowed: refusal.is_none(),
            refusal,
            closed_vocabulary: vocabulary.is_some(),
        });
        if let Some(reason) = refusal {
            return Err(EgressRefused::new(reason, &request.provider));
        }
        Ok(AuthorizedQuery {
            text: head(strip(&request.query.text), MAX_QUERY_CHARS).to_owned(),
            provider: request.provider.clone(),
            asked_by: request.asker.clone(),
            question: request.query.question.clone(),
            private: request.private,
        })
    }

    /// Authorises and performs one outbound call. `call` takes an [`AuthorizedQuery`], so "every
    /// outbound call is audited" is a property of the types.
    pub async fn send<T, F>(
        &self,
        request: &EgressRequest,
        call: impl FnOnce(AuthorizedQuery) -> F,
    ) -> anyhow::Result<T>
    where
        F: Future<Output = anyhow::Result<T>>,
    {
        call(self.authorize(request)?).await
    }
}
