//! SQL for the corpus, and the one place its permission predicate is applied.
//!
//! Every content-returning statement takes the viewer's channel set and binds it into the WHERE
//! clause. The exception is the windowing, embedding and extraction maintenance, which runs for the
//! ingestion process rather than for a person and is unreachable from any read path.
//!
//! In every module of this crate a statement is a constant whose documentation says what `$1`,
//! `$2`... are (`Binds:`), and why it may run without the viewer's `channel_ids` (`No viewer:`) or
//! see deleted content (`Keeps tombstones:`). `tests/audit` finds every statement and checks this.

use cyberfriend_core::domain::identity::Viewer;

/// The viewer's readable set, as every `channel_ids` parameter is bound.
pub fn channel_ids(viewer: &Viewer) -> Vec<i64> {
    let channels = viewer.visible_channels.iter();
    channels.map(|c| c.platform_channel_id).collect()
}

/// A row count as PostgreSQL takes it.
pub fn limit(rows: usize) -> i64 {
    i64::try_from(rows).unwrap_or(i64::MAX)
}

/// Renders an embedding for a parameter that the statement casts to `vector`.
pub fn vector_literal(values: &[f32]) -> String {
    let values: Vec<_> = values.iter().map(f32::to_string).collect();
    format!("[{}]", values.join(","))
}

/// pgvector's iterative scan defaults to `off`. With a selective filter an approximate scan then
/// returns its k best rows *before* the filter is applied, so a restricted viewer silently receives
/// fewer results than they asked for, and worst for the people in the fewest channels.
///
/// No viewer: session setting; reads no table.
pub const SESSION_SETUP: &str = "SET hnsw.iterative_scan = relaxed_order";

// --- capture and deletion ----------------------------------------------

/// A message carries a foreign key to its channel, and nothing else creates that row: a channel is
/// discovered by ingesting from it, not configured in advance.
///
/// Binds: id, platform, name.
/// No viewer: write; registers the channel a message belongs to. Returns no row, and cannot be
/// viewer-scoped: it runs during ingestion, where there is no viewer, and the channel it names is
/// the one being ingested.
pub const ENSURE_CHANNEL: &str = "
INSERT INTO channel (id, platform, name, is_indexed)
VALUES ($1, $2, $3, TRUE)
ON CONFLICT (id) DO UPDATE SET
    -- Keep a name once we learn one, but never overwrite it with a blank.
    name = COALESCE(NULLIF(EXCLUDED.name, ''), channel.name)
";

/// Not from a message older than the person's erasure, nor ever for somebody who erased their data
/// and opted out: the name is part of what they deleted, and a backfill re-reading their old
/// messages must not write it back.
///
/// Binds: n, id, created_at.
/// No viewer: write; keeps a person's shown name current.
pub const UPDATE_PERSON_DISPLAY: &str = "
UPDATE person SET display_name = $1
WHERE id = $2 AND display_name IS DISTINCT FROM $1
  AND (erased_before IS NULL OR (
      erased_before <= $3
      AND NOT EXISTS (SELECT 1 FROM person_opt_out o WHERE o.person_id = person.id)
  ))
";

/// Binds: id, channel_id, author_person_id, content, created_at, edited_at, reply_to_id, thread_id.
/// No viewer: write; stores one message and returns no row.
pub const UPSERT_MESSAGE: &str = "
INSERT INTO message (
    id, channel_id, author_person_id, content, created_at, edited_at,
    reply_to_id, thread_id, search_tsv, deleted_at
) VALUES (
    $1, $2, $3, $4, $5, $6,
    $7, $8, to_tsvector('english', $4),
    -- A message is born withdrawn when the ledger already holds a tombstone
    -- for its id. Live messages are queued and written asynchronously while a
    -- deletion goes straight to the database, so the delete routinely lands
    -- first; reading the verdict here is what makes the insert correct for
    -- either arrival order rather than for the lucky one.
    (SELECT t.deleted_at FROM message_tombstone t WHERE t.message_id = $1)
)
ON CONFLICT (id) DO UPDATE SET
    content = EXCLUDED.content,
    edited_at = EXCLUDED.edited_at,
    search_tsv = EXCLUDED.search_tsv,
    -- A new content revision, which is a message the extractor has not read.
    -- Bumped here because this clause is the one place message text changes:
    -- an edit that only re-marked the message pending from the caller would
    -- be pending exactly as often as somebody remembered to mark it.
    asks_extraction_seq = message.asks_extraction_seq + 1,
    -- An edit un-deletes nothing, but a re-ingest of a live message must not
    -- resurrect a tombstone either.
    deleted_at = message.deleted_at
WHERE (message.edited_at IS DISTINCT FROM EXCLUDED.edited_at
    OR message.content IS DISTINCT FROM EXCLUDED.content)
  -- New messages and edits are written by different tasks. The original must not put back what an
  -- edit that was faster has already replaced.
  AND COALESCE(EXCLUDED.edited_at, EXCLUDED.created_at)
      >= COALESCE(message.edited_at, message.created_at)
