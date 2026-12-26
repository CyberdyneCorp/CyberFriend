//! SQL for extracted asks, and the one place their permission predicate lives.
//!
//! Every statement that returns an ask binds the viewer's readable channel set into its own WHERE
//! clause, so the filter constrains the scan rather than its output. It matters more here than for
//! raw messages: an ask is a *summary*, it travels, reads as neutral fact, and has lost the context
//! that would have signalled sensitivity.
//!
//! Every read joins `message` and requires the source to be alive, so a tombstone removes the ask
//! from answers, counts and correction the moment it lands.

// --- writes -------------------------------------------------------------

/// Binds: ask_key, source_message_id, channel_id, thread_id, requester_person_id, addressee_kind,
/// addressee_person_id, addressee_group, kind, text, confidence, asked_at.
/// No viewer: write; stores an extracted ask.
pub const UPSERT_ASK: &str = "
INSERT INTO ask (
    ask_key, source_message_id, channel_id, thread_id, requester_person_id,
    addressee_kind, addressee_person_id, addressee_group, kind, text,
    confidence, asked_at
) VALUES (
    $1, $2, $3, CAST($4 AS bigint),
    $5, $6, CAST($7 AS bigint),
    CAST($8 AS text), $9, $10, $11, $12
)
ON CONFLICT (ask_key) DO UPDATE SET
    text = EXCLUDED.text,
    confidence = EXCLUDED.confidence,
    channel_id = EXCLUDED.channel_id,
    thread_id = EXCLUDED.thread_id,
    asked_at = EXCLUDED.asked_at
-- status, closed_at and closed_by are deliberately NOT updated. They record
-- events that were observed; a second extraction pass has observed nothing,
-- and resetting an answered ask to open would resurrect finished work.
";

/// Withdraws asks a re-run no longer finds, so reprocessing a window cannot leave a stale
/// obligation behind. Corrected asks are exempt: the addressee has already spoken about those, and
/// that outranks anything extraction concludes.
///
/// Binds: source_message_id, keep.
/// No viewer: write; withdraws asks a re-run no longer finds.
pub const PRUNE_ASKS: &str = "
DELETE FROM ask a
WHERE a.source_message_id = $1
  AND a.ask_key <> ALL(CAST($2 AS text[]))
  AND NOT EXISTS (SELECT 1 FROM ask_correction c WHERE c.ask_key = a.ask_key)
";

/// Binds: message_id, person_id, emoji, at.
/// No viewer: write; an observed reaction.
pub const RECORD_REACTION: &str = "
INSERT INTO ask_reaction (message_id, person_id, emoji, reacted_at)
SELECT $1, $2, $3, $4
WHERE EXISTS (SELECT 1 FROM message WHERE id = $1 AND deleted_at IS NULL)
ON CONFLICT (message_id, person_id, emoji) DO NOTHING
";

// --- state, from observed events only -----------------------------------
//
// No model is consulted by any of these. Each one names an event that either happened or did not,
// which is what makes the state auditable.

/// No viewer: write; state transition from an event.
pub const CLOSE_ANSWERED_BY_REPLY: &str = "
UPDATE ask a SET status = 'answered', closed_at = r.created_at, closed_by = 'reply'
FROM message r
WHERE a.status IN ('open', 'stale')
  AND a.addressee_kind = 'person'
  AND r.author_person_id = a.addressee_person_id
  AND r.deleted_at IS NULL
  AND r.created_at > a.asked_at
  AND r.channel_id = a.channel_id
  -- In-thread, or a direct reply to the asking message. A later message from
  -- the same person elsewhere in the channel is not an answer: people talk
  -- about other things in the same room, and counting that as closure loses
  -- real asks silently.
  AND (
      r.reply_to_id = a.source_message_id
      OR (a.thread_id IS NOT NULL AND r.thread_id = a.thread_id)
  )
";

/// Binds: emojis.
/// No viewer: write; state transition from an event.
pub const CLOSE_ANSWERED_BY_REACTION: &str = "
UPDATE ask a SET status = 'answered', closed_at = x.reacted_at, closed_by = 'reaction'
FROM ask_reaction x
WHERE a.status IN ('open', 'stale')
  AND a.addressee_kind = 'person'
  AND x.message_id = a.source_message_id
  AND x.person_id = a.addressee_person_id
  AND x.emoji = ANY($1)
  -- The acknowledgement has to come after the thing it acknowledges. Its
  -- sibling above carries the same guard: without it a tick left on a
  -- message for some earlier reason closes an ask the moment extraction
  -- creates one, so the obligation is answered before anybody has read it.
  AND x.reacted_at > a.asked_at
";

/// The same rule as the periodic pass, for one message: the pass runs every few minutes, which is a
/// long time to watch a tick you just left do nothing. The same statement narrowed, so the two
/// cannot drift.
///
/// Binds: emojis, source_message_id.
/// No viewer: write; the same closing rule as the periodic pass, narrowed to one message so a tick
/// closes what it answers immediately. No viewer: an ask is closed by its own addressee, bound as a
/// predicate.
pub const CLOSE_ANSWERED_BY_REACTION_FOR_MESSAGE: &str = "
UPDATE ask a SET status = 'answered', closed_at = x.reacted_at, closed_by = 'reaction'
FROM ask_reaction x
WHERE a.status IN ('open', 'stale')
  AND a.addressee_kind = 'person'
  AND x.message_id = a.source_message_id
  AND x.person_id = a.addressee_person_id
  AND x.emoji = ANY($1)
  -- The acknowledgement has to come after the thing it acknowledges. Its
  -- sibling above carries the same guard: without it a tick left on a
  -- message for some earlier reason closes an ask the moment extraction
  -- creates one, so the obligation is answered before anybody has read it.
  AND x.reacted_at > a.asked_at
  AND a.source_message_id = $2
