//! Voice questions in a direct message, through the assembled bot.
//!
//! The CDN and the transcription are hosts that each scenario scripts, and neither answers by default.
//! So "no host was reached" is shown twice: by the hosts of the turn, and because any other request
//! fails it.
//!
//! The spoken question is one that `said_by` types, so what is checked is that a voice message takes
//! exactly the typed path: the route, its Portuguese header, the citation, and the transcript that is
//! remembered as the question.
use std::collections::BTreeSet;

use cyberfriend_adapters::{discord::formatting::split_message, http::Response};
use cyberfriend_core::{
    app::{
        language::Language,
        voice::{VoiceRefusal, voice_reply},
    },
    testing::audio::{dense_ogg_opus, ogg_opus},
};

use crate::{
    chain::client,
    harness::{
        Deployment, E2EBot, GENERAL,
        discord::attachment,
        process::utc,
        web::{CDN_HOST, MEDIA_HOST, bytes, transcription},
    },
};

const CDN_URL: &str = "https://cdn.discordapp.com/attachments/1/2/voice-message.ogg?ex=6&is=7&hm=8";
const SPOKEN: &str = "o que o Leo disse sobre o deploy semana passada?";
const IN_WEEK: &str = "the deploy is scheduled for friday night";
const MARS: &str = "o que aconteceu com o foguete da equipe de marte?";
const DISABLED_PT: &str = "Perguntas por áudio não estão habilitadas aqui, então não ouvi esse áudio. \
                           Por favor, digite sua pergunta.";

/// Voice questions on, and one minute a month for each person.
async fn voice_bot() -> E2EBot {
    let changes = [
        ("VOICE_QUESTIONS_ENABLED", "true"),
        ("MEDIA_API_KEY", "e2e-media"),
        ("VOICE_PERSON_MONTHLY_MINUTES", "1"),
    ];
    Deployment::with(&changes).start().await
}

/// The CDN serves three seconds of audio, which are heard as `words`.
fn speak(bot: &E2EBot, words: &'static str) {
    bot.web.script(CDN_HOST, bytes(ogg_opus(3)));
    bot.web.script(MEDIA_HOST, transcription(words));
}

fn hosts(hosts: &[&str]) -> BTreeSet<String> {
    hosts.iter().map(|host| (*host).to_owned()).collect()
}

fn english(refusal: VoiceRefusal) -> String {
    voice_reply(refusal, Language::English, 120)
}

async fn usage_seconds(bot: &E2EBot) -> i64 {
    bot.database()
        .value("SELECT COALESCE(SUM(seconds), 0)::bigint FROM media_usage")
        .await
}

#[tokio::test]
async fn a_portuguese_voice_question_is_answered_as_if_typed() {
    let bot = voice_bot().await;
    let (leo, bea) = (bot.person("Leo").await, bot.person("Bea").await);
    // 10:00 in Sao Paulo, last week.
    let said = [(leo.id, "Leo", IN_WEEK, utc(2026, 8, 27, 13, 0))];
    bot.seed_conversation(GENERAL, &said).await;
    speak(&bot, SPOKEN);
    let dm = bot.dm(&bea);

    let turn = dm.say_voice(&[attachment(CDN_URL, Some(4.2))]).await;

    assert_eq!(turn.hosts, hosts(&[CDN_HOST, MEDIA_HOST]));
    let heard = format!("-# \u{1f3a4} \"{SPOKEN}\"\n");
    assert!(
        turn.sent[0].content.starts_with(&heard),
        "{}",
        turn.sent[0].content
    );
    turn.assert_says(&["-# O que Leo disse sobre o deploy", IN_WEEK]);
    let asked = bot.web.sent_to(MEDIA_HOST);
    assert_eq!(asked.len(), 1);
    let holds = |part: &[u8]| asked[0].body.windows(part.len()).any(|bytes| bytes == part);
    assert!(holds(&ogg_opus(3)) && holds(b"gpt-4o-mini-transcribe"));
    assert_eq!(asked[0].headers["authorization"], "Bearer e2e-media");
    // The transcript is remembered as the question. The audio is nowhere.
    let remembered = dm.memory_turns().await;
    assert_eq!(remembered, [SPOKEN]);
    assert_eq!(usage_seconds(&bot).await, 5);
}

#[tokio::test]
async fn switched_off_a_voice_note_gets_one_reply_and_reaches_no_host() {
    let bot = E2EBot::start().await;
    let (ana, bea) = (bot.person("Ana").await, bot.person("Bea").await);
    let dm = bot.dm(&ana);
    dm.say("fale comigo em português").await;

    let turn = dm.say_voice(&[attachment(CDN_URL, Some(6.5))]).await;

    assert!(turn.hosts.is_empty());
    turn.assert_no_reasoning();
    assert_eq!(turn.text(), DISABLED_PT);
    turn.assert_portuguese();

    let hers = bot
        .dm(&bea)
        .say_voice(&[attachment(CDN_URL, Some(6.5))])
        .await;
    assert_eq!(hers.text(), english(VoiceRefusal::Disabled));
    assert!(hers.hosts.is_empty());
}

