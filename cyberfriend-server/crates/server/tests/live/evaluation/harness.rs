//! Whether the measurement was asked for, and the one run every test reads.
use std::env;

use tokio::sync::OnceCell;

use crate::{
    database::DIMENSIONS,
    golden_sweep::{Sweep, sweep},
    support::{EMBEDDING_MODEL, embeddings, find_openai_key},
};

const HOW_TO_RUN: &str = "skipped: the retrieval golden set spends embedding calls. Run it with \
    RUN_RETRIEVAL_GOLDENS=1. See crates/server/tests/live/evaluation/BASELINE.md.";

/// One seed and one sweep, shared by every test. `None` unless the measurement was asked for; once
/// it is, whatever is missing fails it, because a skipped measurement is no measurement.
pub async fn measured() -> Option<&'static Sweep> {
    static SWEEP: OnceCell<Sweep> = OnceCell::const_new();
    let asked = env::var("RUN_RETRIEVAL_GOLDENS").unwrap_or_default();
    if ["", "0", "false", "no"].contains(&asked.trim().to_lowercase().as_str()) {
        println!("{HOW_TO_RUN}");
        return None;
    }
    let sweep = SWEEP.get_or_init(async || {
        let key = find_openai_key().expect("the golden set needs OPENAI_API_KEY");
        let sweep = sweep(embeddings(&key, DIMENSIONS), EMBEDDING_MODEL).await;
        println!("\n{}", sweep.report.render());
        sweep
    });
    Some(sweep.await)
}
