//! What a deployment cannot switch off.
use crate::ingesting::{EVERYTHING_OFF, job_names};

/// A process that quietly does not embed is worse than one that fails.
#[tokio::test]
async fn the_ingest_entrypoint_starts_windowing_unconditionally() {
    let names = job_names(&EVERYTHING_OFF);
    assert!(
        names.contains(&"windows") && names.contains(&"embeddings"),
        "{names:?}"
    );
}
