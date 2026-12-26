//! Voice questions: a voice message sent to the bot in a DM, heard as typed text.
//!
//! The recording is somebody's voice, which is personal data in a way their typed words are not, and
//! it leaves the process for a transcription endpoint. So the order below is the design, and each
//! step can only refuse:
//!
//! 1. The attachment is checked from its metadata alone: exactly one, declared `audio/ogg`, a
//!    Discord CDN URL, under the byte limit and any duration it declares.
//! 2. The person and the month are checked (opted out, over their own monthly minutes, or over the
//!    deployment's) and the minutes are charged in the same transaction, by the duration the clip
//!    declares, or the whole limit when it declares none. A download that then fails is not refunded,
//!    because the cap is the ceiling on the bill, not an estimate of it.
//! 3. Only then is the audio downloaded, bounded, and its real length counted from its Opus packets.
//!    The declared duration is the uploading client's word, so audio longer than the limit, or than
//!    what was charged, is refused here, before it is sent.
//! 4. The transcript is the question. The audio is discarded and never stored; the transcript goes
//!    where typed text goes, and nowhere else.
//!
//! Every refusal has one fixed reply: a person who sent a voice note is owed an answer in words, not
//! silence.
use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use chrono::{Datelike, NaiveDate};
use url::Url;

use super::{
    clock::{Clock, system_clock},
    documents::ports::ContentFetcher,
    language::Language,
    ogg_opus::opus_seconds,
};
use crate::{domain::identity::PersonRef, pytext};

/// Declared types a voice question may have: a Discord voice message, Opus in Ogg.
///
/// Only a format whose real length can be counted from its bytes is heard, since the caps rest on
/// that count.
pub const AUDIO_TYPES: [&str; 1] = ["audio/ogg"];

/// The only hosts audio is fetched from.
///
/// A closed set rather than "whatever URL the attachment names": the URL is in a payload the bot did
/// not write, and fetching it would let a message point the process at any host it can reach.
pub const DISCORD_CDN_HOSTS: [&str; 2] = ["cdn.discordapp.com", "media.discordapp.net"];

/// How much of the transcript is quoted back above the answer.
pub const HEARD_CHARS: usize = 200;

/// The longest transcript asked as a question: Discord's own bound on a typed message.
pub const MAX_TRANSCRIPT_CHARS: usize = 4000;

/// Why a voice question was not heard. Each has one fixed reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VoiceRefusal {
    Disabled,
    OneAtATime,
    Unsupported,
    TooLong,
    OptedOut,
    PersonCap,
    MonthlyCap,
    Unheard,
}

impl VoiceRefusal {
    pub const ALL: [Self; 8] = [
        Self::Disabled,
        Self::OneAtATime,
        Self::Unsupported,
        Self::TooLong,
        Self::OptedOut,
        Self::PersonCap,
        Self::MonthlyCap,
        Self::Unheard,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::OneAtATime => "one_at_a_time",
            Self::Unsupported => "unsupported",
            Self::TooLong => "too_long",
            Self::OptedOut => "opted_out",
            Self::PersonCap => "person_cap",
            Self::MonthlyCap => "monthly_cap",
            Self::Unheard => "unheard",
        }
    }
}

/// What the usage ledger said to charging a voice question's minutes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Reservation {
    Granted,
    OptedOut,
    PersonCap,
    MonthlyCap,
}

impl Reservation {
    fn refusal(self) -> Option<VoiceRefusal> {
        match self {
            Self::Granted => None,
            Self::OptedOut => Some(VoiceRefusal::OptedOut),
            Self::PersonCap => Some(VoiceRefusal::PersonCap),
            Self::MonthlyCap => Some(VoiceRefusal::MonthlyCap),
        }
    }
}

/// One attachment, as the platform described it. Nothing here is verified.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VoiceClip {
    pub url: String,
    pub content_type: String,
    pub size: usize,
    pub duration_seconds: Option<f64>,
    pub filename: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoiceLimits {
    pub max_seconds: i64,
    pub max_bytes: usize,
    pub person_monthly_seconds: i64,
    pub overall_monthly_seconds: i64,
}

/// A transcript, or the reason there is none.
pub type Heard = Result<String, VoiceRefusal>;

/// The endpoint did not return a transcript.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct TranscriptionFailed(pub String);

#[async_trait]
pub trait Transcriber: Send + Sync {
    /// The words spoken.
    async fn transcribe(
        &self,
        audio: Vec<u8>,
        media_type: &str,
        filename: &str,
    ) -> Result<String, TranscriptionFailed>;
}

#[async_trait]
pub trait VoiceLedger: Send + Sync {
    /// Charges `seconds` to `person` for `month` if the opt-out and both caps allow.
    ///
    /// One transaction: the check and the charge cannot be separated, so two voice notes arriving
    /// together cannot both fit under the last minute.
    async fn reserve(
        &self,
        person: &PersonRef,
        seconds: i64,
        month: NaiveDate,
        limits: &VoiceLimits,
    ) -> anyhow::Result<Reservation>;
}

