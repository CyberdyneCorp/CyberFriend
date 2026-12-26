//! SQL for stored configuration.
//!
//! Two shapes are deliberate:
//!
//! - **A write and its record are one statement.** `config_audit` is written by the statement that
//!   changes the setting, reading the previous value through a CTE, so there is no window in which a
//!   change is stored and its record is not. A console route that edits a setting through this module
//!   must therefore *not* also append an `applied` entry of its own: two rows for one edit is a record
//!   that cannot be read.
//! - **A refusal records the key and the reason, never the value.** The most likely refused change is
//!   somebody pasting a credential into a settings field, and a record that preserved the rejected text
//!   would turn that mistake into a stored secret, in the one table built to be kept forever and read by
//!   operators.

/// No viewer: operator configuration; the settings an operator has stored and who stored them. No
/// viewer, and none possible: this is read by every long-running process on a refresh cadence, on
/// behalf of nobody. Holds no message, document or ask content, and resolves no secret -- the
/// platform token, the model key and the database URL are read from the environment and a row
/// stored under one of those names is reported and ignored.
pub const LOAD_SETTINGS: &str = "\
SELECT key, value, updated_by, updated_at FROM app_setting";

/// The previous value is read in the same statement that overwrites it, so the recorded
/// "before" cannot be a value some concurrent write already replaced: every CTE in one
/// statement sees the same snapshot.
///
/// Binds: key, value, operator, at, display.
/// No viewer: write; stores one setting and, in the same statement, the record of who changed it
/// and what it replaced. Returns no row.
pub const UPSERT_SETTING: &str = "\
WITH previous AS (
    SELECT value FROM app_setting WHERE key = $1
), written AS (
    INSERT INTO app_setting (key, value, updated_by, updated_at)
    VALUES ($1, $2, $3, $4)
    ON CONFLICT (key) DO UPDATE SET
        value = EXCLUDED.value,
        updated_by = EXCLUDED.updated_by,
        updated_at = EXCLUDED.updated_at
)
INSERT INTO config_audit
    (operator, operator_display, setting, kind, before_value, after_value, reason,
     recorded_at)
VALUES (
    $3, $5, $1, 'applied', (SELECT value FROM previous), $2, NULL, $4
)";

/// Clearing hands a setting back to the environment, which is an ordinary edit with no "after"
/// rather than a removal of history. A key that is not stored deletes nothing and records
/// nothing: the INSERT selects from the delete's returned rows, so clearing something already
/// cleared is a no-op instead of a record of a change that did not happen.
///
/// Binds: key, operator, display, reason, at.
/// No viewer: write; removes a stored setting so the environment takes it back, recording what was
/// removed. Returns no row.
pub const CLEAR_SETTING: &str = "\
WITH removed AS (
    DELETE FROM app_setting WHERE key = $1 RETURNING value
)
INSERT INTO config_audit
    (operator, operator_display, setting, kind, before_value, after_value, reason,
     recorded_at)
SELECT $2, $3, $1, 'applied', removed.value, NULL, $4, $5 FROM removed";

/// No before and no after, deliberately. The refused value is the one
/// thing that must not be kept.
///
/// Binds: operator, display, key, reason, at.
/// No viewer: write; records a configuration change that was refused and why. Carries no before and
/// no after: the likeliest refusal is a credential pasted into a settings field, and keeping the
/// rejected text would store the secret the refusal exists to keep out.
pub const RECORD_REFUSAL: &str = "\
INSERT INTO config_audit
    (operator, operator_display, setting, kind, before_value, after_value, reason,
     recorded_at)
VALUES ($1, $2, $3, 'refused', NULL, NULL, $4, $5)";
