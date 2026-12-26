//! What a person gives the assistant to keep: facts, connected-app keys and an account.
use std::sync::Arc;

use cyberfriend_adapters::{
    accounts::cyberdyneauth::{CyberdyneAuthProvisioner, ProvisioningClient},
    mcp_client::service_auth::origin,
    oidc_client::IssuerHttp,
};
use cyberfriend_core::{
    app::{
        accounts::{AccountRecordsRetention, AccountService, LinkAnnouncements},
        clock::Clock,
        facts::PersonalFactsService,
        personal_keys::{CYBERWEALTH, PersonalKeys},
    },
    ports::accounts::{AccountProvisioner, ProvisioningLimits},
};
use cyberfriend_postgres::{
    accounts_postgres::PostgresAccountStore,
    facts_postgres::PostgresFactStore,
    personal_keys_postgres::{PostgresPersonalKeyStore, secrets_cipher},
};
use sqlx::PgPool;

use super::allowlist::parse_server;
use crate::config::Settings;

/// People's own connected-app keys, sealed under `PERSONAL_SECRETS_KEY`.
///
/// `None` when that is unset, or unusable, which is logged as an error because the operator meant to
/// turn the feature on. Without it no key is stored.
pub fn build_personal_keys(settings: &Settings, pool: &PgPool) -> Option<PersonalKeys> {
    let key = settings.personal_secrets_key.as_ref()?;
    match secrets_cipher(key.expose()) {
        Ok(cipher) => {
            let store =
                PostgresPersonalKeyStore::new(pool.clone(), cipher, cyberwealth_address(settings));
            Some(PersonalKeys::new(Arc::new(store)))
        }
        Err(error) => {
            tracing::error!(%error, "composition.personal_keys.misconfigured");
            None
        }
    }
}

/// Where people's keys may be sent, or `None` while no usable server is configured. What is wrong
/// with a malformed entry is reported by the federation.
pub fn cyberwealth_address(settings: &Settings) -> Option<String> {
    let servers = settings
        .federation_servers
        .iter()
        .map(|entry| parse_server(entry));
    let servers: Vec<_> = servers.collect::<Result<_, _>>().ok()?;
    let cyberwealth = servers.iter().find(|server| server.name == CYBERWEALTH)?;
    origin(&cyberwealth.target)
}

pub fn build_personal_facts(pool: &PgPool) -> PersonalFactsService {
    PersonalFactsService::new(Arc::new(PostgresFactStore::new(pool.clone())))
}

fn account_store(pool: &PgPool) -> Arc<PostgresAccountStore> {
    Arc::new(PostgresAccountStore::new(pool.clone()))
}

/// `/account`, or `None` when it is not offered.
///
/// `None` also when it is switched on with nothing to send through: the command stays hidden rather
/// than offering a Confirm that could only fail.
pub fn build_accounts(
    settings: &Settings,
    pool: &PgPool,
    provisioner: Option<Arc<dyn AccountProvisioner>>,
    clock: Clock,
) -> Option<AccountService> {
    if !settings.account_provisioning_enabled {
        return None;
    }
    let key = settings.provisioning_email_key.as_ref();
    let url = settings.admin_public_url.as_deref();
    let (Some(provisioner), Some(key), Some(url)) = (provisioner, key, url) else {
        tracing::warn!("composition.accounts_without_provisioner");
        return None;
    };
    let facts = Arc::new(PostgresFactStore::new(pool.clone()));
    let key = key.expose().as_bytes();
    let accounts = AccountService::new(account_store(pool), provisioner, facts, key, url);
    Some(accounts.with_clock(clock))
}

/// The CyberdyneAuth adapter, or `None` while its client is not configured: nothing in the process
/// can then reach the provisioning endpoint.
pub fn build_account_provisioner(
    settings: &Settings,
    issuer_http: &IssuerHttp,
) -> Option<Arc<dyn AccountProvisioner>> {
    let client_id = settings.account_provisioning_client_id.as_deref()?.trim();
    if client_id.is_empty() {
        return None;
    }
    let client = ProvisioningClient {
        issuer: settings.account_provisioning_issuer.clone()?,
        client_id: client_id.to_owned(),
        client_secret: settings
            .account_provisioning_client_secret
            .as_ref()?
            .expose()
            .to_owned(),
    };
    Some(Arc::new(CyberdyneAuthProvisioner::new(
        client,
        issuer_http.clone(),
    )))
}

/// Links made on the web that the bot has yet to announce, with [Unlink].
pub fn build_link_announcements(pool: &PgPool, clock: Clock) -> LinkAnnouncements {
    LinkAnnouncements::new(account_store(pool)).with_clock(clock)
}

/// The cleanup of account records. Runs whether or not provisioning is on: rows written while it was
/// on must still age out.
pub fn build_account_retention(pool: &PgPool) -> AccountRecordsRetention {
    AccountRecordsRetention::new(account_store(pool), ProvisioningLimits::default())
}
