//! SQL for the document corpus, and where its permission predicate lives.
//!
//! A document can enter through several channels, so its visibility is a *set* of channels. A join
//! table would put the permission predicate on the other side of a join from the ranking, where
//! pgvector cannot constrain its scan with it: an approximate index would return its k best rows
//! and the join would then remove some, worst for the people in the fewest channels.
//!
//! So the entry channels are denormalised onto the chunk row as `channel_ids`, and the predicate is
//! a same-table array overlap bound into the statement of the ranking. [`REFRESH_CHUNK_CHANNELS`]
//! is the one statement that maintains the array from the live entries.

/// Binds: identity_key, content_hash, origin, media_type, title, byte_size, external_uri,
/// source_revision, metadata, fetched_at.
/// No viewer: write; returns the document id only.
pub const UPSERT_DOCUMENT: &str = "
INSERT INTO document (
    identity_key, content_hash, origin, media_type, title, byte_size,
    external_uri, source_revision, metadata, fetched_at
) VALUES (
    $1, $2, $3, $4, $5, $6,
    CAST($7 AS text), CAST($8 AS text),
    CAST($9 AS jsonb), $10
)
ON CONFLICT (identity_key) DO UPDATE SET
    content_hash = EXCLUDED.content_hash,
    title = EXCLUDED.title,
    byte_size = EXCLUDED.byte_size,
    source_revision = EXCLUDED.source_revision,
    metadata = EXCLUDED.metadata,
    fetched_at = EXCLUDED.fetched_at
    -- deleted_at is deliberately absent: re-ingesting a document we withdrew
    -- must not resurrect it, exactly as for a tombstoned message.
RETURNING id
";

/// Binds: identity_key.
/// No viewer: a hash; lets an unchanged document skip parsing.
pub const DOCUMENT_CONTENT_HASH: &str =
    "SELECT content_hash FROM document WHERE identity_key = $1 AND deleted_at IS NULL";

/// Binds: document_id, channel_id, message_id, uploader_person_id, attachment_id, source_url,
/// entered_at.
/// No viewer: write; records one act of sharing.
pub const RECORD_ENTRY: &str = "
INSERT INTO document_entry (
    document_id, channel_id, message_id, uploader_person_id, attachment_id,
    source_url, entered_at
) VALUES (
    $1, $2, $3, CAST($4 AS bigint),
    CAST($5 AS bigint), $6, $7
)
ON CONFLICT (document_id, message_id, source_url) DO UPDATE SET
    -- deleted_at is deliberately NOT reset. The conflict key includes
    -- message_id, so this is the SAME share being re-recorded, not a new
    -- one -- re-capture after a backfill or reconciliation pass would
    -- otherwise un-withdraw a document whose message was deleted, putting
    -- retracted content back into search. A genuinely fresh share arrives
    -- with a different message_id and inserts its own live row.
    deleted_at = document_entry.deleted_at,
    entered_at = EXCLUDED.entered_at
";

/// The single writer of the denormalised permission column. Everything that changes which channels
/// a document entered through calls this afterwards.
///
/// Binds: document_id.
/// No viewer: write; the permission column itself.
pub const REFRESH_CHUNK_CHANNELS: &str = "
UPDATE document_chunk SET channel_ids = COALESCE((
    SELECT array_agg(DISTINCT e.channel_id)
    FROM document_entry e
    WHERE e.document_id = $1 AND e.deleted_at IS NULL
), ARRAY[]::bigint[])
WHERE document_id = $1
";

/// Binds: document_id.
/// No viewer: write; discards a document's previous chunks.
pub const DELETE_CHUNKS: &str = "DELETE FROM document_chunk WHERE document_id = $1";

/// Binds: document_id, ordinal, text, location, heading.
/// No viewer: write; stores one chunk.
pub const INSERT_CHUNK: &str = "
INSERT INTO document_chunk (
    document_id, ordinal, text, location, heading, channel_ids, search_tsv
) VALUES (
    $1, $2, $3, $4, CAST($5 AS text),
    ARRAY[]::bigint[], to_tsvector('english', $3)
)
";

/// Binds: at, document_id.
/// No viewer: write; withdraws content.
pub const TOMBSTONE_DOCUMENT: &str =
    "UPDATE document SET deleted_at = $1 WHERE id = $2 AND deleted_at IS NULL";

/// Tombstoning the document tombstones its chunks in the same breath: the read path filters on the
/// chunk row, so leaving the chunks live would keep returning withdrawn content.
///
/// Binds: at, document_id.
/// No viewer: write; withdraws content.
pub const TOMBSTONE_DOCUMENT_CHUNKS: &str = "
UPDATE document_chunk SET deleted_at = $1
WHERE document_id = $2 AND deleted_at IS NULL
";

/// Binds: at, message_id.
/// No viewer: write; returns document ids only.
pub const TOMBSTONE_ENTRIES_FOR_MESSAGE: &str = "
UPDATE document_entry SET deleted_at = $1
WHERE message_id = $2 AND deleted_at IS NULL
RETURNING document_id
";

/// Binds: channel_id.
/// No viewer: write; returns document ids only.
pub const PURGE_CHANNEL_ENTRIES: &str =
    "DELETE FROM document_entry WHERE channel_id = $1 RETURNING document_id";

/// Binds: person_id.
/// No viewer: write; opt-out, returns document ids only.
pub const PURGE_PERSON_ENTRIES: &str =
    "DELETE FROM document_entry WHERE uploader_person_id = $1 RETURNING document_id";

