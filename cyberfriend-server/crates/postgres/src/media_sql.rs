//! SQL for the media usage ledger.
//!
//! Accounting, not content: no statement here reads or writes anything a person said. Every
//! statement is keyed on one person's own platform identity or on a month.

/// One lock for the whole ledger, held to the end of the transaction: the check and the charge must
/// not interleave with another voice note's, or two of them could both fit under the month's last
/// minute.
///
/// No viewer: advisory lock; reads no table.
pub const LOCK_LEDGER: &str = "SELECT pg_advisory_xact_lock(hashtext('media_usage'))";

/// Binds: platform, platform_user_id.
/// No viewer: identity lookup; the asker's own person id and whether they opted out, keyed on their
/// platform identity. No content.
pub const PERSON_OF: &str = "
SELECT p.person_id,
       EXISTS (SELECT 1 FROM person_opt_out o WHERE o.person_id = p.person_id) AS opted_out
FROM person_platform_id p
WHERE p.platform = $1 AND p.platform_user_id = $2
";

/// What this person has used on their own questions this month, and what everybody has used on
/// anything, including the seconds of people who erased their data, folded into
/// `media_usage_anonymous` so the ceiling stays true.
///
/// Binds: person_id, month.
/// No viewer: accounting; two sums of seconds for one month -- the asker's and everyone's. Returns
/// numbers, never who or what.
pub const MONTH_USAGE: &str = "
SELECT
    COALESCE(SUM(seconds) FILTER (
        WHERE person_id = $1 AND purpose = 'question'
    ), 0) AS mine,
    COALESCE(SUM(seconds), 0)
      + (SELECT COALESCE(SUM(seconds), 0) FROM media_usage_anonymous WHERE month = $2)
      AS everyone
FROM media_usage
WHERE month = $2
";

/// Binds: person_id, month, seconds.
/// No viewer: write; adds seconds to the asker's row for the month.
pub const CHARGE: &str = "
INSERT INTO media_usage (person_id, month, purpose, seconds)
VALUES ($1, $2, 'question', $3)
ON CONFLICT (person_id, month, purpose)
DO UPDATE SET seconds = media_usage.seconds + EXCLUDED.seconds, updated_at = now()
";
