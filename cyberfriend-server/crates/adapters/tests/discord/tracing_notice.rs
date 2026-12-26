//! The one-time "your questions are recorded" notice, and the capabilities line.
//!
//! Shown on a person's first traced reply per notice version, in their language, after the answer and
//! its sources; never to an opted-out person, never on a reply that is not traced, and never as part
//! of the answer that is remembered.
use std::{collections::BTreeSet, sync::Arc};

use async_trait::async_trait;
use chrono::{DateTime, TimeZone as _, Utc};
use cyberfriend_adapters::discord::{
    acl::{DiscordAclResolver, DiscordAudienceResolver, GuildSource},
    rendering::render_answer,
};
use cyberfriend_core::{
    app::{
        ask::{AskOptions, AskRequest, AskService},
        conversation::{ConversationSummariser, Conversations, MemoryPolicy},
        disclosure::ScopedAnswer,
        facts::PersonalFactsService,
        language::Language,
        limits::RateLimiter,
        self_description::Capabilities,
        tracing_notice::{NOTICE_VERSION, TracingNotice},
    },
    domain::identity::Channels,
    ports::{
        answers::{Answer, AnswerService, Citation, Question},
        facts::{FactKind, FactStore as _, PersonalFact},
    },
    testing::{
        fact_store::FakeFactStore, memory_store::FakeMemoryStore, reasoning::RecordingModel,
        tracing_notice_store::FakeNoticeStore,
    },
};

use crate::support::{Held, ch, guild, member, only_for, person, public, scope};

const GENERAL: i64 = 100;
const LEADERSHIP: i64 = 300;
const LEAD: i64 = 1;

const EN_NOTICE: &str = "**Note:** Your questions and my answers are recorded for up to 90 days, \
    and CyberFriend admins can read them. Use `/privacy` to see how many are kept or to delete \
    them.";
const PT_NOTICE: &str = "**Aviso:** Suas perguntas e minhas respostas ficam registradas por até \
    90 dias, e os administradores do CyberFriend podem lê-las. Use `/privacy` para ver quantas \
    estão guardadas ou apagá-las.";

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, 25, 12, 0, 0).unwrap()
}

/// Answers everything alike, from #general.
struct Replying;

#[async_trait]
impl AnswerService for Replying {
    async fn answer(&self, _question: &Question) -> anyhow::Result<Answer> {
        Ok(Answer {
            consulted_channels: Some([ch(GENERAL)].into()),
            ..Answer::new("here you go")
        })
    }
}

/// The front door over the permissions of a Discord server. The lead reads #leadership too.
fn front() -> AskService {
    let channels = vec![public(GENERAL), only_for(LEADERSHIP, &["lead"])];
    let guild = Held::new(guild(
        vec![member(LEAD, &["lead"]), member(3, &["staff"])],
        channels,
    ));
    let source = || GuildSource::plain(guild.provider());
    let indexed = || scope(&[GENERAL, LEADERSHIP]);
    let acl = Arc::new(DiscordAclResolver::new(source(), indexed()));
    let audiences = DiscordAudienceResolver::new(source(), indexed());
    AskService::new(
        acl,
        audiences,
        Arc::new(Replying),
        Arc::new(RateLimiter::default()),
    )
}

fn noticing(store: &Arc<FakeNoticeStore>, version: i32) -> AskService {
    let notice = TracingNotice::new(store.clone(), 90).with_version(version);
    front().with_tracing_notice(Arc::new(notice.with_clock(Arc::new(now))))
}

fn build() -> (AskService, Arc<FakeNoticeStore>) {
    let store = Arc::new(FakeNoticeStore::default());
    (noticing(&store, NOTICE_VERSION), store)
}

fn dm(text: &str) -> AskRequest {
    AskRequest {
        asker: person(LEAD),
        text: text.to_owned(),
        destination: None,
        location_id: LEAD,
    }
}