";

/// Binds: source_message_id, person_id, emoji.
/// No viewer: write; withdraws a reaction the same person left. No viewer: the actor is bound as a
/// predicate, and a reaction is not content.
pub const REMOVE_REACTION: &str = "
DELETE FROM ask_reaction
WHERE message_id = $1
  AND person_id = $2
  AND emoji = $3
";

/// Undoes a closure whose reason has gone: the ask was closed because somebody said it was done,
/// and they have taken that back. A closure that cannot be undone teaches people not to use the
/// tick.
///
/// Binds: source_message_id, emojis.
/// No viewer: write; undoes a closure whose acknowledgement has been removed. No viewer: it acts on
/// the ask whose addressee left the reaction.
pub const REOPEN_WITHOUT_REACTION: &str = "
UPDATE ask a SET status = 'open', closed_at = NULL, closed_by = NULL
WHERE a.source_message_id = $1
  AND a.closed_by = 'reaction'
  AND a.status = 'answered'
  -- Only when nothing else still acknowledges it. Somebody removing one of
  -- two ticks has not withdrawn the other, and an ask that reopened because
  -- of that would be a request nobody made.
  AND NOT EXISTS (
      SELECT 1 FROM ask_reaction x
      WHERE x.message_id = a.source_message_id
        AND x.person_id = a.addressee_person_id
        AND x.emoji = ANY($2)
        AND x.reacted_at > a.asked_at
  )
";

/// Ageing marks an ask stale and never closes one: an ask nobody answered in three weeks is exactly
/// what somebody asking "what do I need to do" wants to see.
///
/// Binds: cutoff.
/// No viewer: write; ageing, which never closes an ask.
pub const MARK_STALE: &str = "
UPDATE ask SET status = 'stale'
WHERE status = 'open' AND asked_at < CAST($1 AS timestamptz)
";

// --- reads --------------------------------------------------------------
//
// `channel_ids` is the viewer's readable set and `person_id` the viewer themselves. Neither is ever
// taken from a caller's request: asking about somebody else's obligations is not expressible.

// The rows both obligation reads are about. Its parameters are `$1` to `$9`, see [`OBLIGATIONS`].
macro_rules! obligation_predicate {
    () => {
        "FROM ask a
JOIN message m ON m.id = a.source_message_id AND m.deleted_at IS NULL
JOIN person rq ON rq.id = a.requester_person_id
LEFT JOIN person_platform_id rqp
       ON rqp.person_id = a.requester_person_id AND rqp.platform = $1
LEFT JOIN person_platform_id adp
       ON adp.person_id = a.addressee_person_id AND adp.platform = $1
LEFT JOIN ask_correction c ON c.ask_key = a.ask_key
WHERE a.channel_id = ANY($2)
  -- Corrections outrank extraction: once the addressee has spoken about an
  -- ask it stops being reported, whether they called it done or not theirs.
  AND c.ask_key IS NULL
  AND a.status = ANY($3)
  AND a.kind = ANY($4)
  AND a.confidence >= $5
  AND (
      a.addressee_person_id = $6
      OR (
          CAST($7 AS boolean)
          AND a.kind = 'commitment'
          AND a.requester_person_id = $6
      )
  )
  AND (CAST($8 AS timestamptz) IS NULL OR a.asked_at >= CAST($8 AS timestamptz))
  AND (CAST($9 AS timestamptz) IS NULL OR a.asked_at <= CAST($9 AS timestamptz))"
    };
}

/// Binds: platform, channel_ids, statuses, kinds, min_confidence, person_id, include_commitments,
/// since, until, limit.
pub const OBLIGATIONS: &str = concat!(
    "
SELECT a.id, a.ask_key, a.source_message_id, a.channel_id, a.thread_id,
       a.kind, a.text, a.confidence, a.status, a.asked_at,
       a.addressee_kind, a.addressee_group,
       rq.display_name AS requester_display,
       rqp.platform_user_id AS requester_platform_id,
       adp.platform_user_id AS addressee_platform_id,
       m.content AS source_content
",
    obligation_predicate!(),
    "
ORDER BY a.asked_at DESC
LIMIT $10
"
);

/// Counted under exactly the same predicate as it is reported under. A count that included
/// unreadable channels would disclose the existence of a private conversation as surely as quoting
/// it.
///
/// Binds: platform, channel_ids, statuses, kinds, min_confidence, person_id, include_commitments,
/// since, until.
pub const COUNT_OBLIGATIONS: &str = concat!(
    "
SELECT count(*) AS total
",
    obligation_predicate!()
);

/// Binds: ask_key, channel_ids.
pub const ASK_EXISTS: &str = "
SELECT a.addressee_person_id
FROM ask a
JOIN message m ON m.id = a.source_message_id AND m.deleted_at IS NULL
WHERE a.ask_key = $1
  AND a.channel_id = ANY($2)
";

/// The addressee check is a predicate rather than a step a caller performs, so it cannot be
/// skipped. Correcting somebody else's ask writes nothing and returns nothing.
///
/// Binds: person_id, resolution, ask_key, channel_ids.
pub const APPLY_CORRECTION: &str = "
INSERT INTO ask_correction (ask_key, by_person_id, resolution)
SELECT a.ask_key, $1, $2
FROM ask a
JOIN message m ON m.id = a.source_message_id AND m.deleted_at IS NULL
WHERE a.ask_key = $3
  AND a.channel_id = ANY($4)
  AND a.addressee_kind = 'person'
  AND a.addressee_person_id = $1
ON CONFLICT (ask_key) DO UPDATE SET
    resolution = EXCLUDED.resolution,
    by_person_id = EXCLUDED.by_person_id
RETURNING ask_key
";
