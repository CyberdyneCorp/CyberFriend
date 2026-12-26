//! `/privacy`: what each view shows and what it states.
//!
//! The channel view is rendered from `Inventory::summary()`, so no value of any kind can reach it;
//! the view in a direct message shows values.
use chrono::{DateTime, TimeZone as _, Utc};
use cyberfriend_adapters::discord::{
    outbound::Embed,
    privacy::{
        MESSAGE_EMBED_CHARS, MESSAGE_EMBEDS, Section, channel_sections, direct_sections,
        kept_section, pages,
    },
};
use cyberfriend_core::{
    app::{facts::DIRECT_ONLY_KINDS, language::Language, privacy::RetentionFacts},
    ports::{
        facts::FactKind,
        privacy::{
            ArchivedChannel, HeldAlert, HeldFact, HeldKey, HeldSuggestion, HeldTask, HeldToken,
            Inventory, MediaCounts, MemoryCounts, NotificationSetting,
        },
    },
    pytext,
};

use crate::support::ch;

const EN: Language = Language::English;
const PT: Language = Language::Portuguese;

const VALUES: [(FactKind, &str); 7] = [
    (FactKind::Email, "leo@example.com"),
    (FactKind::Phone, "+5521999990123"),
    (FactKind::HomeAddress, "Rua das Flores 12"),
    (FactKind::BirthDate, "1990-07-17"),
    (FactKind::FullName, "Leonardo Moreira"),
    (
        FactKind::EthWallet,
        "0xa11ce5d0c4f27b9e6308d1f5a2e4b7c96d0875e0",
    ),
    (FactKind::PreferredName, "Leo"),
];

const RETENTION: RetentionFacts = RetentionFacts {
    tracing: true,
    trace_retention_days: 90,
    memory_retention_days: 30,
    backup_retention_days: None,
};

fn day(year: i32, month: u32, day: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(year, month, day, 0, 0, 0).unwrap()
}

fn held(kind: FactKind, value: &str) -> HeldFact {
    HeldFact {
        kind,
        value: value.to_owned(),
    }
}

fn known() -> Inventory {
    Inventory {
        known: true,
        ..Inventory::default()
    }
}

fn inventory() -> Inventory {
    Inventory {
        platforms: vec!["discord".to_owned()],
        facts: VALUES
            .iter()
            .map(|(kind, value)| held(*kind, value))
            .collect(),
        memory: MemoryCounts {
            direct_turns: 3,
            direct_summaries: 1,
            channel_turns: 2,
            channel_summaries: 0,
        },
        recent_questions: vec!["when is the secret launch?".to_owned()],
        tasks: vec![HeldTask {
            id: 7,
            question: "any news on the treasury report?".to_owned(),
            interval_hours: 24,
            last_outcome: Some("nothing".to_owned()),
            disabled: false,
        }],
        alerts: vec![HeldAlert {
            id: 3,
            kind: "lp_range".to_owned(),
            chain: Some("base".to_owned()),
            address: Some("0xabcdef0000000000000000000000000000001234".to_owned()),
            asset: None,
        }],
        notifications: NotificationSetting {
            enabled: Some(false),
            queued: 2,
        },
        voice_seconds_this_month: 90,
        media: MediaCounts {
            by_kind: vec![("image".to_owned(), 2), ("voice".to_owned(), 1)],
            with_text: 1,
        },
        suggestions: vec![HeldSuggestion {
            id: 5,
            text: "weekly digest of decisions".to_owned(),
            status: "planned".to_owned(),
        }],
        tokens: vec![HeldToken {
            label: Some("laptop".to_owned()),
            issued_at: day(2026, 8, 1),
        }],
        keys: vec![HeldKey {
            service: "cyberwealth".to_owned(),
            last4: "Zq9x".to_owned(),
            connected_at: day(2026, 9, 20),
        }],
        archived: vec![ArchivedChannel {
            channel: ch(100),
            messages: 4,
        }],
        traces: 6,
        ..known()
    }
}

fn text(sections: &[Section], language: Language) -> String {
    let shown = |s: &Section| format!("{}\n{}", s.title, s.description(language));
    sections.iter().map(shown).collect::<Vec<_>>().join("\n")
}

