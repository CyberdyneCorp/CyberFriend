//! SQL for the usage view: who must not appear, names, and voice seconds.
//!
//! None of these returns channel content. They run on every usage request, never cached: the answer to
//! "who has opted out or erased" has to be the current one.
//!
//! Platform ids are compared as text because that is how the trace store holds them (`userId`). A person
//! with an erasure still open is excluded entirely, and a person whose erasure completed keeps
//! `person.erased_before`, which cuts everything up to it.

/// No viewer: platform ids of opted-out people and people being erased, so the usage view can drop
/// them. Ids only, no content.
pub const EXCLUDED_PEOPLE: &str = "\
SELECT DISTINCT p.platform_user_id::text AS user_id
FROM person_platform_id p
WHERE EXISTS (SELECT 1 FROM person_opt_out o WHERE o.person_id = p.person_id)
   OR EXISTS (
        SELECT 1 FROM erasure_request e
        WHERE e.person_id = p.person_id AND e.completed_at IS NULL
   )";

/// No viewer: platform ids and erasure times, so the usage view drops everything up to an erasure.
/// No content.
pub const ERASED_PEOPLE: &str = "\
SELECT p.platform_user_id::text AS user_id, pe.erased_before
FROM person_platform_id p
JOIN person pe ON pe.id = p.person_id
WHERE pe.erased_before IS NOT NULL";

/// Traces whose deletion was requested and that the trace store may still hold: not confirmed
/// yet, or confirmed within the last day (Langfuse deletes asynchronously).
///
/// Not bounded by `created_at`: a trace found by the asker search or by the retention sweep is
/// recorded with the time it was found, not the time it was traced, so a window bound would
/// miss it. The set stays small because confirmed rows age out after a day.
///
/// A trace whose asker is opted out or being erased is left out: that person is excluded whole,
/// so listing their traces again would only lengthen the trace store's query (one opt-out marks
/// every trace the person asked).
///
/// Binds: confirmed_after.
/// No viewer: ids of exported traces whose deletion was requested, so the usage view leaves them
/// out. No content.
pub const PENDING_TRACES: &str = "\
SELECT t.trace_id
FROM trace_export t
WHERE t.deletion_requested_at IS NOT NULL
  AND (t.deleted_at IS NULL OR t.deleted_at > $1)
  AND NOT EXISTS (
        SELECT 1 FROM person_platform_id p
        WHERE p.platform_user_id = t.asker_platform_user_id
          AND (
                EXISTS (SELECT 1 FROM person_opt_out o WHERE o.person_id = p.person_id)
             OR EXISTS (
                    SELECT 1 FROM erasure_request e
                    WHERE e.person_id = p.person_id AND e.completed_at IS NULL
                )
          )
  )";

/// Binds: ids.
/// No viewer: display names for the platform ids in an operator's usage summary; a name, never
/// anything the person wrote.
pub const NAMES: &str = "\
SELECT p.platform_user_id::text AS user_id, pe.display_name
FROM person_platform_id p
JOIN person pe ON pe.id = p.person_id
WHERE p.platform_user_id = ANY($1)
  AND pe.display_name <> ''";

/// Binds: user_id.
/// No viewer: one person's id, name and tracing-notice time, for the audited admin questions view.
/// No content.
pub const PERSON: &str = "\
SELECT pe.id, pe.display_name, pe.tracing_notice_at
FROM person_platform_id p
JOIN person pe ON pe.id = p.person_id
WHERE p.platform_user_id = $1
ORDER BY (p.platform = 'discord') DESC, p.platform
LIMIT 1";

/// Seconds per person in the months the window touches, named by the person's lowest platform
/// id; nobody opted out or being erased.
///
/// Binds: first_month, until.
/// No viewer: transcribed seconds per person from the voice ledger, excluded people left out.
/// Numbers only.
pub const VOICE_BY_PERSON: &str = "\
SELECT (
         SELECT min(pp.platform_user_id) FROM person_platform_id pp
         WHERE pp.person_id = m.person_id
       )::text AS user_id,
       sum(m.seconds)::bigint AS seconds
FROM media_usage m
WHERE m.month >= $1 AND m.month < $2
  AND NOT EXISTS (SELECT 1 FROM person_opt_out o WHERE o.person_id = m.person_id)
  AND NOT EXISTS (
        SELECT 1 FROM erasure_request e
        WHERE e.person_id = m.person_id AND e.completed_at IS NULL
  )
GROUP BY m.person_id";

/// Binds: first_month, until.
/// No viewer: the anonymous voice seconds total folded from erased people. A number.
pub const VOICE_ANONYMOUS: &str = "\
SELECT COALESCE(sum(seconds), 0)::bigint
FROM media_usage_anonymous
WHERE month >= $1 AND month < $2";
