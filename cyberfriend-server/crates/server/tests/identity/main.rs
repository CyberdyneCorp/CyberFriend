//! Settings, logging, health, and authentication against an OpenID Connect issuer.
#![allow(clippy::unwrap_used)]

mod admin_headers;
mod admin_oidc_config;
mod admin_oidc_provider;
mod admin_oidc_store;
mod admin_oidc_verify;
mod compose_env;
mod config;
mod cyberdyneauth_provisioner;
mod dotenv;
mod health;
mod logging_secrets;
#[path = "../support/oidc.rs"]
mod oidc;
mod support;