";

/// Taken by both the capture path and the deletion path for the length of their transaction, keyed
/// on the platform message id.
///
/// The ledger below fixes arrival order; this fixes overlap. Without it a capture that has not
/// committed is invisible to a concurrent deletion's UPDATE, while that deletion is equally
/// invisible to the capture's read of the ledger, and the message commits live with its own
/// tombstone already recorded.
///
/// Binds: id.
/// No viewer: advisory lock; reads no table.
pub const LOCK_MESSAGE: &str = "SELECT pg_advisory_xact_lock(CAST($1 AS bigint))";

/// Held while a message of this person is written. A purge of the person locks the row exclusively,
/// so it waits for the message to be visible, or the message waits and then meets the opt-out.
///
/// Binds: person_id.
/// No viewer: row lock; returns no content.
pub const KEEP_PERSON: &str = "SELECT 1 FROM person WHERE id = $1 FOR KEY SHARE";

/// Waits for every message of this person that is being written.
///
/// Binds: person_id.
/// No viewer: row lock; returns no content.
pub const LOCK_PERSON: &str = "SELECT 1 FROM person WHERE id = $1 FOR UPDATE";

/// Held while windows are re-formed from messages. A purge takes the same lock exclusively: beside a
/// rebuild that has read the messages and not committed, it would miss the new windows, and the
/// purged text would stay searchable in them.
///
/// No viewer: advisory lock; reads no table.
pub const LOCK_WINDOWS_SHARED: &str = "SELECT pg_advisory_xact_lock_shared(8532478)";

/// No viewer: advisory lock; reads no table.
pub const LOCK_WINDOWS: &str = "SELECT pg_advisory_xact_lock(8532478)";

/// Binds: message_id.
/// No viewer: write; an edit replaces the mentions of the message being captured.
pub const DELETE_MENTIONS: &str = "DELETE FROM message_mention WHERE message_id = $1";

/// Conditional on the message actually existing. The opt-out trigger drops an excluded author's row
/// silently, and an unconditional insert would then violate the foreign key and abort the
/// transaction. Reconciliation applies edits before deletions, so that abort would permanently stop
/// deletion repair for the channel.
///
/// Binds: message_id, person_id.
/// No viewer: write; one mention of the message being captured.
pub const INSERT_MENTION: &str = "
INSERT INTO message_mention (message_id, person_id)
SELECT $1, $2 WHERE EXISTS
(SELECT 1 FROM message WHERE id = $1)
ON CONFLICT DO NOTHING
";

/// The deletion ledger: what was withdrawn, keyed on the platform message id alone. Deliberately
/// references no row in `message`: recording a tombstone for a message the corpus has never seen is
/// the entire point.
///
/// Binds: id, at.
/// No viewer: write; the deletion ledger.
pub const RECORD_TOMBSTONE: &str = "
INSERT INTO message_tombstone (message_id, channel_id, deleted_at)
VALUES (
    $1,
    -- Known only once the message itself has landed; NULL until then.
    (SELECT m.channel_id FROM message m WHERE m.id = $1),
    $2
)
ON CONFLICT (message_id) DO UPDATE SET
    channel_id = COALESCE(message_tombstone.channel_id, EXCLUDED.channel_id),
    -- Earliest wins: a deletion re-reported by a later reconciliation pass
    -- must not move the withdrawal forward past when it actually happened.
    deleted_at = LEAST(message_tombstone.deleted_at, EXCLUDED.deleted_at)
";

/// Binds: at, id.
/// No viewer: write; withdraws content.
pub const TOMBSTONE_MESSAGE: &str =
    "UPDATE message SET deleted_at = $1 WHERE id = $2 AND deleted_at IS NULL";

/// Binds: at, id.
/// No viewer: write; withdraws content.
pub const TOMBSTONE_WINDOWS_FOR_MESSAGE: &str = "
UPDATE conversation_window SET deleted_at = $1
WHERE id IN (SELECT window_id FROM conversation_window_message WHERE message_id = $2)
  AND deleted_at IS NULL
";

/// Binds: channel_id.
/// No viewer: write; removes a channel that left indexing scope.
pub const PURGE_CHANNEL: &str = "
WITH w AS (DELETE FROM conversation_window WHERE channel_id = $1 RETURNING id),
     -- The ledger goes with the content it describes. Nothing can be
     -- re-ingested into a de-scoped channel (capture refuses it), and if the
     -- channel returns to scope its backfill re-reads live history, which no
     -- longer contains the deleted messages -- so this cannot resurrect one.
     t AS (DELETE FROM message_tombstone WHERE channel_id = $1 RETURNING message_id),
     -- And so does the backfill cursor. It only ever moves older (LEAST), so
     -- one left behind points at the oldest message already imported: a
     -- channel returning to scope would resume from there, find nothing
     -- older, report itself complete, and never re-import the history just
     -- deleted. The dirty-window watermark on the same row describes windows
     -- this statement deletes, so nothing on the row outlives the purge.
     c AS (DELETE FROM ingest_cursor WHERE channel_id = $1 RETURNING channel_id)
