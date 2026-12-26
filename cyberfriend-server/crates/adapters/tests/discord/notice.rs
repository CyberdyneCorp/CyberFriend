//! The private notice: telling the asker that a fuller answer exists.
//!
//! Retrieval is scoped to asker and audience before it runs, which makes a public answer safe and
//! leaves it no trace of what was never gathered. So something has to go and look, and that is
//! [`WithheldRetrieval`]. Two properties bound it. The public answer is the same whether or not
//! anything was withheld, or the room would read the difference. And the asker is told only about
//! channels they may read themselves: a notice about others is itself a disclosure.
//!
//! The permissions here are those of a real guild.
use std::sync::Arc;

use async_trait::async_trait;
use cyberfriend_adapters::discord::acl::{
    DiscordAclResolver, DiscordAudienceResolver, GuildSource,
};
use cyberfriend_core::{
    app::{
        ask::{AskOptions, AskRequest, AskService},
        disclosure::{ScopedAnswer, WithheldEvidenceProbe as _},
        limits::RateLimiter,
        reasoning::retrieval::WithheldRetrieval,
    },
    domain::{
        audience::{Audience, DeliveryMode},
        identity::{ChannelRef, Channels, Viewer},
        messages::Message,
        search::{PersonCandidate, RelevanceSource, SearchHit, SearchQuery},
    },
    ports::{
        answers::{Answer, AnswerService, Citation, Question},
        store::SearchBackend,
    },
    testing::Shared,
};

use crate::support::{Held, at, ch, guild, member, only_for, person, public, scope};

const GENERAL: i64 = 100;
const LEADERSHIP: i64 = 300;
const LEAD: i64 = 1;
const STAFF: i64 = 3;
const ANSWER: &str = "the deploy was rolled back at noon";

