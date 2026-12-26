//! How long the suite may take: one slow scenario fails, and so does a suite that slows down as a whole.
//!
//! A scenario over its budget is the regression this exists to catch: one slow test, named. The budget
//! of the suite is a backstop that grows with it; a fixed total would fail each time enough quick
//! scenarios were added. The scenarios run in parallel, so the suite is timed by the clock on the wall:
//! the sum of their times grows with the threads that wait for each other.
use std::{
    sync::{LazyLock, Mutex, PoisonError},
    thread,
    time::{Duration, Instant},
};

pub const SCENARIO: Duration = Duration::from_secs(10);
/// Of the wall clock, for each scenario that has run.
pub const EACH: Duration = Duration::from_millis(500);
/// Until then an average says little.
const ENOUGH: usize = 40;

/// What a scenario that took `time` broke.
pub fn slow_scenario(name: &str, time: Duration) -> Option<String> {
    let slow = time > SCENARIO;
    slow.then(|| format!("{name} took {time:.1?}, over the {SCENARIO:?} per-scenario budget"))
}

/// What a suite broke whose `scenarios` took `time` together.
pub fn slow_suite(scenarios: usize, time: Duration) -> Option<String> {
    let allowed = EACH * u32::try_from(scenarios).unwrap();
    (scenarios >= ENOUGH && time > allowed).then(|| {
        format!(
            "the end-to-end suite took {time:.1?}, over its {allowed:.0?} budget ({EACH:?} x \
             {scenarios} scenarios)"
        )
    })
}

struct Suite {
    started: Instant,
    scenarios: usize,
    /// One scenario fails for the whole suite, and not each one after it.
    told: bool,
}

static SUITE: LazyLock<Mutex<Suite>> = LazyLock::new(|| {
    Mutex::new(Suite {
        started: Instant::now(),
        scenarios: 0,
        told: false,
    })
});

/// Times the scenario that holds it, and fails it where it breaks the budget.
pub struct Stopwatch(Instant);

impl Stopwatch {
    pub fn start() -> Self {
        LazyLock::force(&SUITE);
        Self(Instant::now())
    }
}

impl Drop for Stopwatch {
    fn drop(&mut self) {
        let name = thread::current().name().unwrap_or("a scenario").to_owned();
        let mut suite = SUITE.lock().unwrap_or_else(PoisonError::into_inner);
        suite.scenarios += 1;
        if thread::panicking() {
            return;
        }
        let slow = if suite.told {
            None
        } else {
            slow_suite(suite.scenarios, suite.started.elapsed())
        };
        suite.told |= slow.is_some();
        drop(suite);
        let problem = slow_scenario(&name, self.0.elapsed()).or(slow);
        assert!(problem.is_none(), "{}", problem.unwrap_or_default());
    }
}
