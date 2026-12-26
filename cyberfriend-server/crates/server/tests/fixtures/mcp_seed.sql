-- The world parity/compare_mcp.py and crates/server/tests/mcp/integration/python_answers.rs share.
-- Channel 100 is open, 300 is private, 500 is empty. Tokens are named after their holder.
INSERT INTO person (id, display_name) VALUES (1, 'Ana'), (2, 'Bruno'), (3, 'Carla');
INSERT INTO person_platform_id (platform, platform_user_id, person_id)
VALUES ('discord', 1001, 1), ('discord', 1002, 2), ('discord', 880001, 3);
INSERT INTO channel (id, platform, name, is_indexed)
VALUES (100, 'discord', 'general', TRUE), (300, 'discord', 'leadership', TRUE),
       (500, 'discord', 'empty', TRUE);

INSERT INTO message (id, channel_id, author_person_id, content, created_at, edited_at, search_tsv)
SELECT base + i, channel, 3, body, at, edited, to_tsvector('english', body)
FROM (VALUES (500000, 100, 'deployment'), (700000, 300, 'compensation')) AS c (base, channel, term),
     generate_series(1, 6) AS i,
     LATERAL (SELECT format('%s note %s: ação “ok” 🚀 <b>&amp;</b> \path', term, i) AS body,
                     timestamptz '2026-09-13 00:00Z' + i * interval '61.000123 seconds' AS at) AS m,
     LATERAL (SELECT CASE WHEN i = 2 THEN at + interval '1.5 seconds' END AS edited) AS e;

INSERT INTO conversation_window (id, channel_id, text, starts_at, ends_at, search_tsv, embedding)
SELECT base + i, channel, body, at, at + interval '1 minute', to_tsvector('english', body),
       (SELECT array_agg(sin(base + i * 7 + d) ORDER BY d) FROM generate_series(1, 1536) AS d)::vector
FROM (VALUES (10, 100, 'deployment'), (30, 300, 'compensation')) AS c (base, channel, term),
     generate_series(1, 6) AS i,
     LATERAL (SELECT format(E'%s thread %s\nAna: olá “mundo” 🚀 %s', term, i, repeat(term || ' ', i)) AS body,
                     timestamptz '2026-09-13 00:00Z' + i * interval '1 hour' AS at) AS w;
INSERT INTO conversation_window_message (window_id, message_id, position)
VALUES (11, 500001, 0), (11, 500002, 1), (12, 500003, 0), (31, 700001, 0);

INSERT INTO mcp_token (token_hash, platform, platform_user_id, label, revoked_at)
SELECT encode(sha256(convert_to('cfm_' || name, 'UTF8')), 'hex'), 'discord', holder, name, revoked
FROM (VALUES ('ana', 1001, NULL), ('bruno', 1002, NULL), ('bruno-2', 1002, NULL),
             ('stranger', 9999, NULL), ('revoked', 1001, timestamptz '2026-09-01 00:00Z'))
     AS t (name, holder, revoked);
