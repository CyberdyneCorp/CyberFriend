//! Conversation memory as the ask path uses it: keyed, checked again, condensed, erased.
//!
//! These drive [`AskService`] over a store that applies the rule the SQL does, so what is checked is
//! the part a store cannot check: that the ask path reads with the right key, under the right view,
//! and writes the right provenance.
use std::{collections::BTreeSet, sync::Arc, time::Duration};

use async_trait::async_trait;
use chrono::TimeDelta;
use cyberfriend_core::{
    app::{
        ask::{AskOptions, AskOutcome, AskRequest, AskService, ForgetRequest},
        conversation::{
            ConversationSummariser, Conversations, MemoryPolicy, MemoryRetention, SUMMARY_SYSTEM,
        },
        disclosure::SUPPRESSED_ANSWER,
        limits::RateLimiter,
        reasoning::ports::{
            ChatModel, JsonCompletion, TextCompletion, ToolCompletion, ToolDefinition,
        },
    },
    domain::{
        audience::{Audience, DeliveryMode},
        identity::{ChannelRef, Channels, PersonRef, Viewer},
    },
    ports::{
        acl::{AclResolver, AudienceResolver},
        answers::{Answer, AnswerService, AskerProfile, AskerProfileResolver, Citation, Question},
        memory::{ConversationLocation, MemoryPurge, MemoryStore, Recollection, RememberedSummary},
    },
    testing::{
        Shared,
        acl_resolver::FakeAcl,
        builders::t0,
        memory_store::{FakeMemoryStore, Kept},
        reasoning::{RecordingModel, channel, channels},
    },
};
use serde_json::Value;
use tokio::sync::Semaphore;

const GENERAL: i64 = 100;
const LEADERSHIP: i64 = 300;
const LEAD: i64 = 1;
const STAFF: i64 = 3;
const DIGEST: &str = "they asked about the deploy freeze";

fn person(id: i64) -> PersonRef {
    PersonRef::new("discord", id)
}

/// Everybody reads #general; the lead reads #leadership too, until demoted.
struct Room(FakeAcl);

impl Room {
    fn new(lead_reads: &[i64]) -> Arc<Self> {
        let acl = FakeAcl::letting(&person(STAFF), [channel(GENERAL)]);
        acl.let_read(&person(LEAD), channels(lead_reads));
        Arc::new(Self(acl))
    }
}

#[async_trait]
impl AclResolver for Room {
    async fn resolve_viewer(&self, person: &PersonRef) -> anyhow::Result<Viewer> {
        self.0.resolve_viewer(person).await
    }
}

#[async_trait]
impl AudienceResolver for Room {
    async fn resolve_for_channel(&self, destination: &ChannelRef) -> anyhow::Result<Audience> {
        Ok(Audience {
            mode: DeliveryMode::PublicChannel,
            members: BTreeSet::from([person(LEAD), person(STAFF)]),
            readable_channels: channels(&[GENERAL]),
            destination: Some(destination.clone()),
        })
    }

    async fn resolve_private(&self, person: &PersonRef) -> anyhow::Result<Audience> {
        let viewer = self.0.resolve_viewer(person).await?;
        Ok(Audience::private(person.clone(), viewer.visible_channels))
    }
}

/// `bounds`: the recent turns kept verbatim, and how many there are before a summary is made.
pub fn conversations(
    store: &Arc<FakeMemoryStore>,
    model: Arc<dyn ChatModel>,
    bounds: (usize, usize),
) -> Arc<Conversations> {
    let policy = MemoryPolicy::new(bounds.0, bounds.1).unwrap();
    let summariser = ConversationSummariser::new(store.clone(), model, policy);
    Arc::new(Conversations::new(store.clone(), summariser, None).unwrap())
}

fn summary_model() -> Arc<RecordingModel> {
    Arc::new(RecordingModel {
        text: DIGEST.into(),
        ..RecordingModel::default()
    })
}

