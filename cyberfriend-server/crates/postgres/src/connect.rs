//! Opening the database the deployment names.
use std::str::FromStr;

use sqlx::postgres::PgConnectOptions;

/// Reads a `DATABASE_URL`, including the `postgresql+asyncpg://` form the Python release needs.
///
/// The error never repeats the value, which holds a password.
pub fn connect_options(url: &str) -> anyhow::Result<PgConnectOptions> {
    let (scheme, rest) = url.trim().split_once("://").unwrap_or_default();
    anyhow::ensure!(
        matches!(scheme, "postgres" | "postgresql" | "postgresql+asyncpg"),
        "DATABASE_URL must start with postgresql://"
    );
    PgConnectOptions::from_str(&format!("postgresql://{rest}"))
        .map_err(|_| anyhow::anyhow!("DATABASE_URL is not a valid PostgreSQL URL"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_deployed_url_form_is_accepted() {
        let options = connect_options("postgresql+asyncpg://bot:s3cret@db.internal:5433/chat")
            .expect("accepted");
        assert_eq!(options.get_host(), "db.internal");
        assert_eq!(options.get_port(), 5433);
        assert_eq!(options.get_database(), Some("chat"));
    }

    #[test]
    fn a_refused_url_is_not_repeated() {
        for url in [
            "mysql://bot:s3cret@db/chat",
            "s3cret",
            "postgresql://bot:s3cret@db:port/x",
        ] {
            let error = connect_options(url).expect_err("refused").to_string();
            assert!(!error.contains("s3cret"), "{error}");
        }
    }
}
