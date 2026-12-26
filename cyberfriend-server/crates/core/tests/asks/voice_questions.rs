//! Voice questions: what is refused before anything is charged, fetched or sent.
//!
//! The order is the privacy argument, so most of these check that a later step never ran: a clip
//! refused by its metadata never reaches the ledger, a clip the ledger refuses is never downloaded,
//! and bytes that are not the audio they claimed are never sent to the transcriber.
use std::{sync::Arc, time::Duration};

use anyhow::Context;
use async_trait::async_trait;
use chrono::{NaiveDate, TimeZone, Utc};
use cyberfriend_core::{
    app::{
        clock::fixed_clock,
        documents::ports::ContentFetcher,
        language::{Language, detect},
        voice::{
            AUDIO_TYPES, HEARD_CHARS, Heard, MAX_TRANSCRIPT_CHARS, Reservation, Transcriber,
            TranscriptionFailed, VoiceClip, VoiceLedger, VoiceLimits, VoiceQuestions, VoiceRefusal,
            charged_seconds, check_clips, declared_type, from_discord_cdn, heard_excerpt,
            measured_refusal, month_of, voice_reply,
        },
    },
    domain::identity::PersonRef,
    testing::{
        Shared,
        audio::{dense_ogg_opus, ogg_opus},
    },
};

const CDN: &str = "https://cdn.discordapp.com/attachments/1/2/voice-message.ogg?ex=1&is=2&hm=3";
const LIMITS: VoiceLimits = VoiceLimits {
    max_seconds: 120,
    max_bytes: 10_000_000,
    person_monthly_seconds: 3600,
    overall_monthly_seconds: 90_000,
};

fn ana() -> PersonRef {
    PersonRef::new("discord", 4242)
}

fn day(month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, month, day).unwrap()
}

fn clip() -> VoiceClip {
    VoiceClip {
        url: CDN.into(),
        content_type: "audio/ogg".into(),
        size: 40_000,
        duration_seconds: Some(7.2),
        filename: String::new(),
    }
}

fn lasting(duration_seconds: Option<f64>) -> VoiceClip {
    VoiceClip {
        duration_seconds,
        ..clip()
    }
}

/// The refusal from one clip's metadata, if any.
fn refused(clip: VoiceClip) -> Option<VoiceRefusal> {
    check_clips(&[clip], &LIMITS).err()
}

// --- metadata checks --------------------------------------------------------

#[test]
fn a_discord_voice_note_passes_the_metadata_checks() {
    assert_eq!(refused(clip()), None);
}

#[test]
fn exactly_one_attachment_is_heard() {
    for count in [0, 2] {
        let refusal = check_clips(&vec![clip(); count], &LIMITS).unwrap_err();
        assert_eq!(refusal, VoiceRefusal::OneAtATime, "{count}");
    }
}

fn typed(content_type: &str) -> VoiceClip {
    VoiceClip {
        content_type: content_type.into(),
        ..clip()
    }
}

#[test]
fn every_allowlisted_type_is_accepted() {
    for media in AUDIO_TYPES {
        assert_eq!(refused(typed(media)), None, "{media}");
    }
}

#[test]
fn a_type_off_the_allowlist_is_refused() {
    for media in [
        "audio/mpeg",
        "audio/mp4",
        "audio/wav",
        "audio/webm",
        "audio/flac",
        "video/mp4",
        "image/png",
        "",
    ] {
        let refusal = refused(typed(media));
        assert_eq!(refusal, Some(VoiceRefusal::Unsupported), "{media:?}");
    }
}

#[test]
fn only_the_discord_cdn_over_https_is_accepted() {
    for url in [
        "https://evil.example/voice.ogg",
        "http://cdn.discordapp.com/attachments/1/2/v.ogg",
        "https://cdn.discordapp.com.evil.example/v.ogg",
        "https://user@evil.example/cdn.discordapp.com/v.ogg",
        "file:///etc/passwd",
        // Read as another host by one parser and as the CDN by another.
        r"https://evil.example\@cdn.discordapp.com/v.ogg",
    ] {
        assert!(!from_discord_cdn(url), "{url}");
        let elsewhere = VoiceClip {
            url: url.into(),
            ..clip()
        };
        let refusal = refused(elsewhere);
        assert_eq!(refusal, Some(VoiceRefusal::Unsupported), "{url}");
    }
}