/// How an answer's text comes about.
#[derive(Clone, Copy)]
enum Says {
    TheQuestion,
    Exactly(&'static str),
    /// Repeats whatever memory it was shown, as a model resolving "that" would, while the evidence
    /// it retrieved this time is somewhere else.
    WhatItRemembers,
}

/// Answers from the audience's channels, and says what it consulted.
struct RecordingAnswers {
    seen: Shared<Vec<Question>>,
    says: Says,
    /// The channels consulted; `None` for every channel the audience reads.
    consulted: Option<Channels>,
    /// Whether the answer says what was consulted at all.
    declares: bool,
}

impl RecordingAnswers {
    fn new(says: Says, consulted: Option<Channels>) -> Arc<Self> {
        Arc::new(Self {
            seen: Shared::default(),
            says,
            consulted,
            declares: true,
        })
    }

    fn plain() -> Arc<Self> {
        Self::new(Says::TheQuestion, None)
    }

    fn consulting(ids: &[i64]) -> Arc<Self> {
        Self::new(Says::TheQuestion, Some(channels(ids)))
    }

    fn last(&self) -> Question {
        self.seen.lock().last().cloned().unwrap()
    }

    fn memory(&self, nth: usize) -> Recollection {
        self.seen.lock()[nth].memory.clone()
    }
}

#[async_trait]
impl AnswerService for RecordingAnswers {
    async fn answer(&self, question: &Question) -> anyhow::Result<Answer> {
        self.seen.lock().push(question.clone());
        let text = match self.says {
            Says::TheQuestion => format!("answer to {}", question.text),
            Says::Exactly(text) => text.into(),
            Says::WhatItRemembers => {
                let memory = &question.memory;
                let summaries = memory.summaries.iter().map(|s| s.text.as_str());
                let turns = memory.turns.iter().map(|t| t.answer.as_str());
                let shown: Vec<_> = summaries.chain(turns).collect();
                let shown = shown.join("; ");
                format!("about that ({shown}): #general only mentions a Friday lunch")
            }
        };
        let readable = question.audience.readable_channels.clone();
        let consulted = self.consulted.clone().unwrap_or(readable);
        let cited = consulted.iter().filter(|c| c.platform == "discord");
        let cite = |c: &ChannelRef| Citation::corpus(c.clone(), 1, "x", "y", "https://z");
        Ok(Answer {
            citations: cited.map(cite).collect(),
            consulted_channels: self.declares.then_some(consulted),
            ..Answer::new(text)
        })
    }
}

/// One deployment, over a store that outlives it.
struct Deployment {
    asks: AskService,
    memory: Arc<Conversations>,
}

impl Deployment {
    fn new(
        store: &Arc<FakeMemoryStore>,
        answers: &Arc<RecordingAnswers>,
        lead_reads: &[i64],
    ) -> Self {
        let memory = conversations(store, summary_model(), (2, 3));
        Self::remembering(memory, answers, lead_reads)
    }

    fn remembering(
        memory: Arc<Conversations>,
        answers: &Arc<RecordingAnswers>,
        lead_reads: &[i64],
    ) -> Self {
        let room = Room::new(lead_reads);
        let limiter = Arc::new(RateLimiter::default());
        let asks = AskService::new(room.clone(), room, answers.clone(), limiter);
        Self {
            asks: asks.with_conversations(memory.clone()),
            memory,
        }
    }