DELETE FROM message WHERE channel_id = $1
";

// --- channel media ------------------------------------------------------

/// One pending row per allowlisted attachment of a stored message. Written in the capture
/// transaction and selected from the message row: a message the opt-out trigger refused, or one
/// already withdrawn, gets none.
///
/// Binds: attachment_id, kind, declared_type, filename, byte_size, source_url, duration_secs,
/// message_id.
/// No viewer: write; one pending media row for an attachment of the message being captured. Returns
/// no row.
pub const UPSERT_MEDIA: &str = "
INSERT INTO message_media (
    message_id, attachment_id, kind, declared_type, filename, byte_size,
    source_url, duration_secs
)
SELECT m.id, $1, $2, $3, $4, $5,
       $6, $7
FROM message m
WHERE m.id = $8 AND m.deleted_at IS NULL
ON CONFLICT (message_id, attachment_id) DO UPDATE SET
    -- A CDN URL expires in about a day and a newer read carries a fresher one,
    -- so keep it -- but an unedited message is rarely written again, so the
    -- worker must re-fetch the message before downloading rather than trust
    -- this. Nothing else changes, and the status never does: a re-read is not
    -- a reason to process an attachment again.
    source_url = EXCLUDED.source_url
WHERE message_media.status = 'pending'
";

/// An edit that removed an attachment removes its row. Correct only because the message being
/// written is always a full re-read of the platform's.
///
/// Binds: message_id, attachment_ids.
/// No viewer: write; removes the rows of attachments an edit took off the message being captured.
pub const DROP_UNATTACHED_MEDIA: &str = "
DELETE FROM message_media
WHERE message_id = $1
  AND attachment_id <> ALL(CAST($2 AS bigint[]))
";

/// Part of the tombstone's transaction: whatever was derived from a deleted voice note or image is
/// gone when the deletion is, not at retention.
///
/// Binds: id.
/// No viewer: write; withdraws content.
pub const WITHDRAW_MEDIA_FOR_MESSAGE: &str = "
UPDATE message_media SET status = 'withdrawn', text = NULL, source_url = ''
WHERE message_id = $1 AND status <> 'withdrawn'
";

// --- windowing and embedding maintenance --------------------------------
//
// These run for the ingestion process, which acts for nobody: rebuilding a window over only the
// channels some person may read would leave the rest of the corpus permanently unwindowed. Every one
// still excludes tombstones, because withdrawn content must not re-enter a window or a vector.

/// Binds: platform, limit.
/// No viewer: ingest-only; message text for the windowing worker, which acts for nobody.
/// Unreachable from any request-scoped surface.
pub const MESSAGES_WITHOUT_WINDOW: &str = r#"
SELECT m.id, m.channel_id, m.content, m.created_at, m.edited_at,
       m.reply_to_id, m.thread_id,
       -- The corpus stores the canonical person; windowing renders the
       -- platform account, so it is resolved here. A person may carry more
       -- than one account on a platform, so this is a scalar subquery and
       -- not a join: a join would emit the message once per alias.
       COALESCE((
           SELECT p.platform_user_id FROM person_platform_id p
           WHERE p.person_id = m.author_person_id AND p.platform = $1
           ORDER BY p.platform_user_id LIMIT 1
       ), m.author_person_id) AS platform_user_id,
       -- The name a reader recognises. Windowing renders it into the window
       -- text, which is what gets embedded and what a citation excerpt
       -- shows, so a rebuild that could not resolve it would silently put
       -- account ids back into both.
       (SELECT pe.display_name FROM person pe WHERE pe.id = m.author_person_id)
           AS author_display
FROM message m
WHERE m.deleted_at IS NULL
  -- Not "has no membership row" but "is in no *live* window". Tombstoning a
  -- message withdraws the whole window containing it, and its surviving
  -- neighbours must come back through here to be re-formed -- otherwise one
  -- deletion silently takes its whole conversation out of retrieval.
  AND NOT EXISTS (
      SELECT 1 FROM conversation_window_message wm
      JOIN conversation_window w ON w.id = wm.window_id
      WHERE wm.message_id = m.id AND w.deleted_at IS NULL
  )
ORDER BY m.created_at, m.id
LIMIT $2
"#;

/// Read before [`DELETE_WINDOWS_FOR_MESSAGES`], so a rebuild that changes nothing keeps its
/// vectors: re-embedding text that did not change is the dominant cost here.
///
/// Binds: channel_id, message_ids.
/// No viewer: ingest-only; window text keyed to its vector so a rebuild that changes nothing keeps
/// it. Unreachable from any request-scoped surface.
pub const SUPERSEDED_EMBEDDINGS: &str = "
SELECT w.text, CAST(w.embedding AS text) AS embedding
FROM conversation_window w
WHERE w.channel_id = $1
  AND w.embedding IS NOT NULL
  AND EXISTS (
      SELECT 1 FROM conversation_window_message wm
      WHERE wm.window_id = w.id AND wm.message_id = ANY($2)
  )