async fn reply(asks: &AskService, request: &AskRequest) -> ScopedAnswer {
    asks.ask(request, AskOptions::default())
        .await
        .unwrap()
        .scoped
        .unwrap()
}

async fn notice(asks: &AskService, text: &str) -> String {
    reply(asks, &dm(text)).await.notice
}

// --- shown once per version --------------------------------------------------

#[tokio::test]
async fn the_first_reply_carries_it_and_later_ones_do_not() {
    let (asks, store) = build();
    assert_eq!(notice(&asks, "what happened?").await, EN_NOTICE);
    assert_eq!(notice(&asks, "and then?").await, "");
    assert_eq!(
        store.told.get(),
        [(person(LEAD), (NOTICE_VERSION, now()))].into()
    );
}

#[tokio::test]
async fn a_new_version_is_shown_again_once() {
    let (asks, store) = build();
    notice(&asks, "what happened?").await;
    let newer = noticing(&store, NOTICE_VERSION + 1);
    assert_eq!(notice(&newer, "what happened?").await, EN_NOTICE);
    assert_eq!(notice(&newer, "what happened?").await, "");
}

#[tokio::test]
async fn a_channel_reply_carries_it_too() {
    let (asks, _) = build();
    let request = AskRequest {
        destination: Some(ch(GENERAL)),
        location_id: GENERAL,
        ..dm("what happened?")
    };
    assert_eq!(reply(&asks, &request).await.notice, EN_NOTICE);
}

#[tokio::test]
async fn in_portuguese_for_a_portuguese_question() {
    let (asks, _) = build();
    assert_eq!(
        notice(&asks, "o que aconteceu com o deploy?").await,
        PT_NOTICE
    );
}

/// No saved preferred language here, so the fallback is English.
#[tokio::test]
async fn a_message_with_no_language_gets_english() {
    let (asks, _) = build();
    assert_eq!(notice(&asks, "ok").await, EN_NOTICE);
}

/// Nothing to detect in "ok", so the person's saved language decides.
#[tokio::test]
async fn a_message_with_no_language_uses_the_saved_one() {
    let facts = Arc::new(FakeFactStore::default());
    let portuguese = PersonalFact::new(FactKind::PreferredLanguage, "pt").unwrap();
    facts.set_fact(&person(LEAD), &portuguese).await.unwrap();
    let (asks, _) = build();
    let asks = asks.with_facts(Arc::new(PersonalFactsService::new(facts)));
    assert_eq!(notice(&asks, "ok").await, PT_NOTICE);
}

// --- and only where it is true ------------------------------------------------

#[tokio::test]
async fn never_to_an_opted_out_person() {
    let opted_out = BTreeSet::from([person(LEAD)]);
    let store = Arc::new(FakeNoticeStore {
        opted_out,
        ..FakeNoticeStore::default()
    });
    assert_eq!(
        notice(&noticing(&store, NOTICE_VERSION), "what happened?").await,
        ""
    );
    assert!(store.told.get().is_empty());
}

/// A service without a notice shows none. That none is built with tracing off is composition's.
#[tokio::test]
async fn never_where_tracing_is_off() {
    assert_eq!(notice(&front(), "what happened?").await, "");
}

/// A typed slash command never reaches the answer path or its tracer.
#[tokio::test]
async fn not_on_a_reply_that_is_not_traced() {
    let (asks, store) = build();
    assert_eq!(notice(&asks, "/forget").await, "");
    assert!(store.told.get().is_empty());
}

/// Its delivery sends the answer alone, so claiming it there would lose it.
#[tokio::test]
async fn not_on_a_scheduled_run() {
    let (asks, store) = build();
    let unmetered = AskOptions {
        metered: false,
        ..AskOptions::default()
    };
    let outcome = asks.ask(&dm("what happened?"), unmetered).await.unwrap();
    assert_eq!(outcome.scoped.unwrap().notice, "");
    assert!(store.told.get().is_empty());
}