/// Binds: cutoff.
/// No viewer: write; retention, returns document ids only.
pub const PURGE_ENTRIES_BEFORE: &str =
    "DELETE FROM document_entry WHERE entered_at < $1 RETURNING document_id";

/// A document nobody shares any more is not retained for its own sake.
///
/// No viewer: write; removes unshared documents.
pub const DELETE_ORPHANED_DOCUMENTS: &str = "
DELETE FROM document d
WHERE NOT EXISTS (SELECT 1 FROM document_entry e WHERE e.document_id = d.id)
";

/// Binds: target, outcome, channel_id, message_id, document_hash, attempts, at.
/// No viewer: write; the fetch audit trail.
pub const RECORD_FETCH: &str = "
INSERT INTO document_fetch (
    target, outcome, channel_id, message_id, document_hash, attempts, fetched_at
) VALUES (
    $1, $2, $3, $4, CAST($5 AS text),
    $6, $7
)
";

/// Only failures count towards the retry bound; a target that succeeded once is not held against
/// itself when its content changes later.
///
/// Binds: target.
/// No viewer: a count; bounds retries.
pub const FETCH_ATTEMPTS: &str = "
SELECT COALESCE(MAX(attempts), 0) FROM document_fetch
WHERE target = $1 AND outcome <> 'fetched'
";

/// Binds: limit.
/// No viewer: ingest-only; chunk text for the embedding worker. Unreachable from any request-scoped
/// surface.
pub const CHUNKS_MISSING_EMBEDDINGS: &str = "
SELECT id, text FROM document_chunk
WHERE embedding IS NULL AND deleted_at IS NULL
ORDER BY id
LIMIT $1
";

/// Binds: embedding, id.
/// No viewer: write; stores a vector.
pub const STORE_CHUNK_EMBEDDING: &str =
    "UPDATE document_chunk SET embedding = CAST($1 AS vector) WHERE id = $2";

/// Binds: limit.
/// No viewer: ingest-only; document metadata for the reconciliation worker, no chunk text.
pub const EXTERNAL_DOCUMENTS_DUE: &str = "
SELECT id, identity_key, content_hash, origin, media_type, title, byte_size,
       external_uri, source_revision, fetched_at
FROM document
WHERE deleted_at IS NULL AND external_uri IS NOT NULL
ORDER BY fetched_at NULLS FIRST
LIMIT $1
";

/// Documents and conversation counted apart, because one upload can produce more chunks than a
/// month of the same channel's talk and a combined number hides which of the two is spending the
/// money.
///
/// No viewer: aggregate counts and character totals, no content.
pub const EMBEDDING_COST: &str = "
SELECT
    (SELECT COUNT(*) FROM document WHERE deleted_at IS NULL) AS documents,
    (SELECT COUNT(*) FROM document_chunk WHERE deleted_at IS NULL) AS chunks,
    (SELECT COALESCE(SUM(length(text)), 0) FROM document_chunk
      WHERE deleted_at IS NULL) AS document_chars,
    (SELECT COUNT(*) FROM conversation_window WHERE deleted_at IS NULL) AS windows,
    (SELECT COALESCE(SUM(length(text)), 0) FROM conversation_window
      WHERE deleted_at IS NULL) AS window_chars
";

// --- retrieval ----------------------------------------------------------
//
// `channel_ids && $2` is "entered through any channel this viewer may read", which is exactly the
// visibility rule: each share is an independent disclosure.

// Picks the entry a citation should point at. It re-applies the channel check (`$2`), which is
// redundant with the overlap predicate and meant to be: it catches a stale denormalised array
// rather than trusting it.
macro_rules! entry_join {
    () => {
        "LEFT JOIN LATERAL (
    SELECT e.channel_id, e.message_id, e.source_url
    FROM document_entry e
    WHERE e.document_id = c.document_id
      AND e.deleted_at IS NULL
      AND e.channel_id = ANY($2)
    ORDER BY e.entered_at
    LIMIT 1
) entry ON TRUE"
    };
}

/// Binds: q, channel_ids, limit.
pub const LEXICAL_DOCUMENT_SEARCH: &str = concat!(
    "
SELECT c.id, c.document_id, c.text, c.location, c.heading, d.title,
       entry.channel_id, entry.message_id, entry.source_url,
       ts_rank_cd(c.search_tsv, plainto_tsquery('english', $1)) AS score
FROM document_chunk c
JOIN document d ON d.id = c.document_id
",
    entry_join!(),
    "
WHERE c.deleted_at IS NULL
  AND d.deleted_at IS NULL
  AND c.channel_ids && CAST($2 AS bigint[])
  AND c.search_tsv @@ plainto_tsquery('english', $1)
  AND entry.channel_id IS NOT NULL
ORDER BY score DESC
LIMIT $3
"
);

/// Binds: embedding, channel_ids, limit.
pub const VECTOR_DOCUMENT_SEARCH: &str = concat!(
    "
SELECT c.id, c.document_id, c.text, c.location, c.heading, d.title,
       entry.channel_id, entry.message_id, entry.source_url,
       1 - (c.embedding <=> CAST($1 AS vector)) AS score
FROM document_chunk c
JOIN document d ON d.id = c.document_id
",
    entry_join!(),
    "
WHERE c.deleted_at IS NULL
  AND d.deleted_at IS NULL
  AND c.embedding IS NOT NULL
  AND c.channel_ids && CAST($2 AS bigint[])
  AND entry.channel_id IS NOT NULL
ORDER BY c.embedding <=> CAST($1 AS vector)
LIMIT $3
"
);
