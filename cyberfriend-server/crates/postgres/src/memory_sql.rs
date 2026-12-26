//! SQL for conversation memory, and where its permission predicate lives.
//!
//! What a person may see is decided *inside* the statement that returns content, with their current
//! readable set bound as `channel_ids`. A filter over fetched rows is one forgotten call away from
//! being no filter, and a LIMIT applied before it silently returns fewer turns than exist.
//!
//! The predicate is array containment: a turn's `channel_ids` must be contained in the viewer's
//! readable set, so a single revoked channel withholds the turn. A summary's `covered_channel_ids`
//! is the union of what it replaced and is checked the same way.
//!
//! Whose conversation is read is bound from the viewer's own identity in the same WHERE clause. No
//! statement here returns a turn for a person id supplied on its own.
//!
//! Memory rows are hard-deleted, never tombstoned, so the reads carry no `deleted_at` predicate.

// The person, by platform account: `$1` is the platform and `$2` the platform user id.
macro_rules! viewer_person {
    () => {
        "person_id = (
    SELECT person_id FROM person_platform_id
    WHERE platform = $1 AND platform_user_id = $2
)"
    };
}

// One location: `$3` is location_direct, `$4` location_platform and `$5` location_id.
macro_rules! location {
    () => {
        "location_direct = $3
AND location_platform = $4
AND location_id = $5"
    };
}

// --- writes -------------------------------------------------------------

/// RETURNING id tells "stored" from "dropped by the opt-out trigger", which skips the row.
///
/// Binds: person_id, location_platform, location_id, location_direct, question, answer,
/// source_channel_ids.
/// No viewer: write; stores one of the asker's own turns with its provenance. Returns the new id
/// only, which is how a row dropped by the opt-out trigger is told apart from a stored one.
pub const INSERT_TURN: &str = "
INSERT INTO conversation_turn (
    person_id, location_platform, location_id, location_direct,
    question, answer, channel_ids
) VALUES (
    $1, $2, $3, $4,
    $5, $6, CAST($7 AS bigint[])
)
RETURNING id
";

/// Serialises summarisation per person. Two summarisers racing would each delete what the other is
/// about to summarise, and the later write would replace a newer summary with an older one.
///
/// The id space is shared with [`LOCK_MESSAGE`](super::sql::LOCK_MESSAGE); a collision only makes
/// one transaction wait for another.
///
/// Binds: person_id.
/// No viewer: advisory lock; reads no table.
pub const LOCK_PERSON_MEMORY: &str = "SELECT pg_advisory_xact_lock(CAST($1 AS bigint))";

/// Deletes the turns and summaries being replaced and inserts the summary whose covered channels
/// are the union of theirs. The union is computed from the deleted rows, never accepted from the
/// caller: a summariser that under-reported its provenance would launder a revoked channel's
/// content past the recall check.
///
/// `guard` refuses a stale write: a slower summariser must not replace a summary that already
/// covers this turn or a later one. `HAVING` makes the insert a no-op when nothing was replaced, so
/// an empty summary with no provenance, which would pass every check, is never written.
///
/// Binds: person_id, through_turn_id, location_direct, location_platform, location_id, text.
/// No viewer: write; replaces one person's older turns in one location with a summary, computing
/// its covered channels from the rows it deletes rather than trusting the caller. Returns the new
/// id only. Its CTEs read channel id arrays and timestamps, never question or answer text.
pub const REPLACE_WITH_SUMMARY: &str = concat!(
    "
WITH guard AS (
    SELECT NOT EXISTS (
        SELECT 1 FROM conversation_summary
        WHERE person_id = $1 AND ",
    location!(),
    "
          AND through_turn_id >= $2
    ) AS ok
),
replaced_turns AS (
    DELETE FROM conversation_turn
    WHERE person_id = $1 AND ",
    location!(),
    "
      AND id <= $2
      AND (SELECT ok FROM guard)
    RETURNING channel_ids AS ids, created_at AS at
),
replaced_summaries AS (
    DELETE FROM conversation_summary
    WHERE person_id = $1 AND ",
    location!(),
    "
      AND (SELECT ok FROM guard)
    RETURNING covered_channel_ids AS ids, starts_at AS at
),
provenance AS (
    SELECT ids, at FROM replaced_turns
    UNION ALL
    SELECT ids, at FROM replaced_summaries
)
INSERT INTO conversation_summary (
    person_id, location_platform, location_id, location_direct,
    text, covered_channel_ids, through_turn_id, starts_at
)
SELECT
    CAST($1 AS bigint), CAST($4 AS text),
    CAST($5 AS bigint), CAST($3 AS boolean),
    CAST($6 AS text),
    COALESCE(
        (SELECT array_agg(DISTINCT c ORDER BY c) FROM provenance, unnest(ids) AS c),
        CAST('{}' AS bigint[])
    ),
    CAST($2 AS bigint),
    MIN(at)
FROM provenance
HAVING COUNT(*) > 0
RETURNING id
"
);