#[tokio::test]
async fn over_the_personal_cap_nothing_is_downloaded_or_sent() {
    let bot = voice_bot().await;
    speak(&bot, MARS);
    let ana = bot.person("Ana").await;
    let dm = bot.dm(&ana);

    let answered = dm.say_voice(&[attachment(CDN_URL, Some(40.0))]).await;
    answered.assert_says(&["Não encontrei nada sobre isso nas mensagens que você pode ver."]);
    answered.assert_portuguese();

    let refused = dm.say_voice(&[attachment(CDN_URL, Some(30.0))]).await;

    assert!(refused.hosts.is_empty());
    assert_eq!(bot.web.sent_to(MEDIA_HOST).len(), 1);
    assert_eq!(refused.text(), english(VoiceRefusal::PersonCap));
    assert_eq!(usage_seconds(&bot).await, 40);
}

#[tokio::test]
async fn a_url_off_the_discord_cdn_is_never_fetched() {
    let bot = voice_bot().await;
    speak(&bot, SPOKEN);
    bot.web.script("evil.example", bytes(ogg_opus(3)));
    let ana = bot.person("Ana").await;

    let elsewhere = attachment(
        "https://evil.example/attachments/voice-message.ogg",
        Some(6.5),
    );
    let turn = bot.dm(&ana).say_voice(&[elsewhere]).await;

    assert!(turn.hosts.is_empty());
    assert_eq!(turn.text(), english(VoiceRefusal::Unsupported));
    assert_eq!(usage_seconds(&bot).await, 0);
}

/// What downloads in production follows none either: `adapters` tests that against a real server.
#[tokio::test]
async fn a_cdn_redirect_is_not_followed() {
    let bot = voice_bot().await;
    speak(&bot, SPOKEN);
    let redirect = client(|_| {
        let mut response = Response::new(302, "");
        response.headers.insert(
            "location",
            "https://evil.example/voice.ogg".parse().unwrap(),
        );
        Ok(response)
    });
    bot.web.script(CDN_HOST, redirect);
    bot.web.script("evil.example", bytes(ogg_opus(3)));
    let ana = bot.person("Ana").await;

    let turn = bot
        .dm(&ana)
        .say_voice(&[attachment(CDN_URL, Some(4.2))])
        .await;

    assert_eq!(turn.hosts, hosts(&[CDN_HOST]));
    assert_eq!(turn.text(), english(VoiceRefusal::Unheard));
}

#[tokio::test]
async fn audio_longer_than_it_declared_is_never_sent() {
    let bot = voice_bot().await;
    speak(&bot, SPOKEN);
    // A modified client declares one second for forty minutes of audio.
    bot.web.script(CDN_HOST, bytes(dense_ogg_opus(2400)));
    let ana = bot.person("Ana").await;

    let turn = bot
        .dm(&ana)
        .say_voice(&[attachment(CDN_URL, Some(1.0))])
        .await;

    assert_eq!(turn.hosts, hosts(&[CDN_HOST]));
    assert_eq!(turn.text(), english(VoiceRefusal::TooLong));
    turn.assert_says(&["up to 120 seconds"]);
    assert_eq!(usage_seconds(&bot).await, 1);
}

#[tokio::test]
async fn a_voice_note_in_a_channel_is_not_heard() {
    let bot = voice_bot().await;
    speak(&bot, SPOKEN);
    let ana = bot.person("Ana").await;

    let turn = bot
        .channel(GENERAL, &ana)
        .say_voice(&[attachment(CDN_URL, Some(6.5))])
        .await;

    assert!(turn.hosts.is_empty());
    let described = bot
        .process
        .stack
        .capabilities
        .describe(Language::English, false);
    assert_eq!(turn.text(), split_message(&described).join("\n"));
    turn.assert_says(&["voice message"]);
    assert_eq!(usage_seconds(&bot).await, 0);
}

#[tokio::test]
async fn a_rate_limited_asker_is_refused_before_anything_is_fetched() {
    const LIMITED: &str = "You've hit your question limit";
    let bot = voice_bot().await;
    speak(&bot, SPOKEN);
    let ana = bot.person("Ana").await;
    let dm = bot.dm(&ana);
    let mut asked = 0;
    while !dm.say("what can you do?").await.text().contains(LIMITED) {
        asked += 1;
        assert!(asked <= 100, "there is no limit");
    }

    let turn = dm.say_voice(&[attachment(CDN_URL, Some(6.5))]).await;

    assert!(turn.hosts.is_empty());
    turn.assert_says(&[LIMITED]);
    assert_eq!(usage_seconds(&bot).await, 0);
}