";

/// Scoped to the windows covering the messages being rebuilt, never to the whole channel: the
/// caller re-windows a batch at a time, so clearing the channel would put every message outside the
/// batch back on the pending list, in a loop that re-embeds the channel forever.
///
/// Binds: channel_id, message_ids.
/// No viewer: write; supersedes windows during a rebuild.
pub const DELETE_WINDOWS_FOR_MESSAGES: &str = "
DELETE FROM conversation_window w
WHERE w.channel_id = $1
  AND EXISTS (
      SELECT 1 FROM conversation_window_message wm
      WHERE wm.window_id = w.id AND wm.message_id = ANY($2)
  )
";

/// Binds: channel_id, text, starts_at, ends_at, thread_id, embedding.
/// No viewer: write; returns the new window's id only.
pub const INSERT_WINDOW: &str = "
INSERT INTO conversation_window (
    channel_id, text, starts_at, ends_at, thread_id, embedding, search_tsv
) VALUES (
    $1, $2, $3, $4, CAST($5 AS bigint),
    CAST($6 AS vector), to_tsvector('english', $2)
)
RETURNING id
";

/// WITH ORDINALITY carries the window's message order, so membership costs one statement per window
/// rather than one per message.
///
/// Binds: window_id, message_ids.
/// No viewer: write; membership rows.
pub const INSERT_WINDOW_MESSAGES: &str = "
INSERT INTO conversation_window_message (window_id, message_id, position)
SELECT $1, m.id, m.ord - 1
FROM unnest(CAST($2 AS bigint[])) WITH ORDINALITY AS m(id, ord)
ON CONFLICT (window_id, message_id) DO NOTHING
";

/// Newest first: recent conversation is what people ask about, so a backlog that is still draining
/// should make the newest windows searchable first.
///
/// Binds: limit.
/// No viewer: ingest-only; window text for the embedding worker. Unreachable from any
/// request-scoped surface.
pub const WINDOWS_MISSING_EMBEDDINGS: &str = "
SELECT w.id, w.channel_id, w.text, w.starts_at, w.ends_at, w.thread_id,
       ARRAY(
           SELECT wm.message_id FROM conversation_window_message wm
           WHERE wm.window_id = w.id ORDER BY wm.position
       ) AS message_ids
FROM conversation_window w
WHERE w.deleted_at IS NULL AND w.embedding IS NULL
ORDER BY w.starts_at DESC, w.id DESC
LIMIT $1
";

/// Binds: embedding, window_id.
/// No viewer: write; stores a vector.
pub const STORE_EMBEDDING: &str = "
UPDATE conversation_window SET embedding = CAST($1 AS vector)
WHERE id = $2 AND deleted_at IS NULL
";

/// Binds: display_name, person_id.
/// No viewer: write; person metadata.
pub const SET_DISPLAY_NAME: &str = "
UPDATE person SET display_name = $1
WHERE id = $2 AND display_name IS DISTINCT FROM $1
";

/// People still called by their account id: everyone whose messages were captured before names were
/// written on ingest. A backfilled message is never captured again, so without a repair they stay
/// unnamed for good and "o que o João disse" can never find João.
///
/// Binds: platform, cap.
/// No viewer: ingest maintenance; returns account ids only, never content, to be named from
/// Discord.
pub const UNNAMED_PEOPLE: &str = "
SELECT a.platform_user_id
FROM person p
JOIN person_platform_id a ON a.person_id = p.id AND a.platform = $1
WHERE p.display_name = a.platform_user_id::text
ORDER BY p.id
LIMIT $2
";

// --- cursors and reconciliation -----------------------------------------

/// Binds: channel_id.
/// No viewer: scheduling metadata; a message id.
pub const GET_CURSOR: &str = "SELECT oldest_message_id FROM ingest_cursor WHERE channel_id = $1";

/// Binds: channel_id, oldest_message_id.
/// No viewer: write; the backfill cursor.
pub const SET_CURSOR: &str = "
INSERT INTO ingest_cursor (channel_id, oldest_message_id)
VALUES ($1, $2) ON CONFLICT (channel_id) DO UPDATE SET
oldest_message_id = LEAST(ingest_cursor.oldest_message_id, $2),
updated_at = now()
";

/// What the corpus holds, as revisions rather than as content. Reconciliation compares this against
/// a re-read of live history: a changed revision is the only evidence of an edit we missed, and
/// absence the only evidence of a deletion, because a gateway event fired while the process was
/// down is never replayed.
///
/// Either the messages of the channel itself or those of its threads. Its history does not contain
/// the threads: compared with it, every message in one would look deleted.
///
/// Binds: channel_id, since, in_threads.
/// No viewer: ingest-only; message ids and revision timestamps for reconciliation, no message text.
pub const STORED_REVISIONS: &str = "
SELECT m.id, COALESCE(m.edited_at, m.created_at) AS revision, m.thread_id
FROM message m
WHERE m.channel_id = $1
  AND (m.thread_id IS NOT NULL) = $3
  -- Tombstoned messages are already withdrawn. Reporting them would make
  -- every pass rediscover the same deletion and re-apply it forever.
  AND m.deleted_at IS NULL
  AND m.created_at >= CAST($2 AS timestamptz)
