//! CyberFriend as an MCP server: the public endpoint through which a person's own client searches
//! what that person may read.
//!
//! A request passes, in this order: [`auth`] turns its credential into a viewer, [`transport`]
//! checks it and answers whatever is malformed, `rmcp` runs the protocol, and [`tools`] answers.
pub mod arguments;
pub mod auth;
pub mod issue_token;
mod params;
pub mod server;
pub mod tools;
mod transport;
