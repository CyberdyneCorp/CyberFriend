//! Time spans named in a question, read in the deployment's calendar.
//!
//! Every case pins the clock and the zone: the boundaries worth testing are exactly where UTC and
//! Sao Paulo disagree.
use chrono::{DateTime, Datelike, NaiveDate, TimeDelta, TimeZone, Utc};
use chrono_tz::{America, Tz};
use cyberfriend_core::app::timespan::{MAX_DAYS, Span, fold, parse_span};

const SAO_PAULO: Tz = America::Sao_Paulo;

/// A Sao Paulo wall-clock time, as the UTC instant it is.
fn at(day: (i32, u32, u32), hour: u32, minute: u32) -> DateTime<Utc> {
    let (year, month, day) = day;
    let local = SAO_PAULO.with_ymd_and_hms(year, month, day, hour, minute, 0);
    local.unwrap().with_timezone(&Utc)
}

fn local(year: i32, month: u32, day: u32) -> DateTime<Utc> {
    at((year, month, day), 0, 0)
}

/// Thursday 24 September 2026, 15:00 in Sao Paulo.
fn now() -> DateTime<Utc> {
    at((2026, 9, 24), 15, 0)
}

fn span_at(text: &str, now: DateTime<Utc>) -> Span {
    parse_span(text, now, SAO_PAULO).unwrap_or_else(|| panic!("{text:?} named no span"))
}

fn bounds_at(text: &str, now: DateTime<Utc>) -> (DateTime<Utc>, DateTime<Utc>) {
    let span = span_at(text, now);
    (span.start, span.end)
}

fn label(text: &str) -> String {
    span_at(text, now()).label
}

#[test]
fn named_spans() {
    let now_utc = now();
    let cases = [
        (
            "o que ela disse hoje?",
            local(2026, 9, 24),
            local(2026, 9, 25),
            "today",
        ),
        (
            "what happened today",
            local(2026, 9, 24),
            local(2026, 9, 25),
            "today",
        ),
        (
            "e ontem?",
            local(2026, 9, 23),
            local(2026, 9, 24),
            "yesterday",
        ),
        (
            "yesterday",
            local(2026, 9, 23),
            local(2026, 9, 24),
            "yesterday",
        ),
        (
            "anteontem",
            local(2026, 9, 22),
            local(2026, 9, 23),
            "day_before_yesterday",
        ),
        (
            "antes de ontem",
            local(2026, 9, 22),
            local(2026, 9, 23),
            "day_before_yesterday",
        ),
        (
            "the day before yesterday",
            local(2026, 9, 22),
            local(2026, 9, 23),
            "day_before_yesterday",
        ),
        (
            "esta semana",
            local(2026, 9, 21),
            local(2026, 9, 28),
            "this_week",
        ),
        (
            "nessa semana",
            local(2026, 9, 21),
            local(2026, 9, 28),
            "this_week",
        ),
        (
            "this week",
            local(2026, 9, 21),
            local(2026, 9, 28),
            "this_week",
        ),
        (
            "semana passada",
            local(2026, 9, 14),
            local(2026, 9, 21),
            "last_week",
        ),
        (
            "na semana anterior",
            local(2026, 9, 14),
            local(2026, 9, 21),
            "last_week",
        ),
        (
            "last week",
            local(2026, 9, 14),
            local(2026, 9, 21),
            "last_week",
        ),
        (
            "este mês",
            local(2026, 9, 1),
            local(2026, 10, 1),
            "this_month",
        ),
        (
            "this month",
            local(2026, 9, 1),
            local(2026, 10, 1),
            "this_month",
        ),
        (
            "mês passado",
            local(2026, 8, 1),
            local(2026, 9, 1),
            "last_month",
        ),
        (
            "last month",
            local(2026, 8, 1),
            local(2026, 9, 1),
            "last_month",
        ),
        (
            "nos últimos 7 dias",
            local(2026, 9, 18),
            now_utc,
            "last_7_days",
        ),
        (
            "in the last 3 days",
            local(2026, 9, 22),
            now_utc,
            "last_3_days",
        ),
        (
            "últimos dois dias",
            local(2026, 9, 23),
            now_utc,
            "last_2_days",
        ),
        ("the past week", local(2026, 9, 18), now_utc, "last_7_days"),
        ("desde segunda", local(2026, 9, 21), now_utc, "since:monday"),
        (
            "desde a terça-feira",
            local(2026, 9, 22),
            now_utc,
            "since:tuesday",
        ),
        ("since Monday", local(2026, 9, 21), now_utc, "since:monday"),
        (
            "since last friday",
            local(2026, 9, 18),
            now_utc,
            "since:friday",
        ),
        (
            "desde quinta",
            local(2026, 9, 17),
            now_utc,
            "since:thursday",
        ),
        (
            "em setembro",
            local(2026, 9, 1),
            local(2026, 10, 1),
            "2026-09",
        ),
        (
            "in September",
            local(2026, 9, 1),
            local(2026, 10, 1),
            "2026-09",
        ),
        ("em março", local(2026, 3, 1), local(2026, 4, 1), "2026-03"),
        (
            "em dezembro",
            local(2025, 12, 1),
            local(2026, 1, 1),
            "2025-12",
        ),
        (
            "no mês de outubro",
            local(2025, 10, 1),
            local(2025, 11, 1),
            "2025-10",
        ),
        (
            "em dezembro de 2024",
            local(2024, 12, 1),
            local(2025, 1, 1),
            "2024-12",
        ),
        (
            "21/09",
            local(2026, 9, 21),
            local(2026, 9, 22),
            "2026-09-21",
        ),
        (
            "no dia 21/09",
            local(2026, 9, 21),
            local(2026, 9, 22),
            "2026-09-21",
        ),
        (
            "21/09/2025",
            local(2025, 9, 21),
            local(2025, 9, 22),
            "2025-09-21",
        ),
        (
            "21/09/25",
            local(2025, 9, 21),
            local(2025, 9, 22),
            "2025-09-21",
        ),
        (
            "09/10",
            local(2025, 10, 9),
            local(2025, 10, 10),
            "2025-10-09",
        ),
        (
            "2026-09-21",
            local(2026, 9, 21),
            local(2026, 9, 22),
            "2026-09-21",
        ),
        (
            "dia 15",
            local(2026, 9, 15),
            local(2026, 9, 16),
            "2026-09-15",
        ),
        (
            "dia 30",
            local(2026, 8, 30),
            local(2026, 8, 31),
            "2026-08-30",
        ),
    ];
    for (text, start, end, label) in cases {
        let label = label.to_owned();
        assert_eq!(span_at(text, now()), Span { start, end, label }, "{text:?}");
    }
}

