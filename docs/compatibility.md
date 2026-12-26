# Differences from the Python release

The Rust server in `cyberfriend-server/` keeps the commands, replies, admin API, MCP tools, database, stored credentials and environment variables of the Python release. This page lists what is different on purpose. It grows with the port.

## Identity provider

CyberdyneAuth and Pyloros both work; `ADMIN_OIDC_ISSUER`, `ACCOUNT_PROVISIONING_ISSUER` and `FEDERATION_AUTH_<NAME>_ISSUER` choose. For Pyloros:

- **Client secrets must be URL-safe** (letters, digits, `-`, `.`, `_`, `~`). CyberFriend encodes them in the `Authorization` header as RFC 6749 requires, and Pyloros does not decode them, so others are refused with 401. The secrets Pyloros generates are safe; ones carried over from elsewhere may not be.
- **Set `ADMIN_OIDC_SCOPES=openid email profile offline_access`**, and allow `offline_access` for the console's client. Pyloros gives a refresh token only for that scope. Without one an operator is signed out when the first access token expires, after 15 minutes by default.
- Set `OIDC_ISSUER` in Pyloros without a trailing slash. Its access tokens repeat the value as written while discovery removes the slash, and the two must be equal.
- The console client's default audience must be `cyberfriend`.
- Pyloros does not send `refresh_expires_in`. Console sessions then end after 30 days, as they would by default.

## Sign-in

- RSA keys below 2048 bits, and tokens with a `crit` header, are refused.
- An `exp` outside the supported range is refused instead of failing the request.

## Admin console

- Answers with status 500 carry the security headers too.
- Ids beyond 64 bits and malformed numbers (`--5`, `²`) are refused with 400. A `limit` or `page` beyond the range is capped.
- A body that is not plain UTF-8 JSON (`NaN`, a lone surrogate, a byte order mark, UTF-16) is refused as invalid JSON. A body over 2 MiB is refused with 413.
- Static files are served whole, without byte ranges, and their `ETag` values are different.
- An `ADMIN_PORT` above 65535 falls back to the default.
- `issue-token` prints the same output. Usage errors are worded differently and exit with 2, as before.

## MCP server

- A few malformed requests are answered differently: `NaN` in a body, a `limit` beyond the range (capped instead of refused), `"0-5"` as a number, JSON nested deeper than 128 levels, and percent-encoded paths such as `/%6Dcp` (404).
- While the database is down, a request fails after up to 5 seconds.
- Unchanged: a person's channels are remembered for up to 30 seconds. Changes that Discord reports apply at once, but one that happens while the connection is down can take that long.

## Settings

- `nan`, `inf` and absurdly large values for a duration stop the process at startup and name the setting. Python took `inf` as "no timeout".
- Integers beyond 64 bits, digits other than 0 to 9, and ports outside 0 to 65535 stop the process at startup.
- Startup errors read `setting: reason` and never contain the value.

## Logs

- URLs lose their password, query and key-like path parts in every log line.
- The lines about queries that leave the server (`egress.query`, `web.query`, `web.query_refused`, `chain.query_refused`) give the length of the question and of the query, not their text. Erasing a person does not reach the logs, and a question can hold a wallet address.

## Questions

- The Turkish letters `İ` and `ı` do not match `i` in phrases.
- An amount of more than 28 digits is not read as an amount.

## Discord bot

