//! Who must not appear in the usage reports.
use chrono::{TimeDelta, TimeZone, Utc};
use cyberfriend_core::ports::usage::UsageExclusions;

#[test]
fn an_erasure_hides_its_whole_day_from_counts_and_its_past_from_questions() {
    let cut = Utc.with_ymd_and_hms(2026, 9, 10, 15, 0, 0).unwrap();
    let exclusions = UsageExclusions {
        people: ["1".into()].into(),
        erased_before: [("2".into(), cut)].into(),
        ..UsageExclusions::default()
    };
    let day = cut.date_naive();
    let later = cut + TimeDelta::seconds(1);

    assert!(exclusions.excludes_day("2", day));
    assert!(!exclusions.excludes_day("2", day.succ_opt().unwrap()));
    assert!(exclusions.excludes_moment("2", cut));
    assert!(!exclusions.excludes_moment("2", later));
    assert!(!exclusions.excludes_person("2"));

    assert!(exclusions.excludes_person("1"));
    assert!(exclusions.excludes_day("1", day.succ_opt().unwrap()));
    assert!(exclusions.excludes_moment("1", later));
    assert!(!exclusions.excludes_day("3", day));
}