/// Binds: platform, platform_user_id, location_direct, location_platform, location_id.
/// No viewer: write; /forget. Keyed on the requester's own platform identity, bound as a predicate,
/// so it can delete no one else's history. Returns no row.
pub const FORGET_TURNS_AT: &str = concat!(
    "
DELETE FROM conversation_turn WHERE ",
    viewer_person!(),
    " AND ",
    location!()
);

/// Binds: platform, platform_user_id, location_direct, location_platform, location_id.
/// No viewer: write; /forget, as FORGET_TURNS_AT.
pub const FORGET_SUMMARIES_AT: &str = concat!(
    "
DELETE FROM conversation_summary WHERE ",
    viewer_person!(),
    " AND ",
    location!()
);

/// Binds: platform, platform_user_id.
/// No viewer: write; /forget everywhere, as FORGET_TURNS_AT.
pub const FORGET_TURNS_EVERYWHERE: &str = concat!(
    "
DELETE FROM conversation_turn WHERE ",
    viewer_person!()
);

/// Binds: platform, platform_user_id.
/// No viewer: write; /forget everywhere, as FORGET_TURNS_AT.
pub const FORGET_SUMMARIES_EVERYWHERE: &str = concat!(
    "
DELETE FROM conversation_summary WHERE ",
    viewer_person!()
);

/// Binds: cutoff.
/// No viewer: write; retention.
pub const PURGE_TURNS_BEFORE: &str =
    "DELETE FROM conversation_turn WHERE created_at < CAST($1 AS timestamptz)";

/// Keyed on the earliest content a summary carries, not on when it was written.
///
/// Binds: cutoff.
/// No viewer: write; retention, keyed on the oldest content a summary carries.
pub const PURGE_SUMMARIES_BEFORE: &str =
    "DELETE FROM conversation_summary WHERE starts_at < CAST($1 AS timestamptz)";

// --- reads: viewer-scoped -----------------------------------------------
//
// The channel ids come back with the text so a turn answered with this memory in its prompt can
// inherit them (see `ports::memory`).
//
// The opt-out check is belt and braces: the purge trigger has already removed an opted-out person's
// rows, and this makes a purge that somehow did not run still unable to replay them.

/// The inner query takes the newest `turn_limit` *permitted* turns; the outer one puts them oldest
/// first, the order a conversation is read in.
///
/// Binds: platform, platform_user_id, location_direct, location_platform, location_id, channel_ids,
/// turn_limit.
/// Keeps tombstones: conversation turns are never tombstoned: /forget, retention, opt-out and
/// person deletion hard-delete them, so there is no deleted_at to test.
pub const RECALL_TURNS: &str = concat!(
    "
SELECT id, question, answer, created_at, channel_ids FROM (
    SELECT t.id, t.question, t.answer, t.created_at, t.channel_ids
    FROM conversation_turn t
    WHERE t.channel_ids <@ CAST($6 AS bigint[])
      AND t.",
    viewer_person!(),
    "
      AND ",
    location!(),
    "
      AND NOT EXISTS (SELECT 1 FROM person_opt_out o WHERE o.person_id = t.person_id)
    ORDER BY t.id DESC
    LIMIT $7
) permitted
ORDER BY id ASC
"
);

/// Binds: platform, platform_user_id, location_direct, location_platform, location_id, channel_ids.
/// Keeps tombstones: summaries are hard-deleted, as RECALL_TURNS.
pub const RECALL_SUMMARIES: &str = concat!(
    "
SELECT s.text, s.through_turn_id, s.created_at, s.covered_channel_ids
FROM conversation_summary s
WHERE s.covered_channel_ids <@ CAST($6 AS bigint[])
  AND s.",
    viewer_person!(),
    "
  AND ",
    location!(),
    "
  AND NOT EXISTS (SELECT 1 FROM person_opt_out o WHERE o.person_id = s.person_id)
ORDER BY s.through_turn_id ASC
"
);