    async fn ask(&self, request: &AskRequest) -> AskOutcome {
        let asked = self.asks.ask(request, AskOptions::default()).await;
        asked.unwrap()
    }
}

const EVERYTHING: [i64; 2] = [GENERAL, LEADERSHIP];

fn plain() -> (Arc<FakeMemoryStore>, Arc<RecordingAnswers>, Deployment) {
    let (store, answers) = (Arc::default(), RecordingAnswers::plain());
    let deployment = Deployment::new(&store, &answers, &EVERYTHING);
    (store, answers, deployment)
}

fn in_general(who: i64, text: &str) -> AskRequest {
    AskRequest {
        asker: person(who),
        text: text.into(),
        destination: Some(channel(GENERAL)),
        location_id: GENERAL,
    }
}

/// In a DM that has, deliberately, the channel's id: the kind alone must keep them apart.
fn in_dm(who: i64, text: &str) -> AskRequest {
    AskRequest {
        destination: None,
        ..in_general(who, text)
    }
}

fn remembered(memory: &Recollection) -> Vec<&str> {
    memory.turns.iter().map(|t| t.question.as_str()).collect()
}

fn dm_location(who: i64) -> ConversationLocation {
    in_dm(who, "").location()
}

// --- keyed by person and location ---------------------------------------

#[tokio::test]
async fn a_follow_up_carries_the_askers_own_earlier_turn() {
    let (_, answers, bot) = plain();
    let first = "what did we decide about the deploy freeze?";
    bot.ask(&in_general(LEAD, first)).await;
    bot.ask(&in_general(LEAD, "and last month?")).await;

    let memory = answers.last().memory;
    assert_eq!(remembered(&memory), [first]);
    assert_eq!(memory.turns[0].answer, format!("answer to {first}"));
}

#[tokio::test]
async fn two_people_in_one_channel_never_share_a_conversation() {
    let (_, answers, bot) = plain();
    bot.ask(&in_general(LEAD, "lead's question")).await;
    bot.ask(&in_general(STAFF, "staff's question")).await;
    bot.ask(&in_general(STAFF, "staff's follow-up")).await;
    bot.ask(&in_general(LEAD, "lead's follow-up")).await;

    assert!(answers.memory(1).is_empty(), "inherited the lead's turn");
    assert_eq!(remembered(&answers.memory(2)), ["staff's question"]);
    assert_eq!(remembered(&answers.memory(3)), ["lead's question"]);
}

#[tokio::test]
async fn a_direct_message_never_informs_a_channel_answer() {
    let (_, answers, bot) = plain();
    bot.ask(&in_dm(LEAD, "something private")).await;
    bot.ask(&in_general(LEAD, "asked in the channel")).await;
    bot.ask(&in_dm(LEAD, "back in the DM")).await;

    assert!(answers.memory(1).is_empty());
    assert_eq!(remembered(&answers.memory(2)), ["something private"]);
}

/// Asked in #general, memory is judged by the asker narrowed to what the room can read.
#[tokio::test]
async fn the_recall_is_judged_by_what_the_room_can_read() {
    let (store, _, bot) = plain();
    bot.ask(&in_general(LEAD, "q")).await;

    let recalls = store.recalls.get();
    let (viewer, location, _) = recalls.last().unwrap();
    assert_eq!(viewer.person, person(LEAD));
    assert_eq!(viewer.visible_channels, channels(&[GENERAL]));
    let expected = ConversationLocation {
        platform: "discord".into(),
        platform_location_id: GENERAL,
        direct: false,
    };
    assert_eq!(*location, expected);
}

// --- provenance, and what is written ------------------------------------

#[tokio::test]
async fn a_turn_is_stored_with_its_answer_and_the_channels_it_drew_on() {
    let store = Arc::default();
    let answers = RecordingAnswers::consulting(&EVERYTHING);
    let bot = Deployment::new(&store, &answers, &EVERYTHING);
    bot.ask(&in_dm(LEAD, "what happened?")).await;

    let turns = store.turns.get();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].person, person(LEAD));
    assert_eq!(turns[0].row.answer, "answer to what happened?");
    assert_eq!(turns[0].row.source_channels, channels(&EVERYTHING));
}

