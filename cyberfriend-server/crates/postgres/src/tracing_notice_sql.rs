//! SQL for the one-time tracing notice.
//!
//! The claim is one conditional UPDATE, so "shown once" holds without a lock: under READ COMMITTED a
//! second concurrent UPDATE waits for the first, then re-checks the version against the committed row
//! and matches nothing.

/// Binds: version, now, person_id.
/// No viewer: write; a notice version and time on the asker's own person row, refused for an
/// opted-out person. No content.
pub const CLAIM_NOTICE: &str = "\
UPDATE person
SET tracing_notice_version = $1, tracing_notice_at = $2
WHERE id = $3
  AND COALESCE(tracing_notice_version, 0) < $1
  AND NOT EXISTS (SELECT 1 FROM person_opt_out o WHERE o.person_id = $3)
RETURNING id";
