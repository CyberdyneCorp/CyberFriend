//! The production bot process over fakes at its edges and a real database, driven like a person would.
//!
//! What a test sees is what crosses an edge: the messages Discord received, the hosts that were asked,
//! the stages the model ran, the rows in the database. Never how the bot came to it.
pub mod bot;
pub mod budget;
pub mod console;
pub mod discord;
pub mod holdings;
pub mod ingest;
pub mod langfuse;
pub mod model;
pub mod process;
pub mod web;

pub use bot::{Conversation, E2EBot, Edge, Turn, Violation};
pub use discord::{GENERAL, GUILD_ID, LEAD, LEADERSHIP, Person};
pub use process::{COFFEE, COLLEAGUE_CRYPTO, Deployment, LEADERSHIP_SECRET, NOW};