fn hit(window_id: i64, channel: i64, text: &str) -> SearchHit {
    SearchHit {
        window_id,
        channel: ch(channel),
        text: text.into(),
        starts_at: at(12, 0),
        ends_at: at(12, 0),
        score: 0.016,
        relevance_source: RelevanceSource::FusedRrf,
        message_ids: vec![window_id * 10],
        author_display: String::new(),
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Behavior {
    /// Filters as the WHERE clause of the real store does, so a test can say that the probe never
    /// saw a channel, and not that something dropped it later.
    #[default]
    Filters,
    IgnoresItsViewer,
    Fails,
}

#[derive(Default)]
struct FakeSearch {
    hits: Vec<SearchHit>,
    behavior: Behavior,
    viewers: Shared<Vec<Viewer>>,
}

impl FakeSearch {
    fn holding(hits: impl IntoIterator<Item = SearchHit>) -> Arc<Self> {
        Self::behaving(Behavior::Filters, hits)
    }

    fn behaving(behavior: Behavior, hits: impl IntoIterator<Item = SearchHit>) -> Arc<Self> {
        Arc::new(Self {
            hits: hits.into_iter().collect(),
            behavior,
            ..Self::default()
        })
    }
}

#[async_trait]
impl SearchBackend for FakeSearch {
    async fn search(&self, viewer: &Viewer, _: &SearchQuery) -> anyhow::Result<Vec<SearchHit>> {
        self.viewers.lock().push(viewer.clone());
        let fails = self.behavior == Behavior::Fails;
        anyhow::ensure!(!fails, "the database did not answer");
        let shown =
            |hit: &&SearchHit| self.behavior != Behavior::Filters || viewer.may_read(&hit.channel);
        Ok(self.hits.iter().filter(shown).cloned().collect())
    }

    async fn thread_context(&self, _: &Viewer, _: i64, _: usize) -> anyhow::Result<Vec<Message>> {
        Ok(Vec::new())
    }

    async fn list_channels(&self, _: &Viewer) -> anyhow::Result<Vec<ChannelRef>> {
        Ok(Vec::new())
    }

    async fn people_named(
        &self,
        _: &Viewer,
        _: &str,
        _: usize,
    ) -> anyhow::Result<Vec<PersonCandidate>> {
        Ok(Vec::new())
    }
}

/// Cites only what the audience may read, so the delivery guard has nothing to drop. If it had, the
/// notice would fire for the wrong reason.
struct CorrectlyScopedAnswers;

#[async_trait]
impl AnswerService for CorrectlyScopedAnswers {
    async fn answer(&self, question: &Question) -> anyhow::Result<Answer> {
        let cite = |channel: &ChannelRef| {
            let said = "the deploy was rolled back";
            Citation::corpus(
                channel.clone(),
                10,
                "someone",
                said,
                "https://discord.com/10",
            )
        };
        let readable = question.audience.readable_channels.iter();
        Ok(Answer {
            citations: readable.map(cite).collect(),
            ..Answer::new(ANSWER)
        })
    }
}

/// Everybody reads #general and only leads read #leadership.
fn without_probe() -> AskService {
    let members = vec![member(LEAD, &["lead"]), member(STAFF, &[])];
    let channels = vec![public(GENERAL), only_for(LEADERSHIP, &["lead"])];
    let held = Held::new(guild(members, channels));
    let source = || GuildSource::plain(held.provider());
    let indexed = || scope(&[GENERAL, LEADERSHIP]);
    AskService::new(
        Arc::new(DiscordAclResolver::new(source(), indexed())),
        DiscordAudienceResolver::new(source(), indexed()),
        Arc::new(CorrectlyScopedAnswers),
        Arc::new(RateLimiter::default()),
    )
}

fn build(search: &Arc<FakeSearch>) -> AskService {
    without_probe().with_withheld_probe(Arc::new(WithheldRetrieval::new(search.clone())))
}

fn leaderships() -> SearchHit {
    hit(2, LEADERSHIP, "the rollback was because of the incident")
}

/// Something relevant in the room, and something relevant outside it.
fn corpus() -> Arc<FakeSearch> {
    FakeSearch::holding([
        hit(1, GENERAL, "we rolled the deploy back at noon"),
        leaderships(),
    ])
}

async fn ask(asks: &AskService, asker: i64, place: Option<i64>) -> ScopedAnswer {
    let request = AskRequest {
        asker: person(asker),
        text: "what happened with the deploy".into(),
        destination: place.map(ch),
        location_id: place.unwrap_or(asker),
    };
    let outcome = asks.ask(&request, AskOptions::default()).await.unwrap();
    outcome.scoped.unwrap()
}

async fn ask_in_general(asks: &AskService, asker: i64) -> ScopedAnswer {
    ask(asks, asker, Some(GENERAL)).await
}

fn only(channel: i64) -> Channels {
    [ch(channel)].into()
}

// --- the notice fires, for the right person ----------------------------------------

/// The case the feature was built for: the lead may read #leadership, the room they asked in may
/// not.
#[tokio::test]
async fn a_privileged_asker_is_told_privately_that_more_exists() {
    let scoped = ask_in_general(&build(&corpus()), LEAD).await;
    assert!(scoped.should_notify_asker());
    assert_eq!(scoped.withheld_from_audience, only(LEADERSHIP));
}

/// Staff cannot read #leadership either, and "there is more you cannot see" would be the disclosure.
#[tokio::test]
async fn a_restricted_asker_is_told_nothing() {
    let scoped = ask_in_general(&build(&corpus()), STAFF).await;
    assert!(!scoped.should_notify_asker());
    assert_eq!(scoped.withheld_from_audience, Channels::new());
}

/// Compared whole: any difference at all is a channel through which the room learns that the asker
/// is seeing a notice, and so that private content on the subject exists.
#[tokio::test]
async fn the_public_answer_is_the_same_either_way() {
    let privileged = ask_in_general(&build(&corpus()), LEAD).await;
    let restricted = ask_in_general(&build(&corpus()), STAFF).await;
    assert!(privileged.should_notify_asker() && !restricted.should_notify_asker());
    assert_eq!(privileged.answer, restricted.answer);
    assert_eq!(privileged.notice, restricted.notice);
    assert_eq!(privileged.answer.withheld_channels, Channels::new());
    assert!(!privileged.answer.partial);
}

/// A lead always has channels the room does not. A notice on every question a lead asks would be
/// ignored within a week.
#[tokio::test]
async fn the_notice_is_grounded_in_what_is_actually_there() {
    let quiet = FakeSearch::holding([hit(1, GENERAL, "we rolled the deploy back at noon")]);
    let scoped = ask_in_general(&build(&quiet), LEAD).await;
    assert!(!scoped.should_notify_asker());
    assert_eq!(quiet.viewers.lock().len(), 1, "nobody looked");
}

// --- what the probe is allowed to do -------------------------------------------------

#[tokio::test]
async fn the_probe_looks_only_at_the_gap_and_only_as_the_asker() {
    let search = corpus();
    ask_in_general(&build(&search), LEAD).await;
    let expected = Viewer {
        person: person(LEAD),
        visible_channels: only(LEADERSHIP),
    };
    let viewers = search.viewers.get();
    assert!(!viewers.is_empty(), "the probe never ran");
    for viewer in viewers {
        assert_eq!(viewer, expected);
    }
}

/// What the probe says of a lead who asks in #general.
async fn withheld(search: Arc<FakeSearch>) -> Channels {
    let asker = Viewer {
        person: person(LEAD),
        visible_channels: [ch(GENERAL), ch(LEADERSHIP)].into(),
    };
    let audience = Audience {
        mode: DeliveryMode::PublicChannel,
        members: [person(LEAD)].into(),
        readable_channels: only(GENERAL),
        destination: Some(ch(GENERAL)),
    };
    let probe = WithheldRetrieval::new(search);
    let found = probe.withheld_channels(&asker, &audience, "what happened");
    found.await.unwrap()
}

/// By its type it can return nothing but channels: anything more would describe content the
/// audience is not allowed to receive.
#[tokio::test]
async fn the_probe_returns_channels_and_nothing_else() {
    assert_eq!(withheld(corpus()).await, only(LEADERSHIP));
}

/// The audience of a direct message reads what the asker reads, so there is no gap to search.
#[tokio::test]
async fn a_direct_message_probes_nothing() {
    let search = corpus();
    let scoped = ask(&build(&search), LEAD, None).await;
    assert!(!scoped.should_notify_asker());
    assert!(search.viewers.lock().is_empty());
}

/// The answer is the product; the notice is a courtesy.
#[tokio::test]
async fn a_failing_probe_costs_the_notice_and_not_the_answer() {
    let search = FakeSearch::behaving(Behavior::Fails, [leaderships()]);
    let scoped = ask_in_general(&build(&search), LEAD).await;
    assert_eq!(search.viewers.lock().len(), 1, "the probe never ran");
    assert_eq!(scoped.answer.text, ANSWER);
    assert!(!scoped.should_notify_asker());
}

/// The probe intersects with the gap rather than trusting what came back, so a broken predicate
/// names nothing new.
#[tokio::test]
async fn a_backend_that_ignores_its_viewer_cannot_widen_the_notice() {
    let secret = 999;
    let leaky = FakeSearch::behaving(
        Behavior::IgnoresItsViewer,
        [
            leaderships(),
            hit(3, secret, "in a channel nobody involved can read"),
        ],
    );
    let withheld = withheld(leaky).await;
    assert_eq!(withheld, only(LEADERSHIP));
    assert!(!withheld.contains(&ch(secret)));
}

#[tokio::test]
async fn a_deployment_without_a_probe_answers_exactly_as_before() {
    let scoped = ask_in_general(&without_probe(), LEAD).await;
    assert_eq!(scoped.answer.text, ANSWER);
    assert!(!scoped.should_notify_asker());
}
