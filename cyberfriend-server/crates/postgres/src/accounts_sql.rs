//! SQL for account provisioning records (migration 0035).
//!
//! Every statement that reads or changes a person's rows is keyed on that person's id, except the two
//! that cannot be: redeeming a link code is keyed on the code's hash (the code is the proof), and the
//! cleanup deletes by age alone.
//!
//! A reservation takes `LOCK_PERSON` first, a row lock on the person held to the end of the
//! transaction, so the limit's count and the insert that follows it run one person at a time, as for
//! feature requests.

/// Binds: person_id.
/// No viewer: row lock on the requester's own person row, keyed on their person id, so the
/// provisioning limits' count holds. Returns the id only.
pub const LOCK_PERSON: &str = "\
SELECT id FROM person WHERE id = $1 FOR NO KEY UPDATE";

/// Binds: person_id, since.
/// No viewer: times of the requester's own provisioning requests, keyed on their person id, for the
/// limits. No content.
pub const REQUESTS_SINCE: &str = "\
SELECT requested_at FROM account_provisioning_request
WHERE person_id = $1 AND requested_at > CAST($2 AS timestamptz)
ORDER BY requested_at";

/// Binds: person_id, consent_version, email_hmac, now.
/// No viewer: write; the requester's own consent: a version, a time and an email HMAC, keyed on
/// their person id. Returns no row.
pub const INSERT_CONSENT: &str = "\
INSERT INTO account_consent (person_id, consent_version, email_hmac, consented_at)
VALUES ($1, $2, $3, CAST($4 AS timestamptz))";

/// Binds: person_id, email_hmac, now.
/// No viewer: write; one counted request of the requester's own, keyed on their person id. Returns
/// the id only.
pub const INSERT_REQUEST: &str = "\
INSERT INTO account_provisioning_request (person_id, email_hmac, requested_at)
VALUES ($1, $2, CAST($3 AS timestamptz))
RETURNING id";

/// Binds: request_id.
/// No viewer: write; uncounts a request this process reserved moments earlier and the provider
/// refused, by its own id. Returns no row.
pub const DELETE_REQUEST: &str = "\
DELETE FROM account_provisioning_request WHERE id = $1";

/// Binds: person_id.
/// No viewer: the email HMAC of the requester's own latest consent, keyed on their person id. A
/// keyed hash, never an address.
pub const LATEST_CONSENT: &str = "\
SELECT email_hmac FROM account_consent
WHERE person_id = $1
ORDER BY consented_at DESC, id DESC
LIMIT 1";

/// Binds: person_id, since.
/// No viewer: how many link codes the requester was issued today and when the first was, keyed on
/// their person id. No content.
pub const CODES_SINCE: &str = "\
SELECT count(*) AS issued, min(created_at) AS oldest FROM account_link_code
WHERE person_id = $1 AND created_at > CAST($2 AS timestamptz)";

/// Superseding moves `expires_at` to the time of issue, so "expired" is the one condition a
/// redemption checks, whatever ended the code.
///
/// Binds: now, person_id.
/// No viewer: write; ends the requester's own earlier link codes, keyed on their person id. Returns
/// no row.
pub const SUPERSEDE_CODES: &str = "\
UPDATE account_link_code SET expires_at = CAST($1 AS timestamptz)
WHERE person_id = $2
  AND used_at IS NULL
  AND expires_at > CAST($1 AS timestamptz)";

/// Binds: code_sha256, person_id, email_hmac, now, expires_at.
/// No viewer: write; a link code's sha256 for the requester's own person id. Returns no row.
pub const INSERT_CODE: &str = "\
INSERT INTO account_link_code (code_sha256, person_id, email_hmac, created_at, expires_at)
VALUES ($1, $2, $3, CAST($4 AS timestamptz),
        CAST($5 AS timestamptz))";

/// One UPDATE, so two redemptions of one code cannot both succeed.
///
/// Binds: now, code_sha256.
/// No viewer: keyed on the sha256 of a single-use code only its holder has; returns the person id
/// and email HMAC it was issued for. No content.
pub const REDEEM_CODE: &str = "\
UPDATE account_link_code SET used_at = CAST($1 AS timestamptz)
WHERE code_sha256 = $2
  AND used_at IS NULL
  AND expires_at > CAST($1 AS timestamptz)
RETURNING person_id, email_hmac";

/// Binds: before.
/// No viewer: ingest maintenance; deletes requests past the 30 days they count for, by age. Returns
/// no row.
pub const DELETE_OLD_REQUESTS: &str = "\
DELETE FROM account_provisioning_request WHERE requested_at < CAST($1 AS timestamptz)";

/// Binds: before.
/// No viewer: ingest maintenance; deletes link codes past their day, by age. Returns no row.
pub const DELETE_OLD_CODES: &str = "\
DELETE FROM account_link_code WHERE created_at < CAST($1 AS timestamptz)";

// --- linking (0035, 0036) -----------------------------------------------------
//
// Redeeming a code and making the link is one transaction: the code row is
// locked, compared, and marked used only when the link is written.