/// The media type without parameters, lowercased: `audio/ogg; codecs=opus` is `audio/ogg`.
pub fn declared_type(content_type: Option<&str>) -> String {
    let whole = content_type.unwrap_or_default();
    let (bare, _) = whole.split_once(';').unwrap_or((whole, ""));
    pytext::strip(bare).to_lowercase()
}

pub fn is_audio(content_type: Option<&str>) -> bool {
    declared_type(content_type).starts_with("audio/")
}

pub fn from_discord_cdn(url: &str) -> bool {
    Url::parse(url).is_ok_and(|url| {
        let host = url.host_str().unwrap_or_default();
        url.scheme() == "https" && DISCORD_CDN_HOSTS.contains(&host)
    })
}

/// The one clip to hear, or a refusal from metadata alone, before anything is charged or fetched.
pub fn check_clips<'a>(
    clips: &'a [VoiceClip],
    limits: &VoiceLimits,
) -> Result<&'a VoiceClip, VoiceRefusal> {
    let [clip] = clips else {
        return Err(VoiceRefusal::OneAtATime);
    };
    if !AUDIO_TYPES.contains(&clip.content_type.as_str()) || !from_discord_cdn(&clip.url) {
        return Err(VoiceRefusal::Unsupported);
    }
    let declared = clip.duration_seconds.unwrap_or_default();
    if clip.size > limits.max_bytes || declared > limits.max_seconds as f64 {
        return Err(VoiceRefusal::TooLong);
    }
    Ok(clip)
}

/// What a clip costs against the caps: its declared duration, rounded up.
///
/// A clip that declares none is charged the whole limit, so an unknown length can never slip under a
/// cap it would not fit. Either way the audio is held to this after download.
pub fn charged_seconds(clip: &VoiceClip, limits: &VoiceLimits) -> i64 {
    let declared = clip.duration_seconds;
    declared.map_or(limits.max_seconds, |seconds| (seconds.ceil() as i64).max(1))
}

/// Refuses audio that is not Ogg Opus, or is longer than the limit or the charge.
///
/// A client that declared one second for ten minutes of audio is refused here, before anything is
/// sent, having been charged the one second it claimed.
pub fn measured_refusal(audio: &[u8], charged: i64, limits: &VoiceLimits) -> Option<VoiceRefusal> {
    match opus_seconds(audio) {
        None => Some(VoiceRefusal::Unheard),
        Some(seconds) if seconds > limits.max_seconds as f64 => Some(VoiceRefusal::TooLong),
        Some(seconds) if seconds > charged as f64 => Some(VoiceRefusal::Unheard),
        Some(_) => None,
    }
}

/// The calendar month a charge belongs to, as its first day.
pub fn month_of(date: NaiveDate) -> NaiveDate {
    date.with_day(1).expect("every month has a first day")
}

/// The transcript on one line, cut at a word boundary with an ellipsis.
pub fn heard_excerpt(transcript: &str) -> String {
    let flat = pytext::collapse(transcript);
    if pytext::len(&flat) <= HEARD_CHARS {
        return flat;
    }
    let cut = pytext::head(&flat, HEARD_CHARS - 1);
    let spaced = cut.rsplit_once(' ').map_or(cut, |(words, _)| words);
    let kept = if pytext::len(spaced) >= HEARD_CHARS / 2 {
        spaced
    } else {
        cut
    };
    format!("{}…", kept.trim_end_matches([' ', ',', '.', ';', ':']))
}

/// Turns one voice attachment into the text of a question, or a refusal.
pub struct VoiceQuestions {
    transcriber: Arc<dyn Transcriber>,
    fetcher: Arc<dyn ContentFetcher>,
    ledger: Arc<dyn VoiceLedger>,
    limits: VoiceLimits,
    fetch_timeout: Duration,
    clock: Clock,
}

impl VoiceQuestions {
    pub fn new(
        transcriber: Arc<dyn Transcriber>,
        fetcher: Arc<dyn ContentFetcher>,
        ledger: Arc<dyn VoiceLedger>,
        limits: VoiceLimits,
        fetch_timeout: Duration,
    ) -> Self {
        Self {
            transcriber,
            fetcher,
            ledger,
            limits,
            fetch_timeout,
            clock: system_clock(),
        }
    }

    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    pub fn limits(&self) -> &VoiceLimits {
        &self.limits
    }

    /// The outer error is the fetcher's; every expected failure is a refusal.
    pub async fn hear(&self, person: &PersonRef, clips: &[VoiceClip]) -> anyhow::Result<Heard> {
        let (clip, seconds) = match self.admit(person, clips).await {
            Ok(admitted) => admitted,
            Err(refusal) => return Ok(Err(refusal)),
        };
        self.transcribe(clip, seconds).await
    }

