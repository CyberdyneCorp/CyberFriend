//! SQL for console credentials, sign-in, and the change record.
//!
//! No statement here binds a set of readable channels, and that is not an oversight: the console has no
//! viewer because it can reach no content. There is no message, chunk or ask column below, and adding
//! one would be the second path into private channels this capability exists to not create.
//!
//! What is absent is as load-bearing as what is present: there is no UPDATE and no DELETE against
//! `config_audit`. The port cannot express one, this module does not contain one, and a trigger refuses
//! one, because the first two only bind code that went through them.

// --- console credentials -----------------------------------------------

/// Only the hash is stored, so a database disclosure hands out no working credential, and a
/// leaked backup cannot be replayed against the highest privilege surface in the system.
///
/// Binds: token_hash, operator, label.
/// No viewer: write; stores the hash of one operator's console credential. Returns no row, and no
/// corpus table is named.
pub const INSERT_ADMIN_TOKEN: &str = "\
INSERT INTO admin_token (token_hash, operator, label)
VALUES ($1, $2, $3)";

/// The only lookup that authenticates. Returns the operator and nothing else: there is no
/// column here that a request could have named, so the credential is the whole identity.
///
/// Binds: token_hash.
/// No viewer: authentication; exchanges a credential hash for the operator it names. This is what
/// *establishes* an identity, so it cannot be scoped to one: it returns an operator name and
/// nothing else, and no request field feeds it -- only the presented credential does.
pub const LOOKUP_ADMIN_TOKEN: &str = "\
SELECT operator FROM admin_token
WHERE token_hash = $1 AND revoked_at IS NULL";

/// Keyed on one operator, which is what makes revocation routine: withdrawing one person's
/// access must never be an outage for everybody else, or it gets deferred until after it
/// mattered.
///
/// Binds: operator.
/// No viewer: write; withdraws one operator's credentials, keyed on that operator so no one else's
/// access is touched.
pub const REVOKE_OPERATOR_TOKENS: &str = "\
UPDATE admin_token SET revoked_at = now()
WHERE operator = $1 AND revoked_at IS NULL";

/// Lets a grant or a withdrawal be recorded with a before and an after rather than only the
/// fact that one happened.
///
/// Binds: operator.
/// No viewer: a count of one operator's live credentials, so a grant or a withdrawal can be
/// recorded with a before and an after. No content.
pub const COUNT_LIVE_OPERATOR_TOKENS: &str = "\
SELECT count(*) FROM admin_token
WHERE operator = $1 AND revoked_at IS NULL";

/// No viewer: operator review; credential hashes, operator names and labels. No plaintext
/// credential is stored, so none can be returned, and no corpus table is named.
pub const ACTIVE_ADMIN_TOKENS: &str = "\
SELECT token_hash, operator, label, issued_at
FROM admin_token WHERE revoked_at IS NULL
ORDER BY issued_at, token_hash";

// --- the change record -------------------------------------------------

/// `recorded_at` is bound rather than always `now()` so a caller can supply a deterministic
/// clock in a test; NULL falls back to the server's time, so the ordinary path cannot be given
/// a time that suits it.
///
/// Binds: operator, operator_display, setting, kind, before_value, after_value, reason,
/// recorded_at.
/// No viewer: write; the configuration change record. Append-only -- there is deliberately no
/// UPDATE or DELETE counterpart in admin_sql, and migration 0012 adds a trigger refusing both.
pub const APPEND_CONFIG_AUDIT: &str = "\
INSERT INTO config_audit
    (operator, operator_display, setting, kind, before_value, after_value, reason,
     recorded_at)
VALUES
    ($1, $2, $3, $4, $5, $6, $7,
     coalesce(CAST($8 AS timestamptz), now()))
RETURNING id, recorded_at";

/// Binds: limit.
/// No viewer: operator report; who changed which setting, from what to what, and when. Settings and
/// their values, never message, document or ask content -- and `admin.audit` refuses to record a
/// change naming an environment-only secret, so one cannot arrive through this column.
pub const RECENT_CONFIG_AUDIT: &str = "\
SELECT id, recorded_at, operator, operator_display, setting, kind, before_value,
       after_value, reason
