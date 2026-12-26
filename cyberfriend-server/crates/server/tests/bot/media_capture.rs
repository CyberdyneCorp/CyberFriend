//! From when attachments are recorded.
use chrono::{DateTime, TimeDelta, TimeZone, Utc};

use crate::support::{load, settings};

const FROM_OCTOBER: (&str, &str) = ("MEDIA_ENABLED_AT", "2026-10-01T00:00:00Z");

fn october() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 1, 0, 0, 0).unwrap()
}

#[test]
fn nothing_is_recorded_until_an_operator_sets_when() {
    assert_eq!(settings(&[]).media_capture_since(), None);
    // Days alone enable nothing: they count back from a moment.
    let days = settings(&[("MEDIA_BACKFILL_DAYS", "30")]);
    assert_eq!(days.media_capture_since(), None);
}

#[test]
fn recording_starts_at_the_moment_named_or_that_many_days_before() {
    let since = settings(&[FROM_OCTOBER]).media_capture_since();
    assert_eq!(since, Some(october()));
    let since = settings(&[FROM_OCTOBER, ("MEDIA_BACKFILL_DAYS", "7")]).media_capture_since();
    assert_eq!(since, Some(october() - TimeDelta::days(7)));
}

#[test]
fn a_moment_without_a_zone_is_utc() {
    let since = settings(&[("MEDIA_ENABLED_AT", "2026-10-01T00:00:00")]).media_capture_since();
    assert_eq!(since, Some(october()));
}

#[test]
fn negative_backfill_days_are_refused_at_boot() {
    assert!(load(&[FROM_OCTOBER, ("MEDIA_BACKFILL_DAYS", "-1")]).is_err());
}