#[test]
fn since_opens_the_span_up_to_now() {
    let cases = [
        ("desde ontem", local(2026, 9, 23), "since:yesterday"),
        ("since yesterday", local(2026, 9, 23), "since:yesterday"),
        (
            "desde a semana passada",
            local(2026, 9, 14),
            "since:last_week",
        ),
        (
            "a partir do mês passado",
            local(2026, 8, 1),
            "since:last_month",
        ),
        ("desde setembro", local(2026, 9, 1), "since:2026-09"),
        ("desde o dia 21/09", local(2026, 9, 21), "since:2026-09-21"),
    ];
    for (text, start, label) in cases {
        let (end, label) = (now(), label.to_owned());
        assert_eq!(span_at(text, now()), Span { start, end, label }, "{text:?}");
    }
}

/// "desde" earlier in the sentence is about something else.
#[test]
fn since_needs_to_be_next_to_the_span() {
    let span = span_at("desde que ele entrou, o que disse ontem?", now());
    assert_eq!((span.end, &*span.label), (local(2026, 9, 24), "yesterday"));
}

#[test]
fn a_since_span_that_has_not_started_names_nothing() {
    assert_eq!(parse_span("desde 2026-12-25", now(), SAO_PAULO), None);
}

/// 23:30 in Sao Paulo is already the next day in UTC.
#[test]
fn a_message_at_2330_brt_counts_as_yesterday() {
    let message = at((2026, 9, 23), 23, 30);
    assert_eq!(message.date_naive().to_string(), "2026-09-24");
    let (start, end) = bounds_at("ontem", now());
    assert!(start <= message && message < end);
}