";

// --- retrieval ----------------------------------------------------------
//
// `channel_ids` is the viewer's readable set. It is bound into the same statement as the ranking so
// the index scan is constrained rather than its output filtered.

/// Binds: q, channel_ids, since, until, limit.
pub const LEXICAL_SEARCH: &str = "
SELECT w.id, w.channel_id, w.text, w.starts_at, w.ends_at,
       ts_rank_cd(w.search_tsv, plainto_tsquery('english', $1)) AS score
FROM conversation_window w
WHERE w.deleted_at IS NULL
  AND w.channel_id = ANY($2)
  AND w.search_tsv @@ plainto_tsquery('english', $1)
  AND (CAST($3 AS timestamptz) IS NULL OR w.ends_at >= CAST($3 AS timestamptz))
  AND (CAST($4 AS timestamptz) IS NULL OR w.starts_at <= CAST($4 AS timestamptz))
ORDER BY score DESC
LIMIT $5
";

/// Binds: embedding, channel_ids, since, until, limit.
pub const VECTOR_SEARCH: &str = "
SELECT w.id, w.channel_id, w.text, w.starts_at, w.ends_at,
       1 - (w.embedding <=> CAST($1 AS vector)) AS score
FROM conversation_window w
WHERE w.deleted_at IS NULL
  AND w.embedding IS NOT NULL
  AND w.channel_id = ANY($2)
  AND (CAST($3 AS timestamptz) IS NULL OR w.ends_at >= CAST($3 AS timestamptz))
  AND (CAST($4 AS timestamptz) IS NULL OR w.starts_at <= CAST($4 AS timestamptz))
ORDER BY w.embedding <=> CAST($1 AS vector)
LIMIT $5
";

/// Binds: window_ids.
/// No viewer: ids only; maps windows a viewer-scoped search already returned to their message ids.
pub const WINDOW_MESSAGE_IDS: &str = "
SELECT window_id, message_id FROM conversation_window_message
WHERE window_id = ANY($1) ORDER BY window_id, position
";

/// Binds: message_id, channel_ids, platform, limit.
pub const THREAD_CONTEXT: &str = "
WITH anchor AS (
    SELECT id, channel_id, thread_id, created_at
    FROM message
    WHERE id = $1 AND deleted_at IS NULL
      AND channel_id = ANY($2)
)
SELECT m.id, m.channel_id, m.content, m.created_at,
       m.edited_at, m.reply_to_id, m.thread_id,
       -- The platform account, not the internal person row id: callers hand
       -- this out as a Discord user id. Scalar subquery for the same reason
       -- as MESSAGES_WITHOUT_WINDOW (a person may carry several accounts).
       COALESCE((
           SELECT p.platform_user_id FROM person_platform_id p
           WHERE p.person_id = m.author_person_id AND p.platform = $3
           ORDER BY p.platform_user_id LIMIT 1
       ), m.author_person_id) AS platform_user_id
FROM message m, anchor a
WHERE m.deleted_at IS NULL
  AND m.channel_id = a.channel_id
  AND m.channel_id = ANY($2)
  AND (a.thread_id IS NULL OR m.thread_id = a.thread_id)
  AND m.created_at BETWEEN a.created_at - INTERVAL '1 hour'
                       AND a.created_at + INTERVAL '1 hour'
ORDER BY m.created_at
LIMIT $4
";

/// Binds: channel_ids.
/// Keeps tombstones: channels are not tombstoned; they carry is_indexed.
pub const LIST_CHANNELS: &str = "
SELECT id FROM channel
WHERE is_indexed = TRUE AND id = ANY($1)
ORDER BY name
";

/// What one person said: their own messages, not the windows around them.
///
/// The viewer's channels, tombstones, the author and the span are all in the WHERE, so the person
/// filter can only narrow what the viewer may read. The topic is ranked over every one of those
/// rows by exact cosine against each message's window, with the message's own lexical rank breaking
/// ties and recency after that; only then are the best `candidates` kept. Ranking before the cut is
/// what lets a prolific person's old on-topic message beat two hundred newer off-topic ones. A NULL
/// `embedding` (no topic) leaves every score NULL and the order chronological. A message not yet
/// windowed has no window to cite and is left out until ingest windows it.
///
/// Binds: embedding, channel_ids, platform, author_ids, since, until, q, candidates.
pub const AUTHOR_SEARCH: &str = "
SELECT m.id AS message_id, m.channel_id, m.content, m.created_at,
       pe.display_name AS author_display,
       w.id AS window_id, w.starts_at, w.ends_at,
       1 - (w.embedding <=> CAST($1 AS vector)) AS score
