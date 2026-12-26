//! The admin console: its API, sign-in, the web user area, and the process that serves them.
#![allow(clippy::unwrap_used)]

mod admin_api;
mod admin_api_federation;
mod admin_api_queries;
mod admin_api_usage;
mod admin_api_wiring;
mod admin_auth;
mod admin_auth_record;
mod admin_feature_requests;
mod admin_roles;
mod admin_sign_in;
mod browser;
mod compose_env;
mod console;
mod console_files;
mod integration;
#[path = "../support/oidc.rs"]
mod oidc;
mod signing;
mod user_area;
// It also holds what only the store tests need.
#[allow(dead_code)]
#[path = "../../../postgres/tests/integration/support.rs"]
mod database;