#[tokio::test]
async fn an_answer_with_unknown_provenance_is_not_remembered() {
    let store = Arc::default();
    let answers = Arc::new(RecordingAnswers {
        seen: Shared::default(),
        says: Says::Exactly("from somewhere"),
        consulted: Some(Channels::new()),
        declares: false,
    });
    let bot = Deployment::new(&store, &answers, &EVERYTHING);
    assert!(bot.ask(&in_general(LEAD, "q")).await.answered());
    assert!(store.turns.lock().is_empty());
}

/// The unsuppressed text must not come back later as memory, and the channel it drew on must still
/// count against the turn.
#[tokio::test]
async fn a_suppressed_reply_is_remembered_as_what_was_delivered() {
    let store = Arc::default();
    let leaky = Says::Exactly("the leadership offsite is cancelled");
    let answers = RecordingAnswers::new(leaky, Some(channels(&[LEADERSHIP])));
    let bot = Deployment::new(&store, &answers, &EVERYTHING);
    let outcome = bot.ask(&in_general(LEAD, "anything new?")).await;

    assert_eq!(outcome.scoped.unwrap().answer.text, SUPPRESSED_ANSWER);
    let turns = store.turns.get();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].row.answer, SUPPRESSED_ANSWER);
    assert_eq!(turns[0].row.source_channels, channels(&[LEADERSHIP]));
}

/// What the lead is shown of their DM once they can read only #general.
async fn recalled_after_demotion(store: &Arc<FakeMemoryStore>) -> Recollection {
    let answers = RecordingAnswers::consulting(&[]);
    let demoted = Deployment::new(store, &answers, &[GENERAL]);
    let request = in_dm(LEAD, "remind me what we discussed");
    demoted.ask(&request).await;
    answers.last().memory
}

#[tokio::test]
async fn a_turn_on_a_revoked_channel_is_not_recalled() {
    let store = Arc::default();
    let answers = RecordingAnswers::consulting(&[LEADERSHIP]);
    let bot = Deployment::new(&store, &answers, &EVERYTHING);
    bot.ask(&in_dm(LEAD, "what did leadership decide?")).await;
    assert!(recalled_after_demotion(&store).await.is_empty());
}

const LAYOFF: &str = "leadership decided to lay off Carol on Friday";

fn mentions_layoff(memory: &Recollection) -> bool {
    let summaries = memory.summaries.iter().map(|s| &s.text);
    let mut texts = summaries.chain(memory.turns.iter().map(|t| &t.answer));
    texts.any(|text| text.contains("Carol"))
}

/// Regression: a follow-up whose own evidence is #general, or the web, still restates the remembered
/// #leadership answer. Stored with only its own evidence, it came back after access was lost.
#[tokio::test]
async fn a_turn_restating_memory_inherits_the_memorys_channels() {
    let web = Channels::from([ChannelRef::new("web", 0)]);
    for consulted in [channels(&[GENERAL]), web] {
        let store = Arc::default();
        let first = RecordingAnswers::new(Says::Exactly(LAYOFF), Some(channels(&[LEADERSHIP])));
        let bot = Deployment::new(&store, &first, &EVERYTHING);
        bot.ask(&in_dm(LEAD, "what did leadership decide?")).await;

        let answers = RecordingAnswers::new(Says::WhatItRemembers, Some(consulted.clone()));
        let bot = Deployment::new(&store, &answers, &EVERYTHING);
        bot.ask(&in_dm(LEAD, "did #general talk about that?")).await;
        assert!(!answers.last().memory.turns.is_empty(), "{consulted:?}");
        let restated = store.turns.lock().last().cloned().unwrap().row;
        assert!(restated.answer.contains("Carol"), "{consulted:?}");
        let source = &restated.source_channels;
        assert!(source.contains(&channel(LEADERSHIP)), "{consulted:?}");

        let recalled = recalled_after_demotion(&store).await;
        assert!(!mentions_layoff(&recalled), "{consulted:?}");
    }
}