/// Binds: code_sha256, now.
/// No viewer: keyed on the sha256 of a single-use code only its holder has, after a verified
/// sign-in; locks it and returns the person id and email HMAC it was issued for. No content.
pub const LOCK_LIVE_CODE: &str = "\
SELECT person_id, email_hmac FROM account_link_code
WHERE code_sha256 = $1
  AND used_at IS NULL
  AND expires_at > CAST($2 AS timestamptz)
FOR UPDATE";

/// Binds: now, code_sha256.
/// No viewer: write; marks that code used, by its sha256. Returns no row.
pub const USE_CODE: &str = "\
UPDATE account_link_code SET used_at = CAST($1 AS timestamptz)
WHERE code_sha256 = $2";

/// Binds: sub.
/// No viewer: which person id a signed-in account's own subject is linked to, so one account cannot
/// be linked to two people. No content.
pub const SUBJECT_OWNER: &str = "\
SELECT person_id FROM person_account_link WHERE sub = $1";

/// Binds: person_id.
/// No viewer: the subject the code's own person is linked to now, keyed on that person id, so a
/// relink ends the old account's sessions. No content.
pub const LINKED_SUBJECT: &str = "\
SELECT sub FROM person_account_link WHERE person_id = $1 FOR UPDATE";

/// A relink replaces the person's row, and is announced again.
///
/// Binds: person_id, issuer, sub, email_hint, now.
/// No viewer: write; links the code's own person to the signed-in subject, with the masked email
/// the bot names. Returns no row.
pub const UPSERT_LINK: &str = "\
INSERT INTO person_account_link (person_id, issuer, sub, email_hint, linked_at)
VALUES ($1, $2, $3, $4, CAST($5 AS timestamptz))
ON CONFLICT (person_id) DO UPDATE
SET issuer = EXCLUDED.issuer,
    sub = EXCLUDED.sub,
    email_hint = EXCLUDED.email_hint,
    linked_at = EXCLUDED.linked_at,
    notified_at = NULL";

/// Binds: sub.
/// No viewer: write; ends every user session of one unlinked subject. Returns no row.
pub const END_USER_SESSIONS: &str = "\
DELETE FROM user_session WHERE sub = $1";

/// The person's Discord identity, which every other store is keyed on.
///
/// Binds: sub.
/// No viewer: identity lookup; the platform id a signed-in account's own subject is linked to. The
/// only way a /me request finds its person. No content.
pub const LINKED_PERSON: &str = "\
SELECT p.platform, p.platform_user_id
FROM person_account_link l
JOIN person_platform_id p ON p.person_id = l.person_id
WHERE l.sub = $1
ORDER BY p.platform = 'discord' DESC, p.platform_user_id
LIMIT 1";

/// The same identity, with the name `/me` shows for it.
///
/// Binds: sub.
/// No viewer: identity lookup; the platform id and name of the person a signed-in account's own
/// subject is linked to, shown to that account on /me. No content.
pub const LINKED_PROFILE: &str = "\
SELECT p.platform, p.platform_user_id, n.display_name
FROM person_account_link l
JOIN person n ON n.id = l.person_id
JOIN person_platform_id p ON p.person_id = l.person_id
WHERE l.sub = $1
ORDER BY p.platform = 'discord' DESC, p.platform_user_id
LIMIT 1";

/// Whose live code it is, for the page `/link` shows before signing in. The same conditions as
/// `LOCK_LIVE_CODE`, without the lock and without using it.
///
/// Binds: code_sha256, now.
/// No viewer: keyed on the sha256 of a single-use code only its holder has; the platform id and
/// name it was issued to, shown before sign-in so the browser knows which Discord account it would
/// link. Uses nothing.
pub const CODE_HOLDER: &str = "\
SELECT p.platform, p.platform_user_id, n.display_name
FROM account_link_code c
JOIN person n ON n.id = c.person_id
JOIN person_platform_id p ON p.person_id = c.person_id
WHERE c.code_sha256 = $1
  AND c.used_at IS NULL
  AND c.expires_at > CAST($2 AS timestamptz)
ORDER BY p.platform = 'discord' DESC, p.platform_user_id
LIMIT 1";

/// Binds: person_id.
/// No viewer: write; [Unlink] by the presser's own person id. Returns the subject only.
pub const DELETE_LINK: &str = "\
DELETE FROM person_account_link WHERE person_id = $1 RETURNING sub";

/// Binds: limit.
/// No viewer: bot maintenance; links nobody was told about yet: platform id, subject and masked
/// email, to DM each person about their own link. No content.
pub const UNANNOUNCED_LINKS: &str = "\
SELECT DISTINCT ON (l.linked_at, l.person_id)
       l.person_id, l.sub, l.email_hint, p.platform, p.platform_user_id
FROM person_account_link l
JOIN person_platform_id p ON p.person_id = l.person_id
WHERE l.notified_at IS NULL
ORDER BY l.linked_at, l.person_id, p.platform = 'discord' DESC, p.platform_user_id
LIMIT $1";

/// Binds: now, sub.
/// No viewer: write; records that one link was announced, by its subject. Returns no row.
pub const MARK_ANNOUNCED: &str = "\
UPDATE person_account_link SET notified_at = CAST($1 AS timestamptz)
WHERE sub = $2 AND notified_at IS NULL";
