//! Edits and deletions made while nothing was listening are always looked for.
use crate::ingesting::{EVERYTHING_OFF, job_names};

/// It was once skipped in every deployment, by a process that looked healthy.
#[tokio::test]
async fn reconciliation_starts_unconditionally() {
    for changes in [&EVERYTHING_OFF[..], &[]] {
        assert!(job_names(changes).contains(&"reconcile"), "{changes:?}");
    }
}

/// The frequent pass looks at one day. Whatever is older is found by this one.
#[tokio::test]
async fn the_pass_over_all_history_starts_unconditionally() {
    assert!(job_names(&EVERYTHING_OFF).contains(&"history"));
}