#[tokio::test]
async fn a_turn_restating_a_summary_inherits_what_the_summary_covered() {
    let store: Arc<FakeMemoryStore> = Arc::default();
    store.summaries.lock().push(Kept {
        person: person(LEAD),
        location: dm_location(LEAD),
        row: RememberedSummary {
            text: LAYOFF.into(),
            through_turn_id: 0,
            created_at: t0(),
            covered_channels: channels(&[LEADERSHIP]),
        },
    });
    let answers = RecordingAnswers::new(Says::WhatItRemembers, Some(channels(&[GENERAL])));
    let bot = Deployment::new(&store, &answers, &EVERYTHING);
    bot.ask(&in_dm(LEAD, "did #general talk about that?")).await;

    assert!(!answers.last().memory.summaries.is_empty());
    let restated = store.turns.lock().last().cloned().unwrap().row;
    assert_eq!(restated.source_channels, channels(&EVERYTHING));
    assert!(!mentions_layoff(&recalled_after_demotion(&store).await));
}

#[tokio::test]
async fn a_memory_store_that_fails_costs_context_not_the_answer() {
    let store = Arc::new(FakeMemoryStore {
        fail_recall: true,
        ..FakeMemoryStore::default()
    });
    let answers = RecordingAnswers::plain();
    let bot = Deployment::new(&store, &answers, &EVERYTHING);
    assert!(bot.ask(&in_general(LEAD, "q")).await.answered());
    assert!(answers.last().memory.is_empty());
}

// --- the asker's profile -------------------------------------------------

#[derive(Default)]
struct Profiles(Shared<Vec<PersonRef>>);

#[async_trait]
impl AskerProfileResolver for Profiles {
    async fn resolve_profile(&self, person: &PersonRef) -> Option<AskerProfile> {
        self.0.lock().push(person.clone());
        Some(AskerProfile {
            person: person.clone(),
            display_name: format!("member {}", person.platform_user_id),
            nickname: None,
            role_names: vec!["engineering".into()],
        })
    }
}

#[tokio::test]
async fn only_the_askers_own_profile_is_looked_up_and_attached() {
    let (_, answers, mut bot) = plain();
    let profiles = Arc::new(Profiles::default());
    bot.asks = bot.asks.with_profiles(profiles.clone());
    let first = in_general(LEAD, "what did I say about the migration?");
    bot.ask(&first).await;
    bot.ask(&in_general(STAFF, "and me?")).await;

    assert_eq!(profiles.0.get(), [person(LEAD), person(STAFF)]);
    let seen = answers.seen.get();
    let attached = seen
        .iter()
        .map(|q| &q.asker_profile.as_ref().unwrap().person);
    assert!(attached.eq(&[person(LEAD), person(STAFF)]));
}

// --- summarisation --------------------------------------------------------

#[tokio::test]
async fn a_long_conversation_is_summarised_keeping_the_recent_turns() {
    let store = Arc::default();
    let (model, answers) = (summary_model(), RecordingAnswers::plain());
    let memory = conversations(&store, model.clone(), (2, 3));
    let bot = Deployment::remembering(memory, &answers, &EVERYTHING);
    for n in 0..4 {
        bot.ask(&in_general(LEAD, &format!("question {n}"))).await;
    }
    bot.memory.drain().await;

    assert_eq!(store.questions(), ["question 2", "question 3"]);
    let summaries = store.summaries.get();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].row.text, DIGEST);
    // The union of what it replaced, computed from the rows, not supplied.
    assert_eq!(summaries[0].row.covered_channels, channels(&[GENERAL]));
    // The model saw the older turns, fenced, and was told they are data.
    assert_eq!(model.prompts.lock().len(), 1);
    let prompt = model.prompt();
    assert_eq!(prompt.system, *SUMMARY_SYSTEM);
    assert!(prompt.user.contains("question 0") && prompt.user.contains("question 1"));
    assert!(!prompt.user.contains("question 3"));
    assert!(prompt.user.starts_with("<<<MEMORY fence="));

    bot.ask(&in_general(LEAD, "question 4")).await;
    let shown = answers.last().memory.summaries;
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].text, DIGEST);
}