fn in_channel(inventory: &Inventory, retention: &RetentionFacts) -> String {
    text(&channel_sections(&inventory.summary(), retention, EN), EN)
}

fn in_dm(inventory: &Inventory) -> String {
    text(&direct_sections(inventory, &RETENTION, EN).unwrap(), EN)
}

fn kept(retention: &RetentionFacts) -> String {
    text(&[kept_section(retention, EN)], EN)
}

fn says(shown: &str, expected: &[&str]) {
    for part in expected {
        assert!(shown.contains(part), "{part:?} is not in {shown}");
    }
}

fn never_says(shown: &str, unwanted: &[&str]) {
    for part in unwanted {
        assert!(!shown.contains(part), "{part:?} is in {shown}");
    }
}

// --- the channel view ---------------------------------------------------------------

#[test]
fn no_fact_value_reaches_the_channel_view() {
    let shown = in_channel(&inventory(), &RETENTION);
    never_says(&shown, &VALUES.map(|(_, value)| value));
    never_says(&shown, &["75e0"]);
    says(&shown, &["email address", "home address"]);
}

#[test]
fn direct_only_kinds_are_named_but_never_valued_in_a_channel() {
    for kind in DIRECT_ONLY_KINDS {
        let known_value = VALUES.iter().find(|(of, _)| *of == kind);
        let value = known_value.map_or("x@y.z", |(_, value)| value);
        let inventory = Inventory {
            facts: vec![held(kind, value)],
            ..known()
        };
        never_says(&in_channel(&inventory, &RETENTION), &[value]);
    }
}

#[test]
fn the_channel_view_counts_but_never_quotes() {
    let shown = in_channel(&inventory(), &RETENTION);
    let private = [
        "secret launch",
        "treasury report",
        "weekly digest",
        "laptop",
        "1234",
        "Zq9x",
    ];
    never_says(&shown, &private);
    says(
        &shown,
        &[
            "Connected app keys\n1.",
            "3 questions and answers in direct messages, 2 in server channels",
            "<#100>: 4 messages",
            "3 on your archived messages",
        ],
    );
}

// --- the DM view --------------------------------------------------------------------

#[test]
fn the_dm_view_shows_the_values() {
    says(
        &in_dm(&inventory()),
        &[
            "`leo@example.com`",
            "+5521999990123",
            "17 July 1990",
            "when is the secret launch?",
            "**7** - every 24h - any news on the treasury report? (found nothing)",
            "**3** - LP range - base `…1234`",
            "**#5** - planned - weekly digest of decisions",
            "laptop - created 2026-08-01",
            "cyberwealth: key ending `Zq9x`, connected 2026-09-20",
            "3 on your archived messages",
            "2 images, 1 voice notes; 1 of them transcribed or described.",
            "Direct messages about things asked of you: off.",
            "Waiting to be sent: 2.",
            "1.5 minutes of your audio transcribed this month.",
        ],
    );
}

/// One decimal at most, and a half rounds to even.
#[test]
fn voice_minutes_are_rounded_as_python_rounds_them() {
    let cases = [
        (0, "0"),
        (15, "0.2"),
        (45, "0.8"),
        (60, "1"),
        (90, "1.5"),
        (600, "10"),
    ];
    for (seconds, minutes) in cases {
        let inventory = Inventory {
            voice_seconds_this_month: seconds,
            ..known()
        };
        let expected = format!("\n{minutes} minutes of your audio");
        says(&in_dm(&inventory), &[&expected]);
    }
}

#[test]
fn an_empty_inventory_says_none_rather_than_nothing() {
    says(
        &in_dm(&Inventory::default()),
        &[
            "Personal details\nNone.",
            "on (you never changed it)",
            "No messages of yours are archived in channels you can read.",
        ],
    );
}

#[test]
fn an_opted_out_person_is_told_nothing_is_archived() {
    let shown = in_channel(
        &Inventory {
            archiving: false,
            ..known()
        },
        &RETENTION,
    );
    says(
        &shown,
        &["You've opted out: I don't archive, remember or trace anything you send."],
    );
}

// --- the statements ---------------------------------------------------------------

