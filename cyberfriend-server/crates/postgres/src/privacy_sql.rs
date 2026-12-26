//! SQL for `/privacy`: everything held about one person, read-only.
//!
//! Every statement is keyed on the asker's own person id in its WHERE clause, so nobody else's rows are
//! a query this module can run. The two that read channel content (archived messages and their media)
//! also bind `channel_ids`, the channels the person can read now, so a message in a channel they cannot
//! read is neither counted nor named.

/// Binds: person_id.
/// No viewer: the asker's own opt-out flag, keyed on their person id.
pub const IS_OPTED_OUT: &str = "\
SELECT EXISTS (SELECT 1 FROM person_opt_out WHERE person_id = $1)";

/// Binds: person_id.
/// No viewer: the platform names of the asker's own accounts, keyed on their person id.
pub const PLATFORMS: &str = "\
SELECT DISTINCT platform FROM person_platform_id
WHERE person_id = $1
ORDER BY platform";

/// Binds: person_id.
/// No viewer: returns fact values, but only the asker's own, keyed on the asker's own person id,
/// resolved from the interaction's user; the guild view drops the values.
pub const FACTS: &str = "\
SELECT kind, value FROM person_fact
WHERE person_id = $1
ORDER BY kind, value";

/// Binds: person_id.
/// No viewer: counts of the asker's own remembered turns and summaries, keyed on the asker's own
/// person id, resolved from the interaction's user. No content.
pub const MEMORY_COUNTS: &str = "\
SELECT location_direct AS direct, sum(turns) AS turns, sum(summaries) AS summaries
FROM (
    SELECT location_direct, 1 AS turns, 0 AS summaries
    FROM conversation_turn WHERE person_id = $1
    UNION ALL
    SELECT location_direct, 0, 1
    FROM conversation_summary WHERE person_id = $1
) held
GROUP BY location_direct";

/// Binds: person_id, limit.
/// No viewer: the asker's own questions to the assistant, keyed on the asker's own person id,
/// resolved from the interaction's user; shown in their DM only.
pub const RECENT_QUESTIONS: &str = "\
SELECT question FROM conversation_turn
WHERE person_id = $1
ORDER BY created_at DESC, id DESC
LIMIT $2";

/// Binds: person_id.
/// No viewer: the asker's own scheduled questions, keyed on the asker's own person id, resolved
/// from the interaction's user.
pub const TASKS: &str = "\
SELECT id, question, interval_hours, last_outcome, disabled_at IS NOT NULL AS disabled
FROM scheduled_task
WHERE person_id = $1
ORDER BY id";

/// Binds: person_id.
/// No viewer: the asker's own alerts, keyed on the asker's own person id, resolved from the
/// interaction's user.
pub const ALERTS: &str = "\
SELECT id, kind, chain, address, asset FROM position_alert
WHERE person_id = $1
ORDER BY id";

/// No preference row means the person never chose; the setting reads as NULL.
///
/// Binds: person_id.
/// No viewer: the asker's own notification setting and queued count, keyed on the asker's own
/// person id, resolved from the interaction's user. No content.
pub const NOTIFICATIONS: &str = "\
SELECT
    (SELECT enabled FROM notification_preference WHERE person_id = $1) AS enabled,
    (SELECT count(*) FROM notification
      WHERE person_id = $1 AND settled_at IS NULL) AS queued";

/// Binds: person_id, month.
/// No viewer: the asker's own voice seconds this month, keyed on the asker's own person id,
/// resolved from the interaction's user. No content.
pub const VOICE_SECONDS: &str = "\
SELECT COALESCE(sum(seconds), 0) FROM media_usage
WHERE person_id = $1 AND month = $2";

/// Binds: person_id, channel_ids.
pub const MEDIA: &str = "\
SELECT mm.kind, count(*) AS rows, count(mm.text) AS with_text
FROM message_media mm
JOIN message m ON m.id = mm.message_id
WHERE m.author_person_id = $1
  AND m.channel_id = ANY($2)
  AND m.deleted_at IS NULL
GROUP BY mm.kind
ORDER BY mm.kind";

/// Binds: person_id.
/// No viewer: the asker's own suggestions, keyed on the asker's own person id, resolved from the
/// interaction's user; a suggestion is their own words.
pub const SUGGESTIONS: &str = "\
SELECT id, text, status FROM feature_request
WHERE person_id = $1
ORDER BY id DESC";

/// Only live tokens: a revoked one no longer grants anything and holds only its label and a
/// hash.
///
/// Binds: person_id.
/// No viewer: labels and dates of the asker's own live tokens, keyed on the asker's own person id,
/// resolved from the interaction's user. Never the hash.
pub const TOKENS: &str = "\
SELECT t.label, t.issued_at
FROM mcp_token t
JOIN person_platform_id p
  ON p.platform = t.platform AND p.platform_user_id = t.platform_user_id
WHERE p.person_id = $1 AND t.revoked_at IS NULL
ORDER BY t.issued_at";

/// The last four characters and the date only: the key itself is ciphertext and is never read
/// here.
///
/// Binds: person_id.
/// No viewer: the service, last four characters and date of the asker's own connected-app keys,
/// keyed on the asker's own person id. Never the ciphertext.
pub const KEYS: &str = "\
SELECT kind, last4, created_at FROM person_secret
WHERE person_id = $1
ORDER BY kind";

/// Binds: person_id, channel_ids.
pub const ARCHIVED_BY_CHANNEL: &str = "\
SELECT channel_id, count(*) AS messages
FROM message
WHERE author_person_id = $1
  AND channel_id = ANY($2)
  AND deleted_at IS NULL
GROUP BY channel_id
ORDER BY channel_id";

/// Still held in the trace store: a trace whose deletion was requested but not yet confirmed is
/// still there, so it is counted.
///
/// Binds: person_id.
/// No viewer: a count of traces of the asker's own questions, keyed on the asker's own person id,
/// resolved from the interaction's user. No content.
pub const TRACES: &str = "\
SELECT count(*) FROM trace_export t
JOIN person_platform_id p ON p.platform_user_id = t.asker_platform_user_id
WHERE p.person_id = $1 AND t.deleted_at IS NULL";
