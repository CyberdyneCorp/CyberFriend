//! SQL for extracted decisions, and the one place their read predicate lives.
//!
//! The viewer's channels are bound into the statement's own WHERE clause, and the source and every
//! evidence message are required to be alive. A decision's summary may restate any message the
//! model was shown, so one deleted or unreadable evidence message is enough to withhold it.

/// An embedding that failed is written as NULL and kept NULL by a later run that also failed, but a
/// later run that succeeded fills it in.
///
/// Binds: decision_key, source_message_id, channel_id, thread_id, author_person_id,
/// evidence_message_ids, summary, topic, confidence, decided_at, embedding.
/// No viewer: write; stores an extracted decision.
pub const UPSERT_DECISION: &str = "
INSERT INTO decision (
    decision_key, source_message_id, channel_id, thread_id, author_person_id,
    evidence_message_ids, summary, topic, confidence, decided_at, embedding
) VALUES (
    $1, $2, $3, CAST($4 AS bigint),
    $5, CAST($6 AS bigint[]), $7, $8,
    $9, $10, CAST($11 AS vector)
)
ON CONFLICT (decision_key) DO UPDATE SET
    channel_id = EXCLUDED.channel_id,
    thread_id = EXCLUDED.thread_id,
    evidence_message_ids = EXCLUDED.evidence_message_ids,
    summary = EXCLUDED.summary,
    topic = EXCLUDED.topic,
    confidence = EXCLUDED.confidence,
    decided_at = EXCLUDED.decided_at,
    embedding = COALESCE(EXCLUDED.embedding, decision.embedding)
";

/// Withdraws what a re-run no longer finds. Unlike asks there is nothing to exempt: nobody can
/// correct a decision, so extraction is the only word.
///
/// Binds: source_message_id, keep.
/// No viewer: write; withdraws decisions a re-run no longer finds.
pub const PRUNE_DECISIONS: &str = "
DELETE FROM decision
WHERE source_message_id = $1
  AND decision_key <> ALL(CAST($2 AS text[]))
";

/// Binds: source_message_ids.
/// No viewer: write; withdraws decisions from messages a pass no longer sends to the model.
pub const WITHDRAW_DECISIONS: &str =
    "DELETE FROM decision WHERE source_message_id = ANY(CAST($1 AS bigint[]))";

/// A deletion reaches every decision that rests on the message, not only the ones it stated: the
/// evidence is what the summary may quote. The source is always in its own evidence, so one
/// containment test covers both, in the form the GIN index on the array can answer.
///
/// Binds: message_id.
/// No viewer: write; withdraws decisions resting on a message somebody deleted.
pub const WITHDRAW_MESSAGE_DECISIONS: &str = "
DELETE FROM decision
WHERE evidence_message_ids @> ARRAY[CAST($1 AS bigint)]
";

/// Ranked by an exact scan, not an index: decisions are few, and an approximate nearest-neighbour
/// index would be probed before the channel filter. The score is 0.7 * cosine + 0.3 * ts_rank over
/// the 'simple' tsvector (English stemming mangles Portuguese). With a topic, a row is kept only if
/// its cosine clears the floor or, for a row stored without a vector, if every meaningful word of
/// the topic occurs in it. The best `limit` are listed newest first, because a later decision may
/// replace an earlier one and the reader needs to see the order.
///
/// Binds: embedding, terms, channel_ids, min_confidence, since, until, has_topic, min_similarity,
/// limit.
pub const SEARCH_DECISIONS: &str = "
WITH scored AS (
    SELECT d.source_message_id, d.channel_id, d.summary, d.topic, d.decided_at,
           p.display_name AS author_display,
           m.content AS source_content,
           COALESCE(1 - (d.embedding <=> CAST($1 AS vector)), 0) AS similarity,
           d.embedding IS NULL AS unembedded,
           d.search_tsv @@ plainto_tsquery('simple', $2) AS lexical,
           0.7 * COALESCE(1 - (d.embedding <=> CAST($1 AS vector)), 0)
             + 0.3 * ts_rank(d.search_tsv, plainto_tsquery('simple', $2)) AS score
    FROM decision d
    JOIN message m ON m.id = d.source_message_id AND m.deleted_at IS NULL
    JOIN person p ON p.id = d.author_person_id
    WHERE d.channel_id = ANY($3)
      AND d.confidence >= $4
      AND (CAST($5 AS timestamptz) IS NULL OR d.decided_at >= CAST($5 AS timestamptz))
      AND (CAST($6 AS timestamptz) IS NULL OR d.decided_at < CAST($6 AS timestamptz))
      -- Every evidence message still exists, is alive, and is readable.
      AND NOT EXISTS (
          SELECT 1
          FROM unnest(d.evidence_message_ids) AS e(message_id)
          LEFT JOIN message em ON em.id = e.message_id
          WHERE em.id IS NULL
             OR em.deleted_at IS NOT NULL
             OR NOT em.channel_id = ANY($3)
      )
), best AS (
    SELECT * FROM scored
    WHERE NOT CAST($7 AS boolean)
       OR similarity >= $8
       OR (lexical AND unembedded)
    ORDER BY score DESC, decided_at DESC
    LIMIT $9
)
SELECT source_message_id, channel_id, summary, topic, decided_at,
       author_display, source_content
FROM best
ORDER BY decided_at DESC, source_message_id DESC
";

// --- the backfill -------------------------------------------------------

/// An operator's one-off, not a read anybody can reach from a question. It returns text so
/// `app::decisions::backfill` can match it with the candidate filter's own pattern. Scope is the
/// operator's configured channel list, for the reason
/// [`MESSAGES_PENDING_EXTRACTION`](super::sql::MESSAGES_PENDING_EXTRACTION) gives.
///
/// Binds: since, until, indexed_channel_ids, after_id, limit.
/// No viewer: operator CLI only (`just decisions-backfill`); bound to the configured indexing
/// scope, and the text is matched against DECISION_MARKERS in-process and discarded, never shown to
/// anybody.
pub const BACKFILL_SCAN: &str = "
SELECT m.id, m.content
FROM message m
WHERE m.deleted_at IS NULL
  AND m.created_at >= $1
  AND (CAST($2 AS timestamptz) IS NULL OR m.created_at < CAST($2 AS timestamptz))
  AND m.channel_id = ANY(CAST($3 AS bigint[]))
  AND m.id > $4
ORDER BY m.id
LIMIT $5
";

/// Only messages the pass has already read: one still pending is drained anyway, and counting it
/// would overstate what the backfill will cost. The deletion check is repeated because a message
/// may be deleted between the scan and this statement.
///
/// Binds: ids.
/// No viewer: write; puts marker-bearing history back in the queue.
pub const BACKFILL_RESET: &str = "
UPDATE message m
SET asks_extracted_seq = NULL
WHERE m.id = ANY(CAST($1 AS bigint[]))
  AND m.deleted_at IS NULL
  AND m.asks_extracted_seq IS NOT DISTINCT FROM m.asks_extraction_seq
";