#[test]
fn today_asked_late_in_the_evening_is_the_local_day() {
    let evening = at((2026, 9, 24), 22, 0);
    assert_eq!(evening.day(), 25);
    let today = (local(2026, 9, 24), local(2026, 9, 25));
    assert_eq!(bounds_at("hoje", evening), today);
}

#[test]
fn the_month_is_the_local_month_on_its_last_evening() {
    let last_evening = at((2026, 9, 30), 22, 0);
    assert_eq!(last_evening.month(), 10);
    let september = (local(2026, 9, 1), local(2026, 10, 1));
    assert_eq!(bounds_at("este mês", last_evening), september);
}

/// No daylight saving since 2019: January, once summer time, is -03:00.
#[test]
fn sao_paulo_keeps_minus_three_all_year() {
    let (start, end) = bounds_at("ontem", at((2027, 1, 20), 12, 0));
    assert_eq!(start, Utc.with_ymd_and_hms(2027, 1, 19, 3, 0, 0).unwrap());
    assert_eq!(end - start, TimeDelta::hours(24));
}

/// The arithmetic is on calendar days, so a 25-hour day stays one day.
#[test]
fn a_zone_with_daylight_saving_gets_the_long_day() {
    let new_york = America::New_York;
    let after_change = new_york.with_ymd_and_hms(2026, 11, 2, 12, 0, 0).unwrap();
    let span = parse_span("yesterday", after_change.with_timezone(&Utc), new_york).unwrap();
    assert_eq!(span.end - span.start, TimeDelta::hours(25));
}

/// At 01:30 UTC it is still the previous evening in Sao Paulo.
#[test]
fn the_zone_changes_the_day_not_just_the_offset() {
    let now = Utc.with_ymd_and_hms(2026, 9, 24, 1, 30, 0).unwrap();
    let in_utc = parse_span("hoje", now, Tz::UTC).unwrap();
    let in_sao_paulo = parse_span("hoje", now, SAO_PAULO).unwrap();
    let midnight = NaiveDate::from_ymd_opt(2026, 9, 24).unwrap();
    assert_eq!(
        in_utc.start,
        midnight.and_hms_opt(0, 0, 0).unwrap().and_utc()
    );
    assert_eq!(in_sao_paulo.start, local(2026, 9, 23));
}

#[test]
fn this_week_on_a_monday_just_after_midnight() {
    let monday = at((2026, 9, 21), 0, 10);
    let this_week = (local(2026, 9, 21), local(2026, 9, 28));
    let last_week = (local(2026, 9, 14), local(2026, 9, 21));
    assert_eq!(bounds_at("esta semana", monday), this_week);
    assert_eq!(bounds_at("semana passada", monday), last_week);
}

#[test]
fn this_week_on_a_sunday_night() {
    let sunday = at((2026, 9, 27), 23, 59);
    let this_week = (local(2026, 9, 21), local(2026, 9, 28));
    assert_eq!(bounds_at("this week", sunday), this_week);
}

#[test]
fn last_month_on_the_first_of_the_month() {
    let first = at((2026, 3, 1), 0, 30);
    let february = (local(2026, 2, 1), local(2026, 3, 1));
    assert_eq!(bounds_at("mês passado", first), february);
}

/// 1 March: "dia 31" has not come, and February has no 31st.
#[test]
fn dia_31_in_a_month_after_a_short_one_names_nothing() {
    let march = at((2026, 3, 1), 12, 0);
    assert_eq!(parse_span("dia 31", march, SAO_PAULO), None);
}

/// Saturday 2 January 2027.
fn new_year() -> DateTime<Utc> {
    at((2027, 1, 2), 10, 0)
}

#[test]
fn year_rollover() {
    let cases = [
        ("semana passada", local(2026, 12, 21), local(2026, 12, 28)),
        ("esta semana", local(2026, 12, 28), local(2027, 1, 4)),
        ("mês passado", local(2026, 12, 1), local(2027, 1, 1)),
        ("este mês", local(2027, 1, 1), local(2027, 2, 1)),
        ("em dezembro", local(2026, 12, 1), local(2027, 1, 1)),
        ("em janeiro", local(2027, 1, 1), local(2027, 2, 1)),
        ("25/12", local(2026, 12, 25), local(2026, 12, 26)),
        ("dia 31", local(2026, 12, 31), local(2027, 1, 1)),
        ("anteontem", local(2026, 12, 31), local(2027, 1, 1)),
    ];
    for (text, start, end) in cases {
        assert_eq!(bounds_at(text, new_year()), (start, end), "{text:?}");
    }
}

