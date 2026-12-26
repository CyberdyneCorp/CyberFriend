//! SQL for feature requests.
//!
//! Suggestions are not channel content, so no statement here binds a set of readable channels. What
//! stands in for it is the person: every statement of the author's side is keyed on the requester's own
//! person id in its WHERE clause, so reading or changing somebody else's suggestion is not a query it
//! can run.
//!
//! A submission first takes `LOCK_PERSON`, a row lock on the requester's person row held to the end of
//! the transaction. That is what makes the daily limit hold: under READ COMMITTED the count in
//! `INSERT_WITHIN_LIMIT` sees only committed rows, so without the lock parallel submissions would each
//! count the same total and all write. `FOR NO KEY UPDATE` does not block the key-share locks other
//! tables' foreign keys take on the person row.
//!
//! A BEFORE INSERT trigger also drops the row for a person who has opted out, and RETURNING then yields
//! nothing; the store checks the opt-out itself first, so it writes nothing, not even their name.

/// Binds: person_id.
/// No viewer: row lock on the submitter's own person row, keyed on their person id, so the daily
/// limit's count holds. Returns the id only.
pub const LOCK_PERSON: &str = "\
SELECT id FROM person WHERE id = $1 FOR NO KEY UPDATE";

/// Only a placeholder name is replaced: the account id a person row is created with when somebody
/// talks to the assistant before ingest has seen them. A name ingest keeps current is left alone.
///
/// Binds: display_name, person_id, placeholder.
/// No viewer: write; replaces the account-id placeholder name of the submitter's own person row
/// with their Discord name. Returns no row.
pub const NAME_PLACEHOLDER_PERSON: &str = "\
UPDATE person SET display_name = $1
WHERE id = $2 AND display_name = $3";

/// Binds: person_id, normalized_hash.
/// No viewer: the id of the submitter's own earlier suggestion with the same normalised text, keyed
/// on their person id. No content.
pub const EXISTING_BY_HASH: &str = "\
SELECT id FROM feature_request
WHERE person_id = $1 AND normalized_hash = $2";

/// Binds: person_id, text, normalized_hash, language, source_kind, platform, guild_id, channel_id,
/// now, daily_limit.
/// No viewer: write; stores the submitter's own words against the person id the adapter resolved
/// from their platform identity. Returns the id only.
pub const INSERT_WITHIN_LIMIT: &str = "\
INSERT INTO feature_request (
    person_id, text, normalized_hash, language, source_kind, platform,
    guild_id, channel_id, created_at, updated_at
)
SELECT $1, $2, $3, $4, $5, $6,
       $7, $8, CAST($9 AS timestamptz), CAST($9 AS timestamptz)
WHERE (
    SELECT count(*) FROM feature_request
    WHERE person_id = $1
      AND created_at > CAST($9 AS timestamptz) - interval '24 hours'
) < $10
ON CONFLICT (person_id, normalized_hash) DO NOTHING
RETURNING id";

/// Binds: person_id.
/// No viewer: a flag for the submitter's own person id.
pub const IS_OPTED_OUT: &str = "\
SELECT EXISTS (SELECT 1 FROM person_opt_out WHERE person_id = $1)";

/// Binds: person_id, limit.
/// No viewer: returns suggestions, but only the requester's own: the person id is resolved from
/// their platform identity and bound in the WHERE clause. A suggestion is the person's own words,
/// never channel content.
pub const FOR_PERSON: &str = "\
SELECT id, text, status, created_at, notify_on_change
FROM feature_request
WHERE person_id = $1
ORDER BY created_at DESC, id DESC
LIMIT $2";

/// Bound by person as well as by id, so the number in somebody's listing cannot be used to
/// change another person's row. `notified_status` starts at the status they were told about in
/// the acknowledgement, so the status sweep messages them about the next change and not about
/// this one.
///
/// Binds: notify, request_id, person_id.
/// No viewer: write; the requester's answer to 'tell you when its status changes?', keyed on their
/// person id as well as the row id. Returns no row.
pub const SET_NOTIFY: &str = "\
UPDATE feature_request
   SET notify_on_change = $1,
       notified_status = COALESCE(notified_status, status)
WHERE id = $2 AND person_id = $3";

// --- triage: the console's view of every suggestion ---------------------------
//
// These read every person's suggestions, which is the point: the console is
// where the team reads them. A suggestion is the person's own words, given to
// the team with a disclosure, and never channel content, so there is no
// channel predicate to bind. What is returned is the row itself, the person's
// current display name, and a count, never the platform id.

