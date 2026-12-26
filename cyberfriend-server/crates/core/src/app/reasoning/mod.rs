//! The two-tier answer engine.
//!
//! A fixed corrective path carries the routine traffic; a reasoning loop handles the minority of
//! questions with separable sub-goals. Both produce the same contract, both retrieve only through a
//! viewer-scoped tool, and both are stopped by the same driver-held budget.
//!
//! - [`verdicts`] and [`policy`]: an enumerated critic verdict, and a pure function from verdict to
//!   corrective action.
//! - [`budgets`]: limits the driver enforces, which no configuration can widen.
//! - [`gate`]: the cheap relevance signal that decides whether to pay for the expensive evaluation.
//! - [`contract`]: the shared answer and the operator record.
pub mod agent_loop;
pub mod budgets;
pub mod capabilities;
pub mod contract;
pub mod errors;
pub mod eval;
pub mod evidence;
pub mod features;
pub mod fixed;
pub mod gate;
pub mod policy;
pub mod ports;
pub mod prompts;
pub mod retrieval;
pub mod scope;
pub mod service;
pub mod stages;
pub mod tracing;
pub mod verdicts;
