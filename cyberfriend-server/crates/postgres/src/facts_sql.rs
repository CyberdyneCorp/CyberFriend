//! SQL for personal facts.
//!
//! Facts are not channel content, so no statement here binds a set of readable channels. What stands
//! in for it is the person: every statement that reads or deletes is keyed on the requester's own
//! platform identity in its WHERE clause. No statement returns a fact for a person id supplied on its
//! own, so reading another member's email is not a query this module can run.
//!
//! Facts are hard-deleted (by the person, `/forget` everywhere, opt-out and person deletion) and never
//! tombstoned.

macro_rules! requester {
    () => {
        "\
person_id = (
    SELECT person_id FROM person_platform_id
    WHERE platform = $1 AND platform_user_id = $2
)"
    };
}

/// One row per (person, kind) for every kind but a wallet; setting again replaces. RETURNING
/// tells "stored" from "dropped by the opt-out trigger": a BEFORE INSERT trigger returning NULL
/// skips the row before conflict handling, and RETURNING then yields nothing. The WHERE clause
/// names the partial index of migration 0022, and must match its predicate.
///
/// Binds: person_id, kind, value.
/// No viewer: write; stores one of the asker's own facts against the person id the adapter resolved
/// from the asker's platform identity. Returns the id only, which is how a row dropped by the
/// opt-out trigger is told apart.
pub const UPSERT_FACT: &str = "\
INSERT INTO person_fact (person_id, kind, value)
VALUES ($1, $2, $3)
ON CONFLICT (person_id, kind) WHERE kind NOT IN ('eth_wallet', 'btc_wallet')
DO UPDATE SET value = EXCLUDED.value, updated_at = now()
RETURNING id";

/// A wallet is one row per (person, kind, value): saving another adds it, and saving one
/// already held only refreshes it. `value` is never updated, so the alert-purge trigger of 0020
/// (on UPDATE OF value) cannot fire from here.
///
/// Binds: person_id, kind, value.
/// No viewer: write; adds one of the asker's own wallets against the person id the adapter
/// resolved, as UPSERT_FACT. Returns the id only.
pub const ADD_WALLET: &str = "\
INSERT INTO person_fact (person_id, kind, value)
VALUES ($1, $2, $3)
ON CONFLICT (person_id, kind, value) WHERE kind IN ('eth_wallet', 'btc_wallet')
DO UPDATE SET updated_at = now()
RETURNING id";

/// The opt-out check is belt and braces, as in memory_sql: the purge trigger in 0014 has
/// already removed the rows.
///
/// Binds: platform, platform_user_id.
/// No viewer: returns facts, but only the requester's own: the person is bound from the viewer's
/// platform identity in the WHERE clause, so no argument can name another person, and an opted-out
/// person reads nothing. Facts are not channel-scoped; where an email may be shown is decided by
/// app.facts.visible_facts. Hard-deleted, so no deleted_at.
pub const FACTS_OF_REQUESTER: &str = concat!(
    "\
SELECT f.kind, f.value, f.updated_at
FROM person_fact f
WHERE f.",
    requester!(),
    "
  AND NOT EXISTS (SELECT 1 FROM person_opt_out o WHERE o.person_id = f.person_id)
ORDER BY f.kind, f.updated_at, f.id"
);

/// Binds: platform, platform_user_id, kind.
/// No viewer: write; deletes one kind of the requester's own facts, keyed on their platform
/// identity. Returns no row.
pub const FORGET_FACT: &str = concat!(
    "\
DELETE FROM person_fact WHERE ",
    requester!(),
    " AND kind = $3"
);

/// Binds: platform, platform_user_id, kind, value.
/// No viewer: write; deletes one value of one kind (a wallet among several) of the requester's own
/// facts, keyed on their platform identity as FORGET_FACT. Returns no row.
pub const FORGET_FACT_VALUE: &str = concat!(
    "\
DELETE FROM person_fact WHERE ",
    requester!(),
    " AND kind = $3 AND value = $4"
);

/// Binds: platform, platform_user_id.
/// No viewer: write; /forget everywhere, keyed on the requester's own platform identity as
/// FORGET_FACT. Returns no row.
pub const FORGET_ALL_FACTS: &str = concat!(
    "\
DELETE FROM person_fact WHERE ",
    requester!()
);