#[tokio::test]
async fn a_store_failure_costs_the_notice_not_the_answer() {
    let store = Arc::new(FakeNoticeStore {
        fail: true,
        ..FakeNoticeStore::default()
    });
    let scoped = reply(&noticing(&store, NOTICE_VERSION), &dm("what happened?")).await;
    assert_eq!((&*scoped.answer.text, &*scoped.notice), ("here you go", ""));
}

/// The notice rides beside the answer, so memory and the trace never hold it.
#[tokio::test]
async fn the_answer_itself_is_left_alone() {
    let (asks, _) = build();
    assert_eq!(
        reply(&asks, &dm("what happened?")).await.answer.text,
        "here you go"
    );
}

/// On the very reply that carries it, the stored turn is the answer alone.
#[tokio::test]
async fn the_remembered_turn_never_holds_it() {
    let memory = Arc::new(FakeMemoryStore::default());
    let model = Arc::<RecordingModel>::default();
    let summariser = ConversationSummariser::new(memory.clone(), model, MemoryPolicy::default());
    let conversations = Conversations::new(memory.clone(), summariser, None).unwrap();
    let (asks, _) = build();
    let asks = asks.with_conversations(Arc::new(conversations));
    assert_eq!(notice(&asks, "what happened?").await, EN_NOTICE);
    let answers: Vec<_> = memory
        .turns
        .get()
        .into_iter()
        .map(|kept| kept.row.answer)
        .collect();
    assert_eq!(answers, ["here you go"]);
}

// --- where Discord shows it --------------------------------------------------

fn scoped(answer: Answer, notice: &str) -> ScopedAnswer {
    ScopedAnswer {
        answer,
        withheld_from_audience: Channels::new(),
        notice: notice.to_owned(),
    }
}

#[test]
fn discord_shows_it_after_the_sources() {
    let citations = vec![Citation::corpus(
        ch(GENERAL),
        1,
        "Ana",
        "text",
        "https://discord.com/1",
    )];
    let answer = Answer {
        citations,
        ..Answer::new("the deploy was rolled back")
    };
    let rendered = render_answer(&scoped(answer, EN_NOTICE));
    assert!(rendered.starts_with("the deploy was rolled back"));
    assert!(rendered.ends_with(&format!("\n\n{EN_NOTICE}")));
    assert!(rendered.find("discord.com/1").unwrap() < rendered.find(EN_NOTICE).unwrap());
}

#[test]
fn discord_shows_nothing_extra_without_one() {
    assert_eq!(render_answer(&scoped(Answer::new("hello"), "")), "hello");
}

// --- the capabilities reply --------------------------------------------------

#[test]
fn the_capabilities_reply_states_it_where_tracing_is_on() {
    let traced = Capabilities {
        trace_retention_days: Some(90),
        ..Capabilities::default()
    };
    let cases = [
        (
            Language::English,
            "**Privacy**\n• Your questions and my answers are recorded for up to 90 days, and \
             CyberFriend admins can read them. Use `/privacy` to see how many are kept or to \
             delete them.",
        ),
        (
            Language::Portuguese,
            "**Privacidade**\n• Suas perguntas e minhas respostas ficam registradas por até 90 \
             dias, e os administradores do CyberFriend podem lê-las. Use `/privacy` para ver \
             quantas estão guardadas ou apagá-las.",
        ),
    ];
    for (language, expected) in cases {
        let described = traced.describe(language, true);
        assert!(
            described.split("\n\n").any(|section| section == expected),
            "{described}"
        );
    }
}

/// What the settings turn into is composition's; this is what each value says.
#[test]
fn the_capabilities_reply_says_nothing_of_it_where_tracing_is_off() {
    let described = |trace_retention_days| {
        let capabilities = Capabilities {
            trace_retention_days,
            ..Capabilities::default()
        };
        capabilities.describe(Language::English, false)
    };
    assert!(!described(None).contains("recorded"));
    assert!(described(Some(30)).contains("recorded for up to 30 days"));
}
