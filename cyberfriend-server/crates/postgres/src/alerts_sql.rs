//! SQL for position alerts. The shape is that of [`super::schedules_sql`], for the same reasons.
//!
//! `CLAIM_DUE` selects, advances and returns in one statement, so an alert is read once per sweep
//! however many sweeps run, and it advances to `now + sweep` rather than from its old time, so an
//! outage is one check on return and not a burst of them. Unlike a scheduled task it returns the whole
//! row: the claim and the state the evaluation acts on are the same snapshot.
//!
//! `CREATE_WITHIN_CAP` makes the per-person cap a predicate on the insert. Only active alerts count, of
//! every kind together: one stopped by a closed position is kept for the listing, and should not use up
//! a slot.
//!
//! A range alert asked for again with an edge distance is the same watch with one more warning, not a
//! second watch: two alerts on one position would send two messages when it leaves its range. So that
//! one conflict updates the existing alert's edge distance and baseline instead of being skipped, and,
//! needing no new slot, is not stopped by the cap.

/// Binds: platform, platform_user_id.
/// No viewer: resolves a platform id to a person id; no content.
pub const RESOLVE_PERSON_ID: &str = "\
SELECT person_id FROM person_platform_id
WHERE platform = $1 AND platform_user_id = $2";

/// The row after its `id`, which a statement with two tables has to qualify.
///
/// `token_id` is a `uint256` in a `numeric(78, 0)`, which no decimal type here holds, so it is read
/// as its digits.
macro_rules! columns {
    () => {
        "\
person_id, kind, chain, address, address_source, protocol, token_id::text AS token_id, pool_ref,
token0_symbol, token1_symbol, token0_decimals, token1_decimals, fee, threshold,
asset, direction, price_level, edge_percent,
notify_return, language, state, state_since, pending_state, pending_count,
last_value, consecutive_failures, created_at, next_check_at, last_checked_at,
last_fired_at, disabled_at, disabled_reason"
    };
}

/// Inserts only while the person is under their cap, and not twice.
///
/// The conflict target names `ux_position_alert_target` by its expressions and predicate, so a
/// duplicate is skipped rather than raised; the caller tells a skip from the cap by counting
/// afterwards.
///
/// Binds: person_id, kind, chain, address, address_source, protocol, token_id, pool_ref,
/// token0_symbol, token1_symbol, token0_decimals, token1_decimals, fee, threshold, asset,
/// direction, price_level, edge_percent, notify_return, language, state, last_value, next_check_at,
/// cap.
/// No viewer: write; stores the person's own alert and returns that row.
pub const CREATE_WITHIN_CAP: &str = concat!(
    "\
INSERT INTO position_alert (
    person_id, kind, chain, address, address_source, protocol, token_id, pool_ref,
    token0_symbol, token1_symbol, token0_decimals, token1_decimals, fee, threshold,
    asset, direction, price_level, edge_percent,
    notify_return, language, state, last_value, next_check_at
)
SELECT $1, $2, $3, $4, $5, $6,
       CAST($7 AS numeric), $8, $9, $10,
       CAST($11 AS smallint), CAST($12 AS smallint),
       CAST($13 AS integer), CAST($14 AS numeric),
       $15, $16, CAST($17 AS numeric), CAST($18 AS numeric),
       CAST($19 AS boolean), $20, $21,
       CAST($22 AS numeric), CAST($23 AS timestamptz)
WHERE (
    SELECT count(*) FROM position_alert
     WHERE person_id = $1 AND disabled_at IS NULL
) < $24
   -- Adding an edge distance to a watched position takes no new slot.
   OR (CAST($18 AS numeric) IS NOT NULL AND EXISTS (
    SELECT 1 FROM position_alert
     WHERE person_id = $1 AND disabled_at IS NULL AND kind = $2
       AND coalesce(chain, '') = coalesce(CAST($3 AS text), '')
       AND coalesce(address, '') = coalesce(CAST($4 AS text), '')
       AND coalesce(token_id, -1) = coalesce(CAST($7 AS numeric), -1)
       AND coalesce(threshold, 0) = coalesce(CAST($14 AS numeric), 0)
       AND coalesce(asset, '') = coalesce(CAST($15 AS text), '')
       AND coalesce(direction, '') = coalesce(CAST($16 AS text), '')
       AND coalesce(price_level, 0) = coalesce(CAST($17 AS numeric), 0)
   ))
