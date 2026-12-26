//! Discord: the connection, who may read what there, and everything a person sees of us.
//!
//! [`client`] holds the connection, [`cache`] what it has told us, [`rest`] what we ask. The other
//! modules build on them and know nothing of the wire.
pub mod accounts;
pub mod acl;
pub mod alerts;
pub mod bot;
pub mod cache;
pub mod client;
pub mod delivery;
pub mod events;
pub mod formatting;
pub mod gateway;
pub mod interactions;
pub mod model;
pub mod names;
pub mod outbound;
pub mod outbox;
pub mod permissions;
pub mod personal_keys;
pub mod privacy;
pub mod profile;
pub mod rendering;
pub mod rest;
pub mod schedule_replies;
pub mod source;
pub mod suggestions;
pub mod ui;
pub mod views;
mod wording;
