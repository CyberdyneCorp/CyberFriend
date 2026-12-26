//! The console's and the user area's records, their ports, and the cipher that seals them.
//!
//! Here rather than with the server because the PostgreSQL stores implement these ports, and the
//! server depends on the stores.
pub mod audit;
pub mod auth;
pub mod oidc;
pub mod user;