    /// The clip to hear and the seconds charged for it.
    async fn admit<'a>(
        &self,
        person: &PersonRef,
        clips: &'a [VoiceClip],
    ) -> Result<(&'a VoiceClip, i64), VoiceRefusal> {
        let clip = check_clips(clips, &self.limits).inspect_err(log_refusal)?;
        let seconds = charged_seconds(clip, &self.limits);
        let month = month_of((self.clock)().date_naive());
        let ledger = &self.ledger;
        match ledger.reserve(person, seconds, month, &self.limits).await {
            Ok(reservation) => match reservation.refusal() {
                None => Ok((clip, seconds)),
                Some(refusal) => Err(refusal).inspect_err(log_refusal),
            },
            Err(error) => {
                // Fail closed: without a ledger there is no cap, and nothing is sent.
                tracing::error!(?error, "voice.ledger_failed");
                Err(VoiceRefusal::Unheard)
            }
        }
    }

    async fn transcribe(&self, clip: &VoiceClip, seconds: i64) -> anyhow::Result<Heard> {
        let (fetcher, max_bytes) = (&self.fetcher, self.limits.max_bytes);
        let audio = fetcher
            .fetch(&clip.url, max_bytes, self.fetch_timeout)
            .await?;
        let Some(audio) = audio else {
            tracing::info!(fetched = false, "voice.unreadable");
            return Ok(Err(VoiceRefusal::Unheard));
        };
        if let Some(refusal) = measured_refusal(&audio, seconds, &self.limits) {
            let reason = refusal.as_str();
            tracing::info!(reason, charged = seconds, "voice.refused_after_download");
            return Ok(Err(refusal));
        }
        let transcriber = &self.transcriber;
        let heard = transcriber.transcribe(audio, &clip.content_type, &clip.filename);
        let text = match heard.await {
            Ok(text) => text,
            Err(error) => {
                tracing::warn!(%error, "voice.transcription_failed");
                return Ok(Err(VoiceRefusal::Unheard));
            }
        };
        let transcript = pytext::collapse(&text);
        let chars = pytext::len(&transcript);
        // The length only, never the words: the transcript is the question.
        tracing::info!(seconds, chars, "voice.heard");
        Ok(match chars {
            0 => Err(VoiceRefusal::Unheard),
            1..=MAX_TRANSCRIPT_CHARS => Ok(transcript),
            _ => Err(VoiceRefusal::TooLong),
        })
    }
}

fn log_refusal(refusal: &VoiceRefusal) {
    tracing::info!(reason = refusal.as_str(), "voice.refused");
}

/// The reply in English and in Portuguese, before the limit is filled in.
///
/// No wording says more than the refusal itself: the per-person and server caps are told apart
/// because the person can act on the difference, and nothing else is.
fn replies(refusal: VoiceRefusal) -> (&'static str, &'static str) {
    match refusal {
        VoiceRefusal::Disabled => (
            "Voice questions aren't enabled here, so I didn't listen to that. Please type your \
             question.",
            "Perguntas por áudio não estão habilitadas aqui, então não ouvi esse áudio. Por \
             favor, digite sua pergunta.",
        ),
        VoiceRefusal::OneAtATime => (
            "Please send me one voice message at a time, with nothing else attached.",
            "Por favor, me mande um áudio por vez, sem outros anexos.",
        ),
        VoiceRefusal::Unsupported => (
            "I can't listen to that kind of file. Send me a Discord voice message, or type \
             your question.",
            "Não consigo ouvir esse tipo de arquivo. Me mande uma mensagem de voz do Discord, \
             ou digite sua pergunta.",
        ),
        VoiceRefusal::TooLong => (
            "That audio is too long for me: a voice question can be up to {seconds} seconds. \
             Send a shorter one, or type your question.",
            "Esse áudio é longo demais para mim: uma pergunta por áudio pode ter até {seconds} \
             segundos. Mande um mais curto, ou digite sua pergunta.",
        ),
        VoiceRefusal::OptedOut => (
            "You've opted out of having your data processed, so I don't transcribe your voice. \
             Please type your question.",
            "Você optou por não ter seus dados processados, então não transcrevo sua voz. Por \
             favor, digite sua pergunta.",
        ),
        VoiceRefusal::PersonCap => (
            "You've used all of your voice questions for this month. Please type your \
             question; voice comes back next month.",
            "Você já usou todas as suas perguntas por áudio deste mês. Por favor, digite sua \
             pergunta; o áudio volta no mês que vem.",
        ),
        VoiceRefusal::MonthlyCap => (
            "Voice questions have reached this server's limit for the month. Please type your \
             question.",
            "As perguntas por áudio atingiram o limite deste servidor no mês. Por favor, \
             digite sua pergunta.",
        ),
        VoiceRefusal::Unheard => (
            "I couldn't understand the audio. Please try again, or type your question.",
            "Não consegui entender o áudio. Por favor, tente de novo ou digite sua pergunta.",
        ),
    }
}

/// The fixed reply, in Portuguese for a Portuguese speaker, else English.
pub fn voice_reply(refusal: VoiceRefusal, language: Language, max_seconds: i64) -> String {
    let (english, portuguese) = replies(refusal);
    let reply = match language {
        Language::Portuguese => portuguese,
        Language::English | Language::Unknown => english,
    };
    reply.replace("{seconds}", &max_seconds.to_string())
}
