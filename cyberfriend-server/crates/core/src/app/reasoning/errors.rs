//! Failures that are not answers.
//!
//! A configuration error is raised at load time, never mid-request: a bad deployment has to fail
//! before it serves anyone.

/// A configuration that cannot be served safely.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ConfigurationError(pub String);

/// The corpus could not be consulted. Never a synonym for an empty result: a dependency failure
/// rendered as one reports that nobody said anything when in truth the system could not look.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct RetrievalUnavailable(pub String);