#[test]
fn both_cdn_hosts_are_accepted() {
    assert!(from_discord_cdn(CDN));
    let media = "https://media.discordapp.net/attachments/1/2/a.mp3";
    assert!(from_discord_cdn(media));
}

#[test]
fn over_the_duration_or_byte_limit_is_too_long() {
    let heavy = VoiceClip {
        size: 10_000_001,
        ..clip()
    };
    assert_eq!(refused(lasting(Some(120.5))), Some(VoiceRefusal::TooLong));
    assert_eq!(refused(heavy), Some(VoiceRefusal::TooLong));
    assert_eq!(refused(lasting(Some(120.0))), None);
}

#[test]
fn the_declared_type_drops_parameters_and_case() {
    assert_eq!(declared_type(Some("Audio/OGG; codecs=opus")), "audio/ogg");
    assert_eq!(declared_type(None), "");
}

// --- cap arithmetic ---------------------------------------------------------

#[test]
fn a_clip_is_charged_its_duration_rounded_up() {
    for (seconds, charge) in [(7.2, 8), (0.1, 1), (60.0, 60)] {
        assert_eq!(charged_seconds(&lasting(Some(seconds)), &LIMITS), charge);
    }
}

#[test]
fn a_clip_with_no_duration_is_charged_the_whole_limit() {
    assert_eq!(charged_seconds(&lasting(None), &LIMITS), LIMITS.max_seconds);
}

#[test]
fn a_charge_belongs_to_its_calendar_month() {
    assert_eq!(month_of(day(9, 30)), day(9, 1));
    assert_eq!(month_of(day(10, 1)), day(10, 1));
}

// --- the measured length ----------------------------------------------------

#[test]
fn audio_within_the_charge_and_the_limit_passes() {
    assert_eq!(measured_refusal(&ogg_opus(7), 8, &LIMITS), None);
    assert_eq!(measured_refusal(&ogg_opus(120), 120, &LIMITS), None);
}

#[test]
fn audio_longer_than_the_limit_is_too_long_whatever_was_declared() {
    let refusal = measured_refusal(&dense_ogg_opus(2400), LIMITS.max_seconds, &LIMITS);
    assert_eq!(refusal, Some(VoiceRefusal::TooLong));
}

#[test]
fn audio_longer_than_it_declared_is_not_heard() {
    let refusal = measured_refusal(&ogg_opus(60), 2, &LIMITS);
    assert_eq!(refusal, Some(VoiceRefusal::Unheard));
}

#[test]
fn anything_but_ogg_opus_is_not_heard() {
    for (start, zeros) in [
        (&b"%PDF-1.7 not audio"[..], 0),
        (b"OggS\x00\x02", 64),
        (b"ID3\x04\x00", 20),
        (b"RIFF\x24\x00\x00\x00WAVEfmt ", 20),
    ] {
        let data = [start, &vec![0; zeros]].concat();
        let refusal = measured_refusal(&data, 120, &LIMITS);
        assert_eq!(refusal, Some(VoiceRefusal::Unheard), "{start:?}");
    }
}

// --- the service ------------------------------------------------------------

/// `None` is a database that is down.
struct Ledger {
    answer: Option<Reservation>,
    calls: Shared<Vec<(PersonRef, i64, NaiveDate)>>,
}

#[async_trait]
impl VoiceLedger for Ledger {
    async fn reserve(
        &self,
        person: &PersonRef,
        seconds: i64,
        month: NaiveDate,
        _limits: &VoiceLimits,
    ) -> anyhow::Result<Reservation> {
        self.calls.lock().push((person.clone(), seconds, month));
        self.answer.context("database down")
    }
}

struct Fetcher {
    data: Option<Vec<u8>>,
    calls: Shared<Vec<(String, usize)>>,
}

#[async_trait]
impl ContentFetcher for Fetcher {
    async fn fetch(
        &self,
        url: &str,
        max_bytes: usize,
        _timeout: Duration,
    ) -> anyhow::Result<Option<Vec<u8>>> {
        self.calls.lock().push((url.into(), max_bytes));
        Ok(self.data.clone())
    }
}

