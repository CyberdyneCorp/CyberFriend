//! SQL for a person's own connected-app keys (`person_secret`).
//!
//! Every statement that reads or deletes is keyed on the requester's own platform identity in its WHERE
//! clause, so reading somebody else's key is not a query this module can run.
//!
//! Rows hold ciphertext and the last four characters, never the key. A key saved by an opted-out person
//! is dropped by a BEFORE INSERT trigger, and RETURNING then yields nothing.

macro_rules! requester {
    () => {
        "\
person_id = (
    SELECT person_id FROM person_platform_id
    WHERE platform = $1 AND platform_user_id = $2
)"
    };
}

/// One key per (person, kind): connecting again replaces it and its date.
///
/// Binds: person_id, kind, ciphertext, last4.
/// No viewer: write; stores ciphertext against the person id the adapter resolved from the DM
/// author's own platform identity. Returns the date only.
pub const UPSERT_KEY: &str = "\
INSERT INTO person_secret (person_id, kind, ciphertext, last4)
VALUES ($1, $2, $3, $4)
ON CONFLICT (person_id, kind)
DO UPDATE SET ciphertext = EXCLUDED.ciphertext, last4 = EXCLUDED.last4, created_at = now()
RETURNING created_at";

/// The opt-out check is belt and braces: the purge has already removed the row.
///
/// Binds: platform, platform_user_id, kind.
/// No viewer: returns one ciphertext, but only the requester's own: keyed on their platform
/// identity in the WHERE clause, for the bearer of their own call.
pub const KEY_OF_REQUESTER: &str = concat!(
    "\
SELECT s.person_id, s.ciphertext
FROM person_secret s
WHERE s.",
    requester!(),
    "
  AND s.kind = $3
  AND NOT EXISTS (SELECT 1 FROM person_opt_out o WHERE o.person_id = s.person_id)"
);

/// The same key under another seal. Keyed on the ciphertext that was opened, so a key replaced or
/// forgotten in between is left as it is.
///
/// Binds: person_id, kind, the ciphertext read, the new one.
/// No viewer: write; the same key sealed with its server's address, keyed on the person, the kind
/// and the ciphertext just read for its owner's call. Returns no row.
pub const RESEAL_KEY: &str = "\
UPDATE person_secret SET ciphertext = $4
WHERE person_id = $1 AND kind = $2 AND ciphertext = $3";

/// Binds: platform, platform_user_id.
/// No viewer: write; /forget and the like, keyed on the requester's own platform identity. Returns
/// no row.
pub const FORGET_ALL_KEYS: &str = concat!(
    "\
DELETE FROM person_secret WHERE ",
    requester!()
);

/// What a key may be shown as: its last four characters and date. Never the ciphertext, so
/// showing a key cannot open one.
///
/// Binds: platform, platform_user_id, kind.
/// No viewer: the last four characters and date of the requester's own key, keyed on their platform
/// identity in the WHERE clause. Never the ciphertext.
pub const HELD_KEY_OF_REQUESTER: &str = concat!(
    "\
SELECT s.last4, s.created_at
FROM person_secret s
WHERE s.",
    requester!(),
    "
  AND s.kind = $3
  AND NOT EXISTS (SELECT 1 FROM person_opt_out o WHERE o.person_id = s.person_id)"
);

/// Binds: platform, platform_user_id, kind.
/// No viewer: write; "forget my CyberWealth key", keyed on the requester's own platform identity
/// and the one kind. Returns no row.
pub const FORGET_KEY: &str = concat!(
    "\
DELETE FROM person_secret WHERE ",
    requester!(),
    " AND kind = $3"
);