/// A cheap model that answers once it is let through, or fails.
struct SummaryModel(Option<Semaphore>);

#[async_trait]
impl ChatModel for SummaryModel {
    async fn complete_text(&self, _: &str, _: &str) -> anyhow::Result<TextCompletion> {
        let Some(gate) = &self.0 else {
            anyhow::bail!("cheap model down")
        };
        gate.acquire().await?.forget();
        Ok(TextCompletion {
            text: DIGEST.into(),
            ..TextCompletion::default()
        })
    }

    async fn complete_json(
        &self,
        _: &str,
        _: &str,
        _: &Value,
        _: &str,
    ) -> anyhow::Result<JsonCompletion> {
        panic!("the summariser writes prose")
    }

    async fn complete_with_tools(
        &self,
        _: &str,
        _: &str,
        _: &[ToolDefinition],
    ) -> anyhow::Result<ToolCompletion> {
        panic!("the summariser calls no tools")
    }
}

#[tokio::test(start_paused = true)]
async fn a_question_never_waits_on_summarisation() {
    let store = Arc::default();
    let model = Arc::new(SummaryModel(Some(Semaphore::new(0))));
    let memory = conversations(&store, model.clone(), (1, 2));
    let bot = Deployment::remembering(memory, &RecordingAnswers::plain(), &EVERYTHING);
    for n in 0..3 {
        bot.ask(&in_general(LEAD, &format!("q{n}"))).await;
    }
    // A summary is pending whose model has not answered; another question is answered anyway.
    let request = in_general(LEAD, "q3");
    let outcome = tokio::time::timeout(Duration::from_secs(1), bot.ask(&request)).await;
    assert!(outcome.unwrap().answered());
    assert!(store.summaries.lock().is_empty());

    model.0.as_ref().unwrap().add_permits(10);
    bot.memory.drain().await;
    assert_eq!(store.summaries.lock().len(), 1);
}

#[tokio::test]
async fn a_failing_summary_leaves_the_turns_in_place() {
    let store = Arc::default();
    let memory = conversations(&store, Arc::new(SummaryModel(None)), (1, 2));
    let bot = Deployment::remembering(memory, &RecordingAnswers::plain(), &EVERYTHING);
    for n in 0..3 {
        let request = in_general(LEAD, &format!("q{n}"));
        assert!(bot.ask(&request).await.answered());
    }
    bot.memory.drain().await;
    assert_eq!(store.turns.lock().len(), 3);
    assert!(store.summaries.lock().is_empty());
}

/// Unreadable turns are left out of the text but counted in provenance.
#[tokio::test]
async fn a_summary_does_not_contain_text_from_a_revoked_channel() {
    let store: Arc<FakeMemoryStore> = Arc::default();
    let here = dm_location(LEAD);
    let record = |question: String, answer: &'static str, id| {
        let (store, here) = (store.clone(), here.clone());
        async move {
            let (lead, source) = (person(LEAD), channels(&[id]));
            let recorded = store.record_turn(&lead, &here, &question, answer, &source);
            recorded.await.unwrap()
        }
    };
    record("secret one".into(), "about leadership", LEADERSHIP).await;
    for n in 0..3 {
        record(format!("open {n}"), "fine", GENERAL).await;
    }
    let model = summary_model();
    let policy = MemoryPolicy::new(1, 2).unwrap();
    let summariser = ConversationSummariser::new(store.clone(), model.clone(), policy);
    let demoted = Viewer {
        person: person(LEAD),
        visible_channels: channels(&[GENERAL]),
    };
    assert!(summariser.summarise(&demoted, &here).await.unwrap());

    assert_eq!(model.prompts.lock().len(), 1);
    let user = model.prompt().user;
    assert!(!user.contains("secret one") && !user.contains("about leadership"));
    let summaries = store.summaries.get();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].row.covered_channels, channels(&EVERYTHING));
    let recalled = store.recall(&demoted, &here, 10).await.unwrap();
    assert!(recalled.summaries.is_empty());
}