/// `None` is an endpoint that fails.
struct Endpoint {
    text: Option<String>,
    sent: Shared<Vec<(Vec<u8>, String)>>,
}

#[async_trait]
impl Transcriber for Endpoint {
    async fn transcribe(
        &self,
        audio: Vec<u8>,
        media_type: &str,
        _filename: &str,
    ) -> Result<String, TranscriptionFailed> {
        self.sent.lock().push((audio, media_type.into()));
        let failed = || TranscriptionFailed("status 500".into());
        self.text.clone().ok_or_else(failed)
    }
}

struct Voice {
    ledger: Arc<Ledger>,
    fetcher: Arc<Fetcher>,
    transcriber: Arc<Endpoint>,
    service: VoiceQuestions,
}

impl Voice {
    fn new(answer: Option<Reservation>, data: Option<Vec<u8>>, text: Option<&str>) -> Self {
        let ledger = Arc::new(Ledger {
            answer,
            calls: Shared::default(),
        });
        let fetcher = Arc::new(Fetcher {
            data,
            calls: Shared::default(),
        });
        let transcriber = Arc::new(Endpoint {
            text: text.map(str::to_owned),
            sent: Shared::default(),
        });
        let now = Utc.with_ymd_and_hms(2026, 9, 17, 23, 59, 0).unwrap();
        let service = VoiceQuestions::new(
            transcriber.clone(),
            fetcher.clone(),
            ledger.clone(),
            LIMITS,
            Duration::from_secs(5),
        );
        Self {
            ledger,
            fetcher,
            transcriber,
            service: service.with_clock(fixed_clock(now)),
        }
    }

    fn fetching(data: Vec<u8>) -> Self {
        Self::new(Some(Reservation::Granted), Some(data), Some("hello"))
    }

    fn saying(text: &str) -> Self {
        Self::new(Some(Reservation::Granted), Some(ogg_opus(7)), Some(text))
    }

    fn reserving(answer: Option<Reservation>) -> Self {
        Self::new(answer, Some(ogg_opus(7)), Some("hello"))
    }

    async fn hear(&self, clip: VoiceClip) -> Heard {
        self.service.hear(&ana(), &[clip]).await.unwrap()
    }

    fn assert_nothing_fetched(&self) {
        assert!(self.fetcher.calls.get().is_empty());
        self.assert_nothing_sent();
    }

    fn assert_nothing_sent(&self) {
        assert!(self.transcriber.sent.get().is_empty());
    }
}

#[tokio::test]
async fn a_voice_note_is_charged_fetched_and_transcribed() {
    let voice = Voice::saying("o que decidimos sobre o deploy?");

    let heard = voice.hear(clip()).await;

    assert_eq!(heard.unwrap(), "o que decidimos sobre o deploy?");
    assert_eq!(voice.ledger.calls.get(), [(ana(), 8, day(9, 1))]);
    let fetched = [(CDN.to_owned(), LIMITS.max_bytes)];
    assert_eq!(voice.fetcher.calls.get(), fetched);
    let sent = [(ogg_opus(7), "audio/ogg".to_owned())];
    assert_eq!(voice.transcriber.sent.get(), sent);
}

#[tokio::test]
async fn a_metadata_refusal_charges_and_fetches_nothing() {
    let voice = Voice::saying("hello");
    let elsewhere = VoiceClip {
        url: "https://evil.example/a.ogg".into(),
        ..clip()
    };
    assert_eq!(voice.hear(elsewhere).await, Err(VoiceRefusal::Unsupported));
    assert!(voice.ledger.calls.get().is_empty());
    voice.assert_nothing_fetched();
}

#[tokio::test]
async fn a_ledger_refusal_downloads_nothing() {
    for (answer, refusal) in [
        (Reservation::OptedOut, VoiceRefusal::OptedOut),
        (Reservation::PersonCap, VoiceRefusal::PersonCap),
        (Reservation::MonthlyCap, VoiceRefusal::MonthlyCap),
    ] {
        let voice = Voice::reserving(Some(answer));
        assert_eq!(voice.hear(clip()).await, Err(refusal));
        voice.assert_nothing_fetched();
    }
}