#[test]
fn trace_retention_and_admin_access_are_stated_from_settings() {
    let shown = in_channel(
        &inventory(),
        &RetentionFacts {
            trace_retention_days: 45,
            ..RETENTION
        },
    );
    says(
        &shown,
        &[
            "recorded for up to 45 days, and admins can read them",
            "Recorded now: at least 6 of your questions.",
        ],
    );
    never_says(&shown, &["90 days"]);
}

#[test]
fn without_tracing_nothing_is_claimed_recorded() {
    let shown = in_channel(
        &known(),
        &RetentionFacts {
            tracing: false,
            ..RETENTION
        },
    );
    says(
        &shown,
        &["I don't record your questions and answers in this deployment."],
    );
    never_says(&shown, &["Recorded now", "admins can read"]);
}

#[test]
fn no_backup_retention_setting_says_no_backups_are_kept() {
    let shown = kept(&RETENTION);
    says(&shown, &["No database backups are kept"]);
    never_says(&shown, &["age out"]);
}

#[test]
fn a_backup_retention_setting_is_the_period_stated() {
    let shown = kept(&RetentionFacts {
        backup_retention_days: Some(14),
        ..RETENTION
    });
    says(
        &shown,
        &["Database backups, until they age out after 14 days."],
    );
}

#[test]
fn the_kept_list_names_everything_that_survives_a_deletion() {
    let retention = RetentionFacts {
        memory_retention_days: 21,
        backup_retention_days: Some(7),
        ..RETENTION
    };
    says(
        &kept(&retention),
        &[
            "A minimal record of you",
            "admin change log",
            "Database backups",
            "CyberdyneAuth account",
            "Other people's messages that mention you",
            "Other people's remembered answers",
            "expire within 21 days",
            "Messages I already sent on Discord",
            "An anonymous total of voice minutes",
        ],
    );
}

/// The kept list is worded for erasure: the tombstone and the anonymous voice total, not the name and
/// per-person minutes an opt-out keeps.
#[test]
fn the_kept_list_describes_what_delete_everything_leaves() {
    let shown = kept(&RETENTION);
    says(
        &shown,
        &[
            "Your name and preferences are cleared",
            "An anonymous total of voice minutes",
        ],
    );
    never_says(
        &shown,
        &[
            "still under your record",
            "your name and your notification setting",
        ],
    );
}

#[test]
fn the_statements_are_in_portuguese_for_a_portuguese_caller() {
    let shown = text(
        &channel_sections(&inventory().summary(), &RETENTION, PT),
        PT,
    );
    says(
        &shown,
        &[
            "ficam registradas por até 90 dias, e os administradores podem lê-las",
            "Não são mantidos backups do banco de dados",
            "Mantido mesmo quando seus dados são apagados",
        ],
    );
    never_says(&shown, &["Kept even"]);
}

// --- fitting Discord's limits ------------------------------------------------------

#[test]
fn a_long_section_is_cut_and_says_how_much_was_left_out() {
    let line = |n| format!("**#{n}** - new - {}", "x".repeat(90));
    let description = Section::new("Suggestions", (0..100).map(line).collect()).description(EN);
    assert!(pytext::len(&description) <= 4096);
    assert!(description.ends_with("more.") && description.contains("…and"));
}

fn size(page: &[Embed]) -> usize {
    page.iter()
        .map(|e| pytext::len(&e.title) + pytext::len(&e.description))
        .sum()
}

#[test]
fn pages_respect_the_embed_limits() {
    let section = |n| Section::new(format!("S{n}"), vec!["y".repeat(1500)]);
    let split = pages(&(0..14).map(section).collect::<Vec<_>>(), EN);
    assert_eq!(split.iter().map(Vec::len).sum::<usize>(), 14);
    for page in split {
        assert!(page.len() <= MESSAGE_EMBEDS);
        assert!(size(&page) <= MESSAGE_EMBED_CHARS);
    }
}

#[test]
fn the_real_report_fits_one_message_per_page() {
    let sections = direct_sections(&inventory(), &RETENTION, PT).unwrap();
    for page in pages(&sections, PT) {
        assert!(page.len() <= MESSAGE_EMBEDS);
        assert!(size(&page) <= 6000);
    }
}