ON CONFLICT (person_id, kind, (coalesce(chain, '')), (coalesce(address, '')),
             (coalesce(token_id, -1)), (coalesce(threshold, 0)), (coalesce(asset, '')),
             (coalesce(direction, '')), (coalesce(price_level, 0)))
   WHERE disabled_at IS NULL
DO UPDATE SET edge_percent = EXCLUDED.edge_percent,
              state = EXCLUDED.state,
              state_since = now(),
              pending_state = NULL,
              pending_count = 0,
              last_value = EXCLUDED.last_value,
              language = EXCLUDED.language
    WHERE EXCLUDED.edge_percent IS NOT NULL
      AND position_alert.edge_percent IS DISTINCT FROM EXCLUDED.edge_percent
RETURNING id, ",
    columns!()
);

/// Binds: person_id.
/// No viewer: counts the person's own alerts.
pub const ACTIVE_COUNT: &str = "\
SELECT count(*) FROM position_alert WHERE person_id = $1 AND disabled_at IS NULL";

/// Binds: person_id.
/// No viewer: the person's own alerts, keyed on their id; no channel content.
pub const FOR_PERSON: &str = concat!(
    "\
SELECT id, ",
    columns!(),
    "
FROM position_alert
WHERE person_id = $1
ORDER BY created_at DESC, id DESC"
);

/// Bound by person as well as by id, as for scheduled tasks.
///
/// Binds: alert_id, person_id.
/// No viewer: write; deletes the person's own alert and returns no row.
pub const DELETE_OWN: &str = "\
DELETE FROM position_alert WHERE id = $1 AND person_id = $2";

/// See the module documentation. `FOR UPDATE SKIP LOCKED` keeps two sweeps from claiming the same
/// row, so correctness does not rest on one replica.
///
/// Binds: now, interval, limit, platform.
/// No viewer: the bot's sweep; returns each alert with its owner, who is the only one messaged.
pub const CLAIM_DUE: &str = concat!(
    "\
UPDATE position_alert a
   SET next_check_at = CAST($1 AS timestamptz) + make_interval(secs => $2)
  FROM (
      SELECT id FROM position_alert
      WHERE disabled_at IS NULL AND next_check_at <= CAST($1 AS timestamptz)
      ORDER BY next_check_at
      LIMIT $3
      FOR UPDATE SKIP LOCKED
  ) due
 WHERE a.id = due.id
RETURNING a.id, ",
    columns!(),
    ",
          (SELECT platform_user_id FROM person_platform_id p
            WHERE p.person_id = a.person_id AND p.platform = $4
            LIMIT 1) AS platform_user_id"
);

/// One sweep's decision about one alert. A failed read only counts; every other field is what
/// the evaluator returned, which for a failure is the state it already had.
///
/// Binds: state, state_since, pending_state, pending_count, last_value, now, failed, fired,
/// disable_reason, alert_id.
/// No viewer: write; records one sweep of one alert and returns no row.
pub const RECORD: &str = "\
UPDATE position_alert
   SET state = $1,
       state_since = CAST($2 AS timestamptz),
       pending_state = $3,
       pending_count = $4,
       last_value = CAST($5 AS numeric),
       last_checked_at = CAST($6 AS timestamptz),
       consecutive_failures = CASE WHEN $7 THEN consecutive_failures + 1 ELSE 0 END,
       last_fired_at = CASE WHEN $8 THEN CAST($6 AS timestamptz) ELSE last_fired_at END,
       disabled_at = CASE WHEN CAST($9 AS text) IS NULL THEN disabled_at
                          ELSE CAST($6 AS timestamptz) END,
       disabled_reason = coalesce(CAST($9 AS text), disabled_reason)
 WHERE id = $10";

/// Stops every alert of a person whose direct messages are closed. Kept rather than deleted,
/// like a disabled scheduled task.
///
/// Binds: now, reason, person_id.
/// No viewer: write; stops the person's own alerts and returns no row.
pub const DISABLE_FOR_PERSON: &str = "\
UPDATE position_alert
   SET disabled_at = CAST($1 AS timestamptz), disabled_reason = $2
 WHERE person_id = $3 AND disabled_at IS NULL";
