## ADDED Requirements

### Requirement: One binary with separate process roles

The system SHALL ship one `cyberfriend` binary whose subcommands `migrate`, `ingest`, `bot`, `mcp` and `admin` each run one process, and each process SHALL require only the settings it uses.

#### Scenario: Migrating without a Discord token
- **WHEN** `cyberfriend migrate` runs with only `DATABASE_URL` set
- **THEN** the schema is brought up to date and the process exits successfully

#### Scenario: The console holds no bot credential
- **WHEN** `cyberfriend admin` starts without `DISCORD_TOKEN`
- **THEN** it serves the console

#### Scenario: A second ingest process
- **WHEN** `cyberfriend ingest` starts while another one holds the ingest lock on the same database
- **THEN** it captures no messages and reports that it is not ready

### Requirement: An existing database is adopted in place

The system SHALL take over a database at Alembic revision `0037` without changing existing rows, SHALL create the full schema in an empty database, and MUST refuse any other revision.

#### Scenario: Adopting the Python release's database
- **WHEN** `cyberfriend migrate` runs against a database at revision `0037`
- **THEN** existing rows are unchanged and `alembic_version` still reads `0037`

#### Scenario: An older revision
- **WHEN** the database is at revision `0036`
- **THEN** the command fails, naming the found and the required revision, and changes nothing

#### Scenario: Rolling back
- **WHEN** the Python release starts on a database the Rust release has migrated
- **THEN** it starts and reads the same data

### Requirement: Stored credentials survive the change of release

The system SHALL accept console tokens, MCP tokens, console sessions and sealed personal keys created by the Python release.

#### Scenario: An existing MCP token
- **WHEN** a client presents an unexpired token issued by the Python release
- **THEN** it is authenticated as the same person

#### Scenario: A sealed CyberWealth key
- **WHEN** `PERSONAL_SECRETS_KEY` is unchanged and a person saved a key under the Python release
- **THEN** the key is opened and used for that person's own calls only

### Requirement: Settings keep their names and meaning

The system SHALL read the environment variables of the Python release with the same defaults and the same refusals at startup, including a `DATABASE_URL` with the `postgresql+asyncpg` scheme.

#### Scenario: The deployed database URL
- **WHEN** `DATABASE_URL` starts with `postgresql+asyncpg://`
- **THEN** the system connects to that database

#### Scenario: An unsafe combination
- **WHEN** a feature is enabled without a setting it needs
- **THEN** the process refuses to start and names the setting without printing any secret

### Requirement: Pyloros and CyberdyneAuth are interchangeable issuers

The system SHALL work with either Pyloros or CyberdyneAuth as the OpenID Connect issuer for console sign-in, account provisioning and federation credentials, chosen by the configured issuer alone.

#### Scenario: Signing in through Pyloros
- **WHEN** the issuer is a Pyloros server and an operator with a console role signs in
- **THEN** a console session with that role is created

#### Scenario: A token response without a refresh lifetime
- **WHEN** the token response has no `refresh_expires_in`
- **THEN** the session is created with the default refresh lifetime

#### Scenario: Provisioning through Pyloros
- **WHEN** a person confirms `/account create` and the issuer answers 202
- **THEN** the request is recorded as accepted without revealing whether the account existed

### Requirement: Stateless MCP servers can be federated

The system SHALL call federated MCP servers that answer in JSON without a session identifier, as well as servers that open a session.

#### Scenario: A server without sessions
- **WHEN** an allowlisted server returns no `mcp-session-id` and answers 405 to `GET`
- **THEN** its tools are registered and can be called

### Requirement: Reconciliation deletes only what Discord no longer has

The system SHALL compare stored messages with Discord's history, those in a thread with the history of the thread, and MUST delete a message found this way only after Discord reports that this message does not exist. All stored history SHALL be compared at each start of the ingest process and daily.

#### Scenario: A message in a public thread
- **WHEN** a pass runs over the channel a public thread belongs to
- **THEN** the messages of the thread stay searchable

#### Scenario: History cannot be read
- **WHEN** Discord returns an empty history and refuses to return a stored message
- **THEN** nothing is deleted

#### Scenario: A deletion during a long outage
- **WHEN** a message is deleted while the process is down for a week
- **THEN** it is no longer searchable after the first pass over all history

### Requirement: Test parity is enforced

The build MUST fail when a test of the Python release has neither a Rust test of the same name nor a recorded reason for its absence.

#### Scenario: A missing test
- **WHEN** a Python test has no Rust counterpart and no entry in `parity/not-ported/`
- **THEN** the parity check fails and names the test
