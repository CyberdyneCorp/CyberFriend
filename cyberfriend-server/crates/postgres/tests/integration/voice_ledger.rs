//! The voice-question ledger: both caps, the opt-out, and one step for the check and the charge.
use chrono::NaiveDate;
use cyberfriend_core::{
    app::{
        optout::OptOutRegistry,
        voice::{Reservation, VoiceLedger, VoiceLimits},
    },
    domain::identity::PersonRef,
};
use cyberfriend_postgres::{
    media_postgres::PostgresVoiceLedger, retention_sql::PostgresRetentionStore,
};
use futures_util::future::join_all;

use super::support::TestDatabase;

const ANA: i64 = 2001;
const BEA: i64 = 2002;
const CAPS: VoiceLimits = VoiceLimits {
    person_monthly_seconds: 100,
    overall_monthly_seconds: 150,
    max_seconds: 0,
    max_bytes: 0,
};

fn month(number: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, number, 1).unwrap()
}

struct Ledger {
    db: TestDatabase,
    ledger: PostgresVoiceLedger,
}

impl Ledger {
    async fn new() -> Self {
        let db = TestDatabase::new().await;
        let ledger = PostgresVoiceLedger::new(db.pool());
        Self { db, ledger }
    }

    async fn reserve(&self, person: i64, seconds: i64) -> Reservation {
        self.reserve_in(9, person, seconds, CAPS).await
    }

    async fn reserve_in(
        &self,
        number: u32,
        person: i64,
        seconds: i64,
        caps: VoiceLimits,
    ) -> Reservation {
        let person = PersonRef::new("discord", person);
        self.ledger
            .reserve(&person, seconds, month(number), &caps)
            .await
            .unwrap()
    }

    /// The seconds of September.
    async fn charged(&self) -> i64 {
        self.db
            .value("SELECT COALESCE(SUM(seconds), 0) FROM media_usage WHERE month = '2026-09-01'")
            .await
    }
}

#[tokio::test]
async fn a_first_question_creates_the_person_and_charges_them() {
    let ledger = Ledger::new().await;
    for _ in 0..2 {
        assert_eq!(ledger.reserve(ANA, 30).await, Reservation::Granted);
    }
    assert_eq!(ledger.charged().await, 60);
    assert_eq!(ledger.db.count("person").await, 1);
}

#[tokio::test]
async fn the_person_cap_refuses_without_charging() {
    let ledger = Ledger::new().await;
    assert_eq!(ledger.reserve(ANA, 90).await, Reservation::Granted);
    assert_eq!(ledger.reserve(ANA, 11).await, Reservation::PersonCap);
    assert_eq!(ledger.reserve(ANA, 10).await, Reservation::Granted);
    assert_eq!(ledger.charged().await, 100);
}

#[tokio::test]
async fn the_monthly_cap_counts_everybody() {
    let ledger = Ledger::new().await;
    assert_eq!(ledger.reserve(ANA, 100).await, Reservation::Granted);
    assert_eq!(ledger.reserve(BEA, 51).await, Reservation::MonthlyCap);
    assert_eq!(ledger.reserve(BEA, 50).await, Reservation::Granted);
    assert_eq!(ledger.charged().await, 150);
}

#[tokio::test]
async fn channel_transcription_counts_for_the_month_but_not_the_person() {
    let ledger = Ledger::new().await;
    assert_eq!(ledger.reserve(ANA, 1).await, Reservation::Granted);
    ledger
        .db
        .run(
            "INSERT INTO media_usage (person_id, month, purpose, seconds) \
             SELECT person_id, '2026-09-01', 'channel', 120 FROM person_platform_id",
        )
        .await;
    // Her own questions: 1 of 100. The month: 121 of 150.
    assert_eq!(ledger.reserve(ANA, 30).await, Reservation::MonthlyCap);
    assert_eq!(ledger.reserve(ANA, 29).await, Reservation::Granted);
}

#[tokio::test]
async fn a_new_month_starts_from_zero() {
    let ledger = Ledger::new().await;
    for number in [9, 10] {
        let reserved = ledger.reserve_in(number, ANA, 100, CAPS).await;
        assert_eq!(reserved, Reservation::Granted, "{number}");
    }
}

#[tokio::test]
async fn an_opted_out_person_is_never_charged() {
    let ledger = Ledger::new().await;
    PostgresRetentionStore::new(ledger.db.pool())
        .record_opt_out(&PersonRef::new("discord", ANA), "asked")
        .await
        .unwrap();
    assert_eq!(ledger.reserve(ANA, 10).await, Reservation::OptedOut);
    assert_eq!(ledger.charged().await, 0);
}

#[tokio::test]
async fn deleting_the_person_deletes_their_usage() {
    let ledger = Ledger::new().await;
    assert_eq!(ledger.reserve(ANA, 10).await, Reservation::Granted);
    ledger
        .db
        .run("DELETE FROM person_platform_id; DELETE FROM person")
        .await;
    assert_eq!(ledger.charged().await, 0);
}

/// The check and the charge are one step: twenty notes at once still fit the cap.
#[tokio::test]
async fn concurrent_charges_cannot_overrun_a_cap() {
    let ledger = Ledger::new().await;
    assert_eq!(ledger.reserve(ANA, 1).await, Reservation::Granted);
    let tight = VoiceLimits {
        person_monthly_seconds: 61,
        overall_monthly_seconds: 1000,
        ..CAPS
    };
    let answers = join_all((0..20).map(|_| ledger.reserve_in(9, ANA, 10, tight))).await;
    let granted = answers.iter().filter(|a| **a == Reservation::Granted);
    assert_eq!(granted.count(), 6);
    assert_eq!(ledger.charged().await, 61);
}