#[test]
fn the_bound_must_leave_something_older_to_summarise() {
    assert!(MemoryPolicy::new(6, 6).is_err());
}

// --- forgetting and retention ---------------------------------------------

async fn three_conversations(bot: &Deployment) {
    bot.ask(&in_general(LEAD, "channel question")).await;
    bot.ask(&in_dm(LEAD, "dm question")).await;
    bot.ask(&in_general(STAFF, "someone else's")).await;
}

fn forgetting(location: Option<ConversationLocation>) -> ForgetRequest {
    ForgetRequest {
        requester: person(LEAD),
        location,
    }
}

#[tokio::test]
async fn forget_here_erases_this_conversation_and_nothing_else() {
    let (store, answers, bot) = plain();
    three_conversations(&bot).await;

    let here = Some(in_general(LEAD, "").location());
    let purge = bot.asks.forget(&forgetting(here)).await.unwrap();
    let expected = MemoryPurge {
        turns: 1,
        summaries: 0,
    };
    assert_eq!(purge, Some(expected));
    assert_eq!(store.questions(), ["dm question", "someone else's"]);
    bot.ask(&in_general(LEAD, "and then?")).await;
    assert!(answers.last().memory.is_empty());
}

/// A scheduled question names the person as its place. Its answer arrives in the same direct
/// messages, so "this conversation" includes it.
#[tokio::test]
async fn forgetting_direct_messages_includes_what_was_asked_on_a_schedule() {
    let (store, _, bot) = plain();
    three_conversations(&bot).await;
    let scheduled = AskRequest {
        location_id: LEAD,
        ..in_dm(LEAD, "scheduled question")
    };
    bot.ask(&scheduled).await;
    let here = ConversationLocation {
        platform_location_id: 987,
        ..in_dm(LEAD, "").location()
    };
    let purge = bot.asks.forget(&forgetting(Some(here))).await.unwrap();
    assert!(purge.unwrap().turns >= 1);
    assert!(!store.questions().contains(&"scheduled question".to_owned()));
    assert!(store.questions().contains(&"channel question".to_owned()));
}

#[tokio::test]
async fn forget_everywhere_erases_only_the_requesters_history() {
    let (store, _, bot) = plain();
    three_conversations(&bot).await;
    let purge = bot.asks.forget(&forgetting(None)).await.unwrap();
    assert_eq!(purge.unwrap().turns, 2);
    assert_eq!(store.questions(), ["someone else's"]);
}

#[tokio::test]
async fn forget_without_memory_says_so_rather_than_succeeding() {
    let room = Room::new(&[GENERAL]);
    let limiter = Arc::new(RateLimiter::default());
    let asks = AskService::new(room.clone(), room, RecordingAnswers::plain(), limiter);
    assert_eq!(asks.forget(&forgetting(None)).await.unwrap(), None);
}

#[tokio::test]
async fn retention_deletes_what_is_past_the_window() {
    let store: Arc<FakeMemoryStore> = Arc::default();
    let here = in_general(LEAD, "").location();
    for (question, days) in [("old", 31), ("recent", 1)] {
        store.now.set(t0() - TimeDelta::days(days));
        let (lead, nowhere) = (person(LEAD), Channels::new());
        let recorded = store.record_turn(&lead, &here, question, "a", &nowhere);
        recorded.await.unwrap();
    }
    let retention = MemoryRetention::new(store.clone(), TimeDelta::days(30)).unwrap();
    assert_eq!(retention.sweep(t0()).await.unwrap().turns, 1);
    assert_eq!(store.questions(), ["recent"]);
}
