//! The names of the sign-in variables that hold secrets, for the change record to refuse.
pub const CLIENT_SECRET_VAR: &str = "ADMIN_OIDC_CLIENT_SECRET";
pub const SESSION_KEY_VAR: &str = "ADMIN_SESSION_KEY";

/// Values that are never logged, recorded or shown.
pub const SECRET_VARS: [&str; 2] = [CLIENT_SECRET_VAR, SESSION_KEY_VAR];
