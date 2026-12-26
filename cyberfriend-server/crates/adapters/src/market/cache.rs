//! A short-lived cache that can never answer with a stale figure.
//!
//! It exists for the free tiers: a burst of people asking what BTC is at should cost one request.
//! It does not paper over an outage, and that is structural: an entry past its lifetime is deleted
//! on read and no method returns it, so there is no "serve stale on error" to switch on later.
use std::{
    hash::Hash,
    sync::{Mutex, PoisonError},
    time::Duration,
};

use indexmap::IndexMap;

use crate::web::limits::{Monotonic, monotonic};

pub const DEFAULT_ENTRIES: usize = 64;

/// Entries live for `ttl` and are then gone.
pub struct FreshCache<K, V> {
    ttl: Duration,
    max_entries: usize,
    clock: Monotonic,
    /// The value and when it expires, the oldest first.
    entries: Mutex<IndexMap<K, (Duration, V)>>,
}

impl<K: Hash + Eq, V: Clone> FreshCache<K, V> {
    pub fn new(ttl: Duration) -> Self {
        Self::with(ttl, DEFAULT_ENTRIES, monotonic())
    }

    pub fn with(ttl: Duration, max_entries: usize, clock: Monotonic) -> Self {
        Self {
            ttl,
            max_entries,
            clock,
            entries: Mutex::default(),
        }
    }

    pub fn get(&self, key: &K) -> Option<V> {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let (expires_at, value) = entries.get(key)?;
        if (self.clock)() < *expires_at {
            return Some(value.clone());
        }
        // Deleted, not skipped: an expired figure that is still held is one a future "fallback"
        // could reach for.
        entries.shift_remove(key);
        None
    }

    pub fn put(&self, key: K, value: V) {
        if self.ttl.is_zero() {
            return;
        }
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries.shift_remove(&key);
        entries.insert(key, ((self.clock)() + self.ttl, value));
        while entries.len() > self.max_entries {
            entries.shift_remove_index(0);
        }
    }

    /// How many entries are held, expired or not.
    pub fn len(&self) -> usize {
        let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
