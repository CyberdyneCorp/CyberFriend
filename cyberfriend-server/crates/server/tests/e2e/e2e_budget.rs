//! The time budget of this suite: what breaks it, and what must not.
use std::time::Duration;

use crate::harness::budget::{EACH, SCENARIO, slow_scenario, slow_suite};

/// A fixed total failed the main branch each time enough scenarios were added, with none of them slow.
#[test]
fn a_large_suite_of_quick_scenarios_is_within_budget() {
    let quick = EACH.mul_f64(0.9);
    assert_eq!(slow_suite(400, quick * 400), None);
    assert_eq!(slow_scenario("a_quick_one", quick), None);
}

#[test]
fn one_slow_scenario_is_named() {
    let problem = slow_scenario("the_slow_one", SCENARIO + Duration::from_secs(1)).unwrap();
    assert!(
        problem.contains("the_slow_one") && problem.contains("per-scenario"),
        "{problem}"
    );
}

#[test]
fn a_suite_whose_average_doubles_fails() {
    let problem = slow_suite(100, EACH * 2 * 100).unwrap();
    assert!(problem.contains("suite took"), "{problem}");
}
