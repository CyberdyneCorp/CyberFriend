//! Delete everything held about a person, and finish even if interrupted.
//!
//! `/privacy` → [Delete everything...] runs [`ErasureService::erase`]. The steps, numbered as
//! [`ErasureStep`] numbers them:
//!
//! 1. Record the request, with the counts the reply reports.
//! 2. Stop re-import before anything is purged: `person.erased_before` is set to the request time,
//!    and the database drops any message, mention or document entry of theirs created before it,
//!    whatever issues the write. With the second button the person is opted out too, which also runs
//!    `purge_person_derived` in the same transaction.
//! 3. (and 4) Mark every trace quoting their messages and every trace of their questions for
//!    deletion. Before the purge, because the message rows are what say who wrote a quote. Marking,
//!    not deleting: the ingest process's withdrawal sweep deletes, and retries while the trace store
//!    is down.
//! 5. Purge their messages and everything built on them, and their documents, then
//!    `purge_person_derived`. The same path an admin opt-out takes, so the two can never drift apart.
//! 6. Fold their voice seconds into the anonymous monthly total, so the server-wide ceiling does not
//!    change.
//! 7. Reduce the person row to a tombstone: id, platform ids, `erased_before`, and the opt-out flag
//!    if they chose it.
//! 8. Mark the request complete.
//!
//! Each step is idempotent and the request records the last one that finished, so `resume` can pick
//! up from any point: the bot runs the steps at once, and a sweep in the ingest process resumes a
//! request nobody has advanced for a while.
use std::sync::Arc;

use chrono::TimeDelta;

use super::{
    clock::{Clock, system_clock},
    optout::OptOutService,
};
use crate::{
    domain::identity::PersonRef,
    ports::privacy::{ErasureCounts, ErasureMode, ErasureRequest, ErasureStep, ErasureStore},
};

/// What `person_opt_out.reason` says for the second button.
pub const OPT_OUT_REASON: &str = "self-service erasure";

/// How long a request goes without a step finishing before the sweep takes it over. Longer than any
/// one step takes, so the sweep does not race the bot.
pub const IDLE_BEFORE_RESUME: TimeDelta = TimeDelta::minutes(2);

pub const RESUME_BATCH: usize = 20;

pub struct ErasureService {
    store: Arc<dyn ErasureStore>,
    optouts: Arc<OptOutService>,
    clock: Clock,
}

impl ErasureService {
    pub fn new(store: Arc<dyn ErasureStore>, optouts: Arc<OptOutService>) -> Self {
        Self {
            store,
            optouts,
            clock: system_clock(),
        }
    }

    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    /// Records the request, then runs every step. Returns the finished request.
    pub async fn erase(
        &self,
        person: &PersonRef,
        mode: ErasureMode,
        counts: &ErasureCounts,
    ) -> anyhow::Result<ErasureRequest> {
        let request = self.store.open(person, mode, counts).await?;
        tracing::info!(
            request_id = request.id,
            mode = mode.as_str(),
            "erasure.requested"
        );
        self.resume(request).await
    }

    /// Runs the steps after `request.step`, recording each as it finishes.
    pub async fn resume(&self, mut request: ErasureRequest) -> anyhow::Result<ErasureRequest> {
        for step in ErasureStep::ALL {
            if step <= request.step {
                continue;
            }
            self.run(step, &request).await?;
            request = self.store.advance(&request, step).await?;
            if step == ErasureStep::Complete {
                let mode = request.mode.as_str();
                tracing::info!(request_id = request.id, mode, "erasure.completed");
            }
        }
        Ok(request)
    }

    /// Finishes requests nobody has advanced for [`IDLE_BEFORE_RESUME`], for the ingest sweep.
    /// Returns how many. One failing request does not hold up the others.
    pub async fn resume_stalled(&self) -> anyhow::Result<usize> {
        let idle_since = (self.clock)() - IDLE_BEFORE_RESUME;
        let mut finished = 0;
        for request in self.store.open_requests(idle_since, RESUME_BATCH).await? {
            let request_id = request.id;
            match self.resume(request).await {
                Ok(_) => finished += 1,
                // The next pass retries this one.
                Err(error) => tracing::error!(request_id, ?error, "erasure.resume_failed"),
            }
        }
        Ok(finished)
    }

    async fn run(&self, step: ErasureStep, request: &ErasureRequest) -> anyhow::Result<()> {
        let (store, person) = (&self.store, &request.person);
        match step {
            ErasureStep::Recorded | ErasureStep::Complete => {}
            ErasureStep::ReimportStopped => {
                store.stop_reimport(request).await?;
                if request.mode == ErasureMode::EraseAndOptOut {
                    self.optouts.exclude(person, OPT_OUT_REASON).await?;
                }
            }
            ErasureStep::TracesMarked => {
                let traces = self.optouts.withdraw_traces(person).await?;
                store.record_traces(request, traces).await?;
            }
            ErasureStep::Purged => {
                self.optouts.purge_contributions(person).await?;
                store.purge_derived(request).await?;
            }
            ErasureStep::VoiceFolded => {
                store.fold_voice(request).await?;
            }
            ErasureStep::Tombstoned => store.tombstone(request).await?,
        }
        Ok(())
    }
}