FROM config_audit
ORDER BY id DESC
LIMIT $1";

// --- CyberdyneAuth sign-in (migration 0031) -----------------------------
//
// Hashes and ciphertext only: the session id, state, nonce and browser binding
// are sha256, the verifier and the tokens AES-GCM under ADMIN_SESSION_KEY. No
// statement here returns content, and none takes a viewer.

/// Binds: state_hash, nonce_hash, verifier_enc, binding_hash, purpose, link_code_hash, max_age,
/// expires_at.
/// No viewer: write; one console sign-in in flight: hashes of state, nonce and browser binding, and
/// the encrypted PKCE verifier. No corpus table.
pub const INSERT_ADMIN_LOGIN: &str = "\
INSERT INTO admin_login
    (state_hash, nonce_hash, verifier_enc, binding_hash, purpose, link_code_hash,
     max_age, expires_at)
VALUES
    ($1, $2, $3, $4, $5, $6,
     $7, $8)";

/// Run by every new login. `/auth/login` is public, so each anonymous request adds a row:
/// dropping used and expired ones at once keeps the table at most ten minutes of requests deep,
/// where a day of grace let a flood of them pile up. A replayed state is refused just the same
/// once its row is gone.
///
/// Binds: now.
/// No viewer: write; drops sign-ins that expired a day ago.
pub const FORGET_EXPIRED_ADMIN_LOGINS: &str = "\
DELETE FROM admin_login
WHERE used_at IS NOT NULL OR expires_at <= CAST($1 AS timestamptz)";

/// Used once: marking it used is the lookup, so two callbacks with one state cannot both find
/// it.
///
/// Binds: now, state_hash.
/// No viewer: authentication; marks one sign-in used and returns its hashes and ciphertext, keyed
/// on the state's hash. No content.
pub const CONSUME_ADMIN_LOGIN: &str = "\
UPDATE admin_login SET used_at = $1
WHERE state_hash = $2 AND used_at IS NULL AND expires_at > $1
RETURNING state_hash, nonce_hash, verifier_enc, binding_hash, purpose, link_code_hash,
          max_age, expires_at";

/// Binds: id_hash, sub, email, roles, access_token_enc, refresh_token_enc, id_token_enc,
/// access_expires_at, created_at, last_seen_at, expires_at.
/// No viewer: write; a console session: its id hash, the person's subject, email and roles, and
/// encrypted tokens. No corpus table.
pub const INSERT_ADMIN_SESSION: &str = "\
INSERT INTO admin_session
    (id_hash, sub, email, roles, access_token_enc, refresh_token_enc, id_token_enc,
     access_expires_at, created_at, last_seen_at, expires_at)
VALUES
    ($1, $2, $3, $4, $5, $6, $7,
     $8, $9, $10, $11)";

/// Binds: id_hash, now, idle_since.
/// No viewer: authentication; exchanges a session-id hash for the session it names. This
/// establishes an identity, so it cannot be scoped to one; it returns a subject, an email, roles
/// and ciphertext, never corpus content.
pub const LIVE_ADMIN_SESSION: &str = "\
SELECT id_hash, sub, email, roles, access_token_enc, refresh_token_enc, id_token_enc,
       access_expires_at, created_at, last_seen_at, expires_at, revoked_at
FROM admin_session
WHERE id_hash = $1 AND revoked_at IS NULL AND expires_at > $2
  AND last_seen_at > $3";

/// Binds: roles, access_token_enc, refresh_token_enc, id_token_enc, access_expires_at, expires_at,
/// now, id_hash.
/// No viewer: write; replaces one session's tokens after a refresh.
pub const REFRESH_ADMIN_SESSION: &str = "\
UPDATE admin_session
SET roles = $1, access_token_enc = $2,
    refresh_token_enc = $3, id_token_enc = $4,
    access_expires_at = $5, expires_at = $6, last_seen_at = $7
