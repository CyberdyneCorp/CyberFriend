//! Which path answers a question.
//!
//! The fixed path carries nearly all the traffic, so the classifier's job is to find the minority
//! of questions it cannot serve: those with separable sub-goals, those whose answer is derived
//! state rather than a lookup, and those reaching an external system. Other questions leave both
//! retrieval paths and are answered from records, the chain, market data or the asker's own facts;
//! each kind is recognised by its own module here.
//!
//! All of it is lexical on purpose. A model call here would add latency and nondeterminism to
//! *every* question, including the ones that take the cheap path precisely to avoid paying for a
//! model. That also makes routing a decision made with zero model calls, which the provenance
//! record asserts.
//!
//! The errors are asymmetric: misrouting a hard question to the fixed path yields a shallow answer;
//! misrouting an easy one wastes money. The labelled set in the `routing_eval` tests records where
//! the classifier is wrong.
mod assistant;
mod chain;
mod classify;
mod decisions;
mod external;
mod facts;
mod market;
mod obligations;
pub(crate) mod words;

pub use assistant::{self_description_question, time_question};
pub use chain::{
    CONVERSATION_VERBS, DefiQuestion, PortfolioQuestion, PositionKind, WalletQuestion,
    asker_typed_address, defi_question, portfolio_question, recent_chain_address, wallet_question,
    wallet_reference,
};
pub use classify::{
    ConfusionMatrix, LabelledQuestion, Route, RoutingDecision, RoutingSignal, classify,
    confusion_matrix, signals_in, single_lookup,
};
pub use decisions::{DecisionQuestion, decision_question};
pub use external::{explicit_web_search, indexing_request, mcp_change_request};
pub use facts::{AGE, FactAction, FactIntent, WHERE_YOURE_FROM, fact_intent, states_own_contact};
pub use market::{
    MarketFollowUp, MarketKind, MarketQuestion, asks_for_advice, market_follow_up, market_question,
};
pub use obligations::{
    ObligationIntent, ObligationQuestion, Period, named_period, obligation_question,
};