macro_rules! triage_columns {
    () => {
        "\
    fr.id, fr.text, fr.language, fr.status, fr.admin_note, fr.duplicate_of,
    fr.source_kind, fr.created_at, fr.updated_at, fr.updated_by,
    p.display_name AS person_name,
    (SELECT count(DISTINCT other.person_id) FROM feature_request other
      WHERE other.normalized_hash = fr.normalized_hash
        AND other.person_id <> fr.person_id) AS same_text_elsewhere"
    };
}

/// Binds: status, limit, offset.
/// No viewer: the admin console's list of every suggestion, with the author's display name and a
/// count of others with the same text. A suggestion is the person's own words given to the team
/// with a disclosure, never channel content, so there is no channel to scope by.
pub const TRIAGE_PAGE: &str = concat!(
    "\
SELECT ",
    triage_columns!(),
    "
FROM feature_request fr
JOIN person p ON p.id = fr.person_id
WHERE (CAST($1 AS text) IS NULL OR fr.status = CAST($1 AS text))
ORDER BY fr.created_at DESC, fr.id DESC
LIMIT $2 OFFSET $3"
);

/// Binds: status.
/// No viewer: a count of suggestions for the console's pager, optionally one status. No content.
pub const TRIAGE_COUNT: &str = "\
SELECT count(*) FROM feature_request
WHERE (CAST($1 AS text) IS NULL OR status = CAST($1 AS text))";

/// Locked for the rest of the transaction, so the "before" an admin's change is recorded
/// against is the row the change was applied to.
///
/// Binds: request_id.
/// No viewer: one suggestion by id for an admin's triage, locked so the change is recorded against
/// the row it was applied to; the person's own words, never channel content.
pub const TRIAGE_ROW: &str = concat!(
    "\
SELECT ",
    triage_columns!(),
    "
FROM feature_request fr
JOIN person p ON p.id = fr.person_id
WHERE fr.id = $1
FOR UPDATE OF fr"
);

/// Binds: request_id.
/// No viewer: a flag: whether the suggestion an admin names as the original exists.
pub const TRIAGE_EXISTS: &str = "\
SELECT EXISTS (SELECT 1 FROM feature_request WHERE id = $1)";

/// Binds: status, admin_note, duplicate_of, now, updated_by, request_id.
/// No viewer: write; an admin's status, note and duplicate link on one suggestion, keyed on its id.
/// Returns no row.
pub const TRIAGE_UPDATE: &str = "\
UPDATE feature_request
   SET status = $1,
       admin_note = $2,
       duplicate_of = $3,
       updated_at = CAST($4 AS timestamptz),
       updated_by = $5
WHERE id = $6";

// --- status news: the bot's sweep ------------------------------------------------
//
// A row is news when its author said yes to "tell you when its status
// changes?" (`notify_on_change`, which also set `notified_status` to the
// status they were told about) and the status has moved since. Claiming
// advances `notified_status` first, so each change is sent once; an unsent
// message is put back with RELEASE_STATUS_NEWS.
//
// Skipped, and left unclaimed: people who opted out (their rows are purged
// anyway), people who turned notifications off, and people whose direct
// messages are known to be closed. The recipient is the platform account the
// suggestion was made from.

/// Binds: limit.
/// No viewer: write and read; claims status changes to announce to authors who opted in, returning
/// each author's own suggestion and platform id so the bot can message them their own words. Never
/// channel content.
pub const CLAIM_STATUS_NEWS: &str = "\
WITH due AS (
    SELECT fr.id, fr.notified_status AS previous,
           ppi.platform, ppi.platform_user_id
    FROM feature_request fr
    JOIN LATERAL (
        SELECT platform, platform_user_id FROM person_platform_id
        WHERE person_id = fr.person_id AND platform = fr.platform
        ORDER BY platform_user_id
        LIMIT 1
    ) ppi ON true
    LEFT JOIN notification_preference pref ON pref.person_id = fr.person_id
    WHERE fr.notify_on_change
      AND fr.notified_status IS NOT NULL
      AND fr.status <> fr.notified_status
      AND NOT EXISTS (
          SELECT 1 FROM person_opt_out o WHERE o.person_id = fr.person_id
      )
      AND (pref.person_id IS NULL
           OR (pref.enabled AND pref.undeliverable_at IS NULL))
    ORDER BY fr.updated_at, fr.id
    LIMIT $1
    FOR UPDATE OF fr SKIP LOCKED
)
UPDATE feature_request fr
   SET notified_status = fr.status
  FROM due
 WHERE fr.id = due.id
RETURNING fr.id, fr.status, fr.language, fr.text, due.previous,
          due.platform, due.platform_user_id";

/// Binds: previous, request_id, claimed.
/// No viewer: write; puts back a claim whose message was not sent, keyed on the row id and the
/// status it claimed. Returns no row.
pub const RELEASE_STATUS_NEWS: &str = "\
UPDATE feature_request
   SET notified_status = $1
WHERE id = $2 AND notified_status = $3";