WHERE id_hash = $8 AND revoked_at IS NULL";

/// Binds: now, id_hash.
/// No viewer: write; marks one session seen.
pub const TOUCH_ADMIN_SESSION: &str = "\
UPDATE admin_session SET last_seen_at = $1
WHERE id_hash = $2 AND revoked_at IS NULL";

/// Binds: now, id_hash.
/// No viewer: write; ends one session and returns it for sign-out. No content.
pub const REVOKE_ADMIN_SESSION: &str = "\
UPDATE admin_session SET revoked_at = $1
WHERE id_hash = $2 AND revoked_at IS NULL
RETURNING id_hash, sub, email, roles, access_token_enc, refresh_token_enc, id_token_enc,
          access_expires_at, created_at, last_seen_at, expires_at, revoked_at";

// --- user_session (0036): the web user area's sessions ------------------------
//
// The same rules as admin_session: the id as sha256, the tokens AES-GCM. No
// statement here returns content, and none takes a viewer: a user session
// names a CyberdyneAuth subject, never a person or a channel.

/// Binds: id_hash, sub, email, access_token_enc, refresh_token_enc, id_token_enc,
/// access_expires_at, created_at, last_seen_at, expires_at, fresh_auth_at.
/// No viewer: write; a user-area session: its id hash, the account's subject and email, encrypted
/// tokens and when it last signed in afresh. No corpus table.
pub const INSERT_USER_SESSION: &str = "\
INSERT INTO user_session
    (id_hash, sub, email, access_token_enc, refresh_token_enc, id_token_enc,
     access_expires_at, created_at, last_seen_at, expires_at, fresh_auth_at)
VALUES
    ($1, $2, $3, $4, $5, $6,
     $7, $8, $9, $10, $11)";

/// Binds: id_hash, now, idle_since.
/// No viewer: authentication; exchanges a user-session id hash for the session it names.
/// Establishes an identity, so it cannot be scoped to one; returns a subject, an email and
/// ciphertext, never corpus content.
pub const LIVE_USER_SESSION: &str = "\
SELECT id_hash, sub, email, access_token_enc, refresh_token_enc, id_token_enc,
       access_expires_at, created_at, last_seen_at, expires_at, fresh_auth_at, revoked_at
FROM user_session
WHERE id_hash = $1 AND revoked_at IS NULL AND expires_at > $2
  AND last_seen_at > $3";

/// Binds: access_token_enc, refresh_token_enc, id_token_enc, access_expires_at, expires_at, now,
/// id_hash.
/// No viewer: write; replaces one user session's tokens after a refresh.
pub const REFRESH_USER_SESSION: &str = "\
UPDATE user_session
SET access_token_enc = $1, refresh_token_enc = $2,
    id_token_enc = $3, access_expires_at = $4,
    expires_at = $5, last_seen_at = $6
WHERE id_hash = $7 AND revoked_at IS NULL";

/// Binds: now, id_hash.
/// No viewer: write; marks one user session seen.
pub const TOUCH_USER_SESSION: &str = "\
UPDATE user_session SET last_seen_at = $1
WHERE id_hash = $2 AND revoked_at IS NULL";

/// Binds: now, id_hash.
/// No viewer: write; ends one user session and returns it for sign-out. No content.
pub const REVOKE_USER_SESSION: &str = "\
UPDATE user_session SET revoked_at = $1
WHERE id_hash = $2 AND revoked_at IS NULL
RETURNING id_hash, sub, email, access_token_enc, refresh_token_enc, id_token_enc,
          access_expires_at, created_at, last_seen_at, expires_at, fresh_auth_at, revoked_at";

/// Binds: now, sub.
/// No viewer: write; ends every user session of one account after its erasure, keyed on that
/// account's own subject. Returns no row.
pub const REVOKE_USER_SESSIONS_OF: &str = "\
UPDATE user_session SET revoked_at = $1
WHERE sub = $2 AND revoked_at IS NULL";
