//! SQL for scheduled tasks, and the two statements that carry the design.
//!
//! `CLAIM_DUE` selects, advances and returns in one statement, so a task is claimed once however many
//! sweeps run. The advance happens *before* the run: a crash midway through costs one answer instead of
//! looping on the same task forever.
//!
//! It advances to `now + interval`, not `next_run_at + interval`. That is the whole of "a missed window
//! is skipped, not replayed": an hourly task whose time passed six times during an outage would
//! otherwise send six messages the moment the bot came back.
//!
//! `CREATE_WITHIN_CAP` makes the cap a predicate on the insert rather than a count read and then
//! checked, because two commands arriving together would each read the same count and both write.

/// Binds: platform, platform_user_id.
/// No viewer: resolves a platform id to a person id; no content.
pub const RESOLVE_PERSON_ID: &str = "\
SELECT person_id FROM person_platform_id
WHERE platform = $1 AND platform_user_id = $2";

/// Inserts only while the person is under their cap.
///
/// Binds: person_id, question, interval_hours, first_run_at, cap.
/// No viewer: write; stores the person's own task and returns that row.
pub const CREATE_WITHIN_CAP: &str = "\
INSERT INTO scheduled_task (person_id, question, interval_hours, next_run_at)
SELECT $1, $2, $3, CAST($4 AS timestamptz)
WHERE (
    SELECT count(*) FROM scheduled_task WHERE person_id = $1
) < $5
RETURNING id, question, interval_hours, next_run_at, created_at,
          last_run_at, last_outcome, disabled_at, disabled_reason";

/// Binds: person_id.
/// No viewer: the person's own tasks, keyed on their id; no channel content.
pub const FOR_PERSON: &str = "\
SELECT id, question, interval_hours, next_run_at, created_at,
       last_run_at, last_outcome, disabled_at, disabled_reason
FROM scheduled_task
WHERE person_id = $1
ORDER BY created_at DESC, id DESC";

/// Bound by person as well as by id. Without `person_id` in the WHERE clause this would delete
/// anybody's task by number, and the number is visible in its owner's own listing.
///
/// Binds: task_id, person_id.
/// No viewer: write; deletes the person's own task and returns no row.
pub const DELETE_OWN: &str = "\
DELETE FROM scheduled_task WHERE id = $1 AND person_id = $2";

/// See the module documentation. `FOR UPDATE SKIP LOCKED` in the subquery is what keeps two sweeps
/// from claiming the same row even though one replica is the intended deployment: the statement
/// should not be correct only by configuration.
///
/// Opted-out people are skipped as well as purged. `purge_person_derived` deletes their tasks
/// when they opt out; the filter is what keeps a task written afterwards (the table has no
/// insert guard) from ever running.
///
/// Binds: now, limit, platform.
/// No viewer: the bot's sweep; returns each question with its owner, who is the only one answered,
/// with what they may read then.
pub const CLAIM_DUE: &str = "\
UPDATE scheduled_task s
   SET next_run_at = CAST($1 AS timestamptz)
                     + make_interval(hours => s.interval_hours)
  FROM (
      SELECT id FROM scheduled_task
      WHERE disabled_at IS NULL AND next_run_at <= CAST($1 AS timestamptz)
        AND NOT EXISTS (
            SELECT 1 FROM person_opt_out o WHERE o.person_id = scheduled_task.person_id
        )
      ORDER BY next_run_at
      LIMIT $2
      FOR UPDATE SKIP LOCKED
  ) due
 WHERE s.id = due.id
RETURNING s.id, s.question, s.person_id,
          (SELECT platform_user_id FROM person_platform_id p
            WHERE p.person_id = s.person_id AND p.platform = $3
            LIMIT 1) AS platform_user_id";

/// Binds: now, outcome, task_id.
/// No viewer: write; records the outcome of a run and returns no row.
pub const RECORD_RUN: &str = "\
UPDATE scheduled_task
   SET last_run_at = CAST($1 AS timestamptz), last_outcome = $2
 WHERE id = $3";

/// Stops every task of a person whose direct messages are closed.
///
/// Kept rather than deleted, like a settled notification: "why did this stop?" is the question
/// this feature will be asked, and a deleted row answers it with silence.
///
/// Binds: now, reason, person_id.
/// No viewer: write; stops the person's own tasks and returns no row.
pub const DISABLE_FOR_PERSON: &str = "\
UPDATE scheduled_task
   SET disabled_at = CAST($1 AS timestamptz), disabled_reason = $2
 WHERE person_id = $3 AND disabled_at IS NULL";