FROM message m
JOIN person pe ON pe.id = m.author_person_id
JOIN conversation_window_message cwm ON cwm.message_id = m.id
JOIN conversation_window w ON w.id = cwm.window_id
WHERE m.deleted_at IS NULL
  AND w.deleted_at IS NULL
  AND m.channel_id = ANY($2)
  AND w.channel_id = ANY($2)
  AND m.author_person_id IN (
      SELECT a.person_id FROM person_platform_id a
      WHERE a.platform = $3 AND a.platform_user_id = ANY($4)
  )
  AND (CAST($5 AS timestamptz) IS NULL OR m.created_at >= CAST($5 AS timestamptz))
  AND (CAST($6 AS timestamptz) IS NULL OR m.created_at < CAST($6 AS timestamptz))
ORDER BY score DESC NULLS LAST,
         ts_rank_cd(m.search_tsv, plainto_tsquery('english', $7)) DESC,
         m.created_at DESC
LIMIT $8
";

/// Who a typed name may be, among people the viewer can see speak. A person is a candidate only
/// with a live message in the viewer's channels, so the list never names somebody known only from a
/// channel the viewer may not read. The LIKE on the folded first word is a cheap narrowing; which
/// of these the name actually means is decided in `app::people`.
///
/// Binds: platform, accented, plain, pattern, channel_ids, cap.
pub const PEOPLE_VISIBLE: &str = "
SELECT p.display_name,
       (SELECT min(a.platform_user_id) FROM person_platform_id a
        WHERE a.person_id = p.id AND a.platform = $1) AS platform_user_id
FROM person p
WHERE translate(lower(p.display_name), $2, $3) LIKE $4
  AND EXISTS (
      SELECT 1 FROM message m
      WHERE m.author_person_id = p.id
        AND m.deleted_at IS NULL
        AND m.channel_id = ANY($5)
  )
ORDER BY p.display_name
LIMIT $6
";

// --- window rebuild scheduling ------------------------------------------

/// A channel is marked dirty from the moment its content changed; the rebuild re-forms every window
/// from there. Keyed on the EARLIEST pending change, so a later edit cannot move the watermark
/// forward past work not yet done.
///
/// Binds: channel_id, at.
/// No viewer: write; rebuild watermark.
pub const MARK_WINDOWS_DIRTY: &str = "
INSERT INTO ingest_cursor (channel_id, windows_dirty_from, windows_dirty_seq)
VALUES ($1, CAST($2 AS timestamptz), 1)
ON CONFLICT (channel_id) DO UPDATE SET
    windows_dirty_from = LEAST(
        COALESCE(ingest_cursor.windows_dirty_from, CAST($2 AS timestamptz)),
        CAST($2 AS timestamptz)
    ),
    -- Bumped on every mark. The clear is conditional on it, so a change that
    -- arrives mid-rebuild is not swallowed by the clear that follows: the
    -- watermark itself does not move, because marks fold in with LEAST.
    windows_dirty_seq = ingest_cursor.windows_dirty_seq + 1,
    updated_at = now()
";

/// The same watermark, derived from the message rather than passed in. Tombstoning the window that
/// held a deleted message withdraws its surviving neighbours too, so the channel has to be
/// re-formed. Derived here because not every caller knows the channel: reconciliation discovers a
/// deletion by absence from history and holds only an id.
///
/// Binds: id.
/// No viewer: write; rebuild watermark.
pub const MARK_DIRTY_FOR_MESSAGE: &str = "
INSERT INTO ingest_cursor (channel_id, windows_dirty_from, windows_dirty_seq)
SELECT m.channel_id, m.created_at, 1 FROM message m WHERE m.id = $1
ON CONFLICT (channel_id) DO UPDATE SET
    windows_dirty_from = LEAST(
        COALESCE(ingest_cursor.windows_dirty_from, EXCLUDED.windows_dirty_from),
        EXCLUDED.windows_dirty_from
    ),
    -- As above. A rebuild that has read the message and not committed cannot be seen by the deletion,
    -- so its window must be re-formed once more.
    windows_dirty_seq = ingest_cursor.windows_dirty_seq + 1,
    updated_at = now()
";

/// Binds: limit.
/// No viewer: scheduling metadata; a channel id and a watermark.
pub const DIRTY_CHANNELS: &str = "
SELECT channel_id, windows_dirty_from, windows_dirty_seq
FROM ingest_cursor
WHERE windows_dirty_from IS NOT NULL
ORDER BY windows_dirty_from
LIMIT $1
";

/// Binds: channel_id, seq.
/// No viewer: write; rebuild watermark.
pub const CLEAR_WINDOWS_DIRTY: &str = "
UPDATE ingest_cursor SET windows_dirty_from = NULL, updated_at = now()
WHERE channel_id = $1
  AND windows_dirty_from IS NOT NULL
  -- Only when nothing was marked since the rebuild read this row. Otherwise
  -- a change racing the rebuild is cleared without ever being applied.
  AND windows_dirty_seq = $2
