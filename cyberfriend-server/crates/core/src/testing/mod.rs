//! In-memory ports and builders shared by tests. One file per port.
//!
//! The fakes keep the rules the SQL keeps (viewer scoping, corrections outranking extraction,
//! deleted sources dropping out), so a test that passes on them tests the behavior rather than the
//! absence of a database. Their fields are open: a test seeds and inspects them directly.
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

pub mod account_provisioner;
pub mod account_store;
pub mod acl_resolver;
pub mod ask_extractor;
pub mod ask_store;
pub mod audio;
pub mod builders;
pub mod chat_source;
pub mod configuration_store;
pub mod decision_store;
pub mod embeddings;
pub mod erasure_store;
pub mod extraction_ledger;
pub mod fact_store;
pub mod feature_request_store;
pub mod memory_store;
pub mod notification_queue;
pub mod optout_registry;
pub mod reasoning;
pub mod scope;
pub mod store;
pub mod tool_surface;
pub mod traces;
pub mod tracing_notice_store;
pub mod usage_directory;
pub mod usage_source;

/// State a fake changes behind `&self`.
#[derive(Debug, Default)]
pub struct Shared<T>(Mutex<T>);

impl<T> Shared<T> {
    pub fn new(value: T) -> Self {
        Self(Mutex::new(value))
    }

    /// Do not hold the guard across an await.
    pub fn lock(&self) -> MutexGuard<'_, T> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<T: Clone> Shared<T> {
    /// A copy of the current value.
    pub fn get(&self) -> T {
        self.lock().clone()
    }

    pub fn set(&self, value: T) {
        *self.lock() = value;
    }
}

/// The order things were called in, across the fakes that share it.
pub type Calls = Arc<Shared<Vec<String>>>;