#[test]
fn last_days_reach_back_into_last_year() {
    let expected = (local(2026, 12, 29), new_year());
    assert_eq!(bounds_at("últimos 5 dias", new_year()), expected);
}

#[test]
fn accents_case_and_spacing_do_not_matter() {
    let cases = [
        ("mes passado", "mês passado"),
        ("MÊS PASSADO", "mês passado"),
        ("desde terca", "desde terça"),
        ("desde Terça-Feira", "desde terça"),
        ("em marco", "em março"),
        ("ultimos   7\tdias", "últimos 7 dias"),
    ];
    for (typed, canonical) in cases {
        let canonical = span_at(canonical, now());
        assert_eq!(span_at(typed, now()), canonical, "{typed:?}");
    }
}

#[test]
fn fold_strips_accents_and_collapses_space() {
    let folded = fold("  Mês   PASSADO, anteontem é terça ");
    assert_eq!(folded, "mes passado, anteontem e terca");
}

#[test]
fn longest_phrase_wins() {
    let cases = [
        ("anteontem", "day_before_yesterday"),
        ("the day before yesterday", "day_before_yesterday"),
        ("no dia 21/09", "2026-09-21"),
    ];
    for (text, expected) in cases {
        assert_eq!(label(text), expected, "{text:?}");
    }
}

#[test]
fn no_span() {
    let cases = [
        "o que o João disse sobre o deploy?",
        "what did Bea say about the release",
        "o evento de setembro",
        "may I ask something",
        "31/02",
        "2026-13-01",
        "dia 0",
        "últimos 0 dias",
        &format!("last {} days", MAX_DAYS + 1),
        "https://x.io/a/12/10/b",
        "versão 1.2.3",
        "quanto custa 1/2 ETH",
        "o que o João disse sobre 1/2 ETH",
        "vote 3/4 of the quorum",
        "score 10/10",
        "the 1/1 meeting",
        "em 1/2 ETH",
        "hoje e ontem",
        "desde segunda até quarta",
        "em 21/09 até 23/09",
        "entre 21/09 e 23/09",
        "21/09 to 23/09",
        "o que ele disse até ontem",
    ];
    for text in cases {
        assert_eq!(parse_span(text, now(), SAO_PAULO), None, "{text:?}");
    }
}

#[test]
fn a_cued_date_still_reads() {
    let cases = [
        ("o que o João disse em 21/09?", "2026-09-21"),
        ("what did Bea say on 21/09", "2026-09-21"),
        ("since the 21/09", "since:2026-09-21"),
        ("21/09, o que ela disse?", "2026-09-21"),
        ("o que ela disse 21/09/2025", "2025-09-21"),
    ];
    for (text, expected) in cases {
        assert_eq!(label(text), expected, "{text:?}");
    }
}

#[test]
fn one_span_named_more_than_once_is_kept() {
    let cases = [
        ("o que ela disse ontem à tarde?", "yesterday"),
        ("ontem, sim, ontem", "yesterday"),
        ("semana passada, não esta semana", "last_week"),
    ];
    for (text, expected) in cases {
        assert_eq!(label(text), expected, "{text:?}");
    }
}

/// The same words at a distant "now" resolve against that now.
#[test]
fn it_reads_no_clock_of_its_own() {
    let long_ago = at((2020, 2, 29), 12, 0);
    let yesterday = (local(2020, 2, 28), local(2020, 2, 29));
    assert_eq!(bounds_at("ontem", long_ago), yesterday);
}

/// Sao Paulo once started summer time at midnight, so that day began at 01:00.
#[test]
fn a_day_whose_midnight_was_skipped_starts_when_it_did() {
    let (start, end) = bounds_at("ontem", at((2018, 11, 5), 12, 0));
    assert_eq!(start, Utc.with_ymd_and_hms(2018, 11, 4, 3, 0, 0).unwrap());
    assert_eq!(end - start, TimeDelta::hours(23));
}