- **Private replies to `/ask` are private.** Discord shows the first reply after a public "thinking…" to everybody, whatever the reply says about itself. The bot now deletes "thinking…" first, for the approval of a tool, a proposed alert, a refusal or a failure. If that does not work, nothing is shown.
- A question that fails is answered with one sentence saying so. Python left "thinking…" or "still working" standing.
- A "still working" note that cannot be sent no longer loses the answer.
- A tool call with arguments longer than 1,200 characters is not put to the person and does not happen. Python cut them short and asked for approval of "these exact arguments".
- Scheduled answers are made safe like any other: masked links are written out, and `@everyone` is defused.
- The symbol of a token is shown only if it is letters, digits and `.$+-₮₿€£`, up to 32 characters. Otherwise the start of its address stands for it, or `?` in an alert made by the Python release. Anybody can send somebody a token named like a link.
- In a channel, somebody with several saved wallets is asked which one without a list of how they end.
- `/schedule list`, `/alert list`, `/suggestions` and `/channels` answer in several messages when one is too short.
- `/forget` for a direct-message conversation includes the scheduled questions answered there.
- `/index` undoes itself if the connection breaks while the notice is posted. Python left the channel indexed without one.
- If some of several proposed alerts cannot be saved, the reply says which exist.
- One broken connection no longer ends a whole round of scheduled answers, alerts or account notices.

## Documents

- The child process that parses a file gets an empty environment. It used to inherit every credential of the parent.
- Text in older encodings, and some short UTF-8 files, are decoded correctly where Python guessed wrong. The spacing of PDF text can differ. Stored documents are not parsed again.
- A file that exhausts the memory limit is recorded as `parser_failed` instead of `extracted_too_large`.
- Unchanged, and to be closed before document ingestion is switched on: the attachment fetcher does not refuse private network addresses. Neither release starts ingestion today.

## Tool servers

- An approval is used up before the call starts, so two calls at once cannot share one.
- Text inside lists and objects of the arguments is checked like any other. Python checked only the top level.
- An error from a tool server is logged by its code only. Its text may repeat the credential that was sent.
- A redirect is followed only within the server's own address, or to the same address over https.

## Blockchain and market data

- Node errors lose the API key before they are shortened. Python shortened first, which could leave part of a key.
- A time limit covers a whole request, not each phase of it. An answer over 32 MiB is refused, and over 4 MiB from an identity provider.
- One impossible Chainlink timestamp makes that price feed unusable, not the whole reading.
- Prices in alerts are limited to about 28 digits. An alert price beyond that is dropped.

## Obligations and ingest

- **Only one ingest runs at a time.** A second one waits until the first stops. The lock is a PostgreSQL session lock, so `DATABASE_URL` must be a direct connection or a session pooler, not a transaction pooler. A Python ingest does not take the lock: stop it before starting this one.
- **Reconciliation no longer deletes messages that still exist.** Every 15 minutes, both releases compare the last 24 hours with Discord's history. The Python release takes these for deleted, which is permanent:
  - every message in a public thread, because the history of a channel does not contain its threads;
  - everything older than the newest 100 messages when one of those is from a bot;
  - what lies beyond 2,000 messages in one day;
  - a message posted while the pass runs.

  Here threads are compared with their own history, and before a message is deleted Discord is asked for it by id. Only the answer "unknown message" deletes it. A thread whose history cannot be read is skipped, so a deletion made there while the process was down can be missed.
- **Deletions and edits of any age are found.** All stored history is compared at every start and then daily, at one request per 100 messages. Python never looked further back than 24 hours, so a deletion during a longer outage was missed for good.
- A deletion or edit that cannot be saved is tried again for about 20 seconds. In a bulk deletion, one failure no longer stops the rest.
- An edit is applied also when the message was sent before the last restart, and an original that is written late does not undo it.
- An opt-out or a retention purge waits for messages and windows that are being written, so nothing it removes comes back.
- Traces quoting a deleted message are deleted moments later by a background job, not while the deletion is handled. A trace recorded after the deletion is found too.
- **The history import no longer stops at a page with only bot messages.** It continues from where the Python release stopped.
- If the embedding service returns the wrong number of vectors, the ones that match are stored and the batch is reported as failed.

## Language model and tracing

- Errors from the model endpoint are logged by status only. The provider's text can repeat the key.
- Redirects from the model endpoint are not followed.
- The time limit for Langfuse covers a whole request.
