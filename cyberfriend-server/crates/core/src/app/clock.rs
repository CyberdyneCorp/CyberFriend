//! The clock every service reads "now" from.
//!
//! One definition, so a test that fixes the clock replaces this and nothing else.
use std::sync::Arc;

use chrono::{DateTime, Utc};

pub type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

/// The wall clock, which every process reads unless handed another.
pub fn system_clock() -> Clock {
    Arc::new(Utc::now)
}

/// A clock that always reads `now`.
pub fn fixed_clock(now: DateTime<Utc>) -> Clock {
    Arc::new(move || now)
}