#[tokio::test]
async fn a_failing_ledger_fails_closed() {
    let voice = Voice::reserving(None);
    assert_eq!(voice.hear(clip()).await, Err(VoiceRefusal::Unheard));
    voice.assert_nothing_fetched();
}

#[tokio::test]
async fn bytes_that_are_not_the_claimed_audio_are_never_sent() {
    let voice = Voice::fetching(b"%PDF-1.7 not audio".to_vec());
    assert_eq!(voice.hear(clip()).await, Err(VoiceRefusal::Unheard));
    voice.assert_nothing_sent();
}

/// A modified client declares one second for forty minutes of audio.
#[tokio::test]
async fn audio_longer_than_it_declared_is_never_sent() {
    let voice = Voice::fetching(dense_ogg_opus(2400));
    let heard = voice.hear(lasting(Some(1.0))).await;
    assert_eq!(heard, Err(VoiceRefusal::TooLong));
    assert_eq!(voice.ledger.calls.get(), [(ana(), 1, day(9, 1))]);
    voice.assert_nothing_sent();
}

#[tokio::test]
async fn an_upload_with_no_duration_is_held_to_the_limit_it_was_charged() {
    let voice = Voice::fetching(ogg_opus(121));
    let heard = voice.hear(lasting(None)).await;
    assert_eq!(heard, Err(VoiceRefusal::TooLong));
    let charged = (ana(), LIMITS.max_seconds, day(9, 1));
    assert_eq!(voice.ledger.calls.get(), [charged]);
    voice.assert_nothing_sent();
}

#[tokio::test]
async fn a_transcript_longer_than_a_typed_message_is_not_asked() {
    let voice = Voice::saying(&"palavra ".repeat(MAX_TRANSCRIPT_CHARS / 8 + 1));
    assert_eq!(voice.hear(clip()).await, Err(VoiceRefusal::TooLong));
}

#[tokio::test]
async fn every_later_failure_is_one_reply_and_never_an_exception() {
    for (fetched, said) in [
        (None, Some("x")),
        (Some(ogg_opus(7)), None),
        (Some(ogg_opus(7)), Some("   \n ")),
        (Some(ogg_opus(7)), Some("")),
    ] {
        let voice = Voice::new(Some(Reservation::Granted), fetched, said);
        let heard = voice.hear(clip()).await;
        assert_eq!(heard, Err(VoiceRefusal::Unheard), "{said:?}");
    }
}

#[tokio::test]
async fn the_transcript_is_flattened_to_one_line() {
    let voice = Voice::saying("  what did\nwe   decide?  ");
    assert_eq!(voice.hear(clip()).await.unwrap(), "what did we decide?");
}

// --- replies ----------------------------------------------------------------

#[test]
fn every_refusal_has_a_reply_in_each_language() {
    for refusal in VoiceRefusal::ALL {
        for language in [Language::English, Language::Portuguese] {
            let reply = voice_reply(refusal, language, 120);
            assert_eq!(detect(&reply), language, "{reply}");
            assert!(!reply.contains('{'), "{reply}");
        }
    }
}

#[test]
fn an_unknown_language_is_answered_in_english() {
    let unknown = voice_reply(VoiceRefusal::Unheard, Language::Unknown, 0);
    let english = voice_reply(VoiceRefusal::Unheard, Language::English, 0);
    assert_eq!(unknown, english);
}

#[test]
fn the_length_limit_is_named_in_the_reply() {
    let reply = voice_reply(VoiceRefusal::TooLong, Language::Portuguese, 90);
    assert!(reply.contains("90"), "{reply}");
}

/// The line it is quoted on is the Discord adapter's.
#[test]
fn a_long_transcript_is_quoted_up_to_a_word_boundary() {
    let excerpt = heard_excerpt(&"palavra ".repeat(60));
    assert!(excerpt.ends_with("palavra…"), "{excerpt}");
    assert!(excerpt.chars().count() <= HEARD_CHARS);
    assert_eq!(heard_excerpt(" what\nnow? "), "what now?");
}