";

/// Binds: platform, channel_id, since, limit.
/// No viewer: ingest-only; message text for the channel rebuild, which acts for nobody. Unreachable
/// from any request-scoped surface.
pub const MESSAGES_FOR_REWINDOW: &str = "
SELECT m.id, m.channel_id, m.content, m.created_at, m.edited_at,
       m.reply_to_id, m.thread_id,
       COALESCE((
           SELECT p.platform_user_id FROM person_platform_id p
           WHERE p.person_id = m.author_person_id AND p.platform = $1
           ORDER BY p.platform_user_id LIMIT 1
       ), m.author_person_id) AS platform_user_id,
       -- The name a reader recognises. Windowing renders it into the window
       -- text, which is what gets embedded and what a citation excerpt
       -- shows, so a rebuild that could not resolve it would silently put
       -- account ids back into both.
       (SELECT pe.display_name FROM person pe WHERE pe.id = m.author_person_id)
           AS author_display
FROM message m
WHERE m.deleted_at IS NULL
  AND m.channel_id = $2
  AND m.created_at >= CAST($3 AS timestamptz)
ORDER BY m.created_at, m.id
LIMIT $4
";

/// Binds: channel_id, since.
/// No viewer: write; supersedes windows during a rebuild.
pub const DELETE_WINDOWS_FROM: &str = "
DELETE FROM conversation_window
WHERE channel_id = $1 AND ends_at >= CAST($2 AS timestamptz)
";

/// Closes the delete-during-rebuild race. A deletion landing between reading a channel's messages
/// and writing its windows tombstones nothing, because no window contains the message yet, and the
/// rebuild then inserts a LIVE window carrying the retracted text. Re-applying tombstones in the
/// transaction of the insert means such a window can never be observed live.
///
/// Binds: channel_id.
/// No viewer: write; withdraws content.
pub const TOMBSTONE_WINDOWS_WITH_DEAD_MESSAGES: &str = "
UPDATE conversation_window SET deleted_at = now()
WHERE deleted_at IS NULL
  AND channel_id = $1
  AND id IN (
      SELECT wm.window_id FROM conversation_window_message wm
      JOIN message m ON m.id = wm.message_id
      WHERE m.deleted_at IS NOT NULL
  )
";

/// Binds: channel_id, since.
/// No viewer: ingest-only; window text keyed to its vector, as SUPERSEDED_EMBEDDINGS.
pub const EMBEDDINGS_FROM: &str = "
SELECT text, embedding::text AS embedding
FROM conversation_window
WHERE channel_id = $1
  AND ends_at >= CAST($2 AS timestamptz)
  AND embedding IS NOT NULL
";

// --- ask extraction scheduling ------------------------------------------
//
// Extraction is billed per message, so the unit of work is a message and not a channel: backfill
// walks history newest first, and a per-channel watermark would pay again for everything newer.
//
// `asks_extraction_seq` counts content revisions and is bumped by the upsert; `asks_extracted_seq`
// is the revision that was read. Pending is the two differing, so recording a generation the
// message has since moved past leaves it pending rather than clearing work never done.

/// Binds: platform, indexed_channel_ids, limit.
/// No viewer: write-side read with no viewer; extraction runs in the ingest process, where there is
/// no requester. Bounded by the operator's indexed scope via :indexed_channel_ids -- deliberately
/// not :channel_ids, which in every other statement means what one viewer may read.
pub const MESSAGES_PENDING_EXTRACTION: &str = r#"
SELECT m.id, m.channel_id, m.content, m.created_at, m.edited_at,
       m.reply_to_id, m.thread_id, m.asks_extraction_seq,
       COALESCE((
           SELECT p.platform_user_id FROM person_platform_id p
           WHERE p.person_id = m.author_person_id AND p.platform = $1
           ORDER BY p.platform_user_id LIMIT 1
       ), m.author_person_id) AS platform_user_id,
       -- The name the directory learns people by, so a backfilled ask that
       -- names somebody in prose can still resolve to them.
       (SELECT pe.display_name FROM person pe WHERE pe.id = m.author_person_id)
           AS author_display,
       -- Mentions decide both whether a message is worth a model call at all
       -- and who the ask fell to. The live path is handed them by the
       -- gateway; a message read back out of the corpus has to bring its own,
       -- or every backfilled "@bob can you..." arrives looking like chatter.
       COALESCE((
           SELECT array_agg(DISTINCT pp.platform_user_id)
           FROM message_mention mm
           JOIN person_platform_id pp
             ON pp.person_id = mm.person_id AND pp.platform = $1
           WHERE mm.message_id = m.id
       ), ARRAY[]::bigint[]) AS mention_ids
