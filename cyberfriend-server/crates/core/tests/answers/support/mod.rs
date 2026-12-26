//! Doubles more than one file uses.
use chrono::{DateTime, Utc};
use cyberfriend_core::domain::identity::PersonRef;

pub mod alerts;
pub mod capabilities;
pub mod corpus;
pub mod facts;
pub mod front;
pub mod keys;
pub mod logs;
pub mod routing;

pub fn utc(text: &str) -> DateTime<Utc> {
    text.parse().unwrap()
}

pub fn person(id: i64) -> PersonRef {
    PersonRef::new("discord", id)
}
