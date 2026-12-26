//! The command line of the decisions backfill, and what it prints.
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use cyberfriend_core::app::decisions::backfill::BackfillReport;
use cyberfriend_server::entrypoints::decisions_backfill::{Arguments, describe, start_of};

fn midnight(month: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, month, 1, 0, 0, 0).unwrap()
}

fn day(month: u32) -> NaiveDate {
    midnight(month).date_naive()
}

#[test]
fn until_is_optional_and_starts_at_midnight_utc() {
    let open = Arguments::read(["--since", "2026-06-01"]).unwrap();
    assert!(open.until.is_none());
    let bounded = Arguments::read(["--since", "2026-06-01", "--until", "2026-09-01"]).unwrap();
    assert_eq!(bounded.until.map(start_of), Some(midnight(9)));
}

#[test]
fn until_must_come_after_since() {
    for until in ["2026-06-01", "2026-05-01"] {
        let refused = Arguments::read(["--since", "2026-06-01", "--until", until]);
        let refused = refused.expect_err(until).to_string();
        assert!(
            refused.contains("--until must be a later day than --since"),
            "{refused}"
        );
    }
}

#[test]
fn since_is_a_date_and_starts_at_midnight_utc() {
    let asked = Arguments::read(["--since", "2026-06-01"]).unwrap();
    assert_eq!(start_of(asked.since), midnight(6));
}

#[test]
fn since_is_required_and_must_be_a_date() {
    assert!(Arguments::read([]).is_err());
    let hostile = "2026-06-01'; DROP TABLE message; --";
    assert!(Arguments::read(["--since", hostile]).is_err());
}

#[test]
fn the_summary_says_how_many_were_reset() {
    let report = BackfillReport {
        scanned: 40,
        matched: 5,
        reset: 3,
    };
    let asked = Arguments {
        since: day(6),
        until: None,
    };
    let line = describe(&report, asked);
    assert!(
        line.starts_with("reset 3 message(s) since 2026-06-01"),
        "{line}"
    );
    let counted = "5 carry a decision marker, 2 were already pending; 40 scanned";
    assert!(line.contains(counted), "{line}");
}

#[test]
fn the_summary_names_the_end_of_the_window_when_there_is_one() {
    let report = BackfillReport {
        matched: 1,
        reset: 1,
        ..BackfillReport::default()
    };
    let asked = Arguments {
        since: day(6),
        until: Some(day(9)),
    };
    let line = describe(&report, asked);
    let window = "reset 1 message(s) since 2026-06-01, before 2026-09-01, for";
    assert!(line.starts_with(window), "{line}");
}