FROM message m
JOIN channel c ON c.id = m.channel_id
WHERE m.deleted_at IS NULL
  AND m.asks_extracted_seq IS DISTINCT FROM m.asks_extraction_seq
  -- Indexing scope, bound from the operator's configuration rather than read
  -- from `channel.is_indexed`. That column is written TRUE when a channel is
  -- first seen and never written again by anything, so a predicate on it
  -- excludes nothing: a channel removed from scope would go on being read and
  -- paid for. Binding the ids is also how every viewer-scoped read works.
  AND m.channel_id = ANY($2)
  -- Young messages belong to the live pass. One captured seconds ago is
  -- probably still buffered in the extraction worker's window and about to be
  -- extracted from there, so reading it here as well buys the same model call
  -- twice. Anything the live pass drops or fails on arrives here a few minutes
  -- later, and history is older than this by many orders of magnitude.
  AND m.created_at < now() - INTERVAL '5 minutes'
-- Newest first: the obligations somebody still cares about are the recent
-- ones, and history imports newest-first too, so the backlog drains in the
-- order it becomes answerable.
ORDER BY m.created_at DESC
LIMIT $3
"#;

/// The conversation the live pass would have shown the model beside each message: the `limit` live
/// messages before it in its channel, and its reply parent. The backlog pass needs it because it
/// reads only what is pending, and after an edit that is the edited message alone. Same channel
/// only, for both, which also keeps the read inside the scope the pending messages came from.
///
/// Binds: ids, limit, platform.
/// No viewer: ingest-only; the messages around ones the extraction pass already read, in the same
/// channel, so the model sees the conversation the live pass would have shown it. Acts for nobody,
/// and unreachable from any request-scoped surface.
pub const EXTRACTION_CONTEXT: &str = "
WITH target AS (
    SELECT m.id, m.channel_id, m.created_at, m.reply_to_id
    FROM message m
    WHERE m.id = ANY(CAST($1 AS bigint[]))
),
shown AS (
    SELECT t.id AS context_for, 'preceding' AS role, p.id AS message_id
    FROM target t
    CROSS JOIN LATERAL (
        SELECT b.id FROM message b
        WHERE b.channel_id = t.channel_id
          AND b.deleted_at IS NULL
          AND (b.created_at, b.id) < (t.created_at, t.id)
        ORDER BY b.created_at DESC, b.id DESC
        LIMIT $2
    ) p
    UNION ALL
    SELECT t.id, 'parent', p.id
    FROM target t
    JOIN message p ON p.id = t.reply_to_id AND p.channel_id = t.channel_id
    WHERE p.deleted_at IS NULL
)
SELECT s.context_for, s.role,
       m.id, m.channel_id, m.content, m.created_at, m.edited_at,
       m.reply_to_id, m.thread_id,
       COALESCE((
           SELECT pp.platform_user_id FROM person_platform_id pp
           WHERE pp.person_id = m.author_person_id AND pp.platform = $3
           ORDER BY pp.platform_user_id LIMIT 1
       ), m.author_person_id) AS platform_user_id,
       (SELECT pe.display_name FROM person pe WHERE pe.id = m.author_person_id)
           AS author_display
FROM shown s
JOIN message m ON m.id = s.message_id
";

/// Binds: ids, generations.
/// No viewer: write; the ask-extraction watermark.
pub const RECORD_EXTRACTION: &str = "
UPDATE message m
-- COALESCE because the live path has no generation to give: capture hands it
-- a message rather than reading a row, so it records whatever revision is
-- current. That is no weaker than the behaviour it replaces -- a live message
-- was extracted exactly once and never revisited -- and it is what keeps the
-- backlog pass from paying a second time for everything the stream delivered.
SET asks_extracted_seq = COALESCE(b.seq, m.asks_extraction_seq)
FROM unnest(CAST($1 AS bigint[]), CAST($2 AS bigint[])) AS b(id, seq)
WHERE m.id = b.id
";

/// Capped on purpose. "1000+" answers "is the backlog draining" as well as an exact count does, and
/// the exact count is a scan of every pending row.
///
/// Binds: indexed_channel_ids, cap.
/// No viewer: write-side read with no viewer; extraction runs in the ingest process, where there is
/// no requester. Bounded by the operator's indexed scope via :indexed_channel_ids -- deliberately
/// not :channel_ids, which in every other statement means what one viewer may read.
pub const PENDING_EXTRACTION_COUNT: &str = "
SELECT count(*) FROM (
    SELECT 1 FROM message m
    JOIN channel c ON c.id = m.channel_id
    WHERE m.deleted_at IS NULL
      AND m.asks_extracted_seq IS DISTINCT FROM m.asks_extraction_seq
      -- The same predicates the pass itself reads on, or the figure reports a
      -- backlog that is never going to drain because nothing will read it.
      -- Scope comes from the operator's configuration: `channel.is_indexed`
      -- is set TRUE once and never unset, so reading it excludes nothing.
      AND m.channel_id = ANY($1)
      AND m.created_at < now() - INTERVAL '5 minutes'
    LIMIT $2
) pending
";
