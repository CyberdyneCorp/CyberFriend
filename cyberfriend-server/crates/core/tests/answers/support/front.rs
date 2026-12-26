//! The room questions are asked in, and the answer service behind the front door.
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use cyberfriend_core::{
    app::{
        ask::{AskOptions, AskOutcome, AskRequest, AskService},
        limits::RateLimiter,
        reasoning::stages::{prompt_context, with_context},
    },
    domain::{
        audience::{Audience, DeliveryMode},
        identity::{ChannelRef, Channels, PersonRef, Viewer},
    },
    ports::{
        acl::{AclResolver, AudienceResolver},
        answers::{Answer, AnswerService, Citation, Question},
    },
};

use super::{
    corpus::{channel, channels},
    person, utc,
};

pub const GENERAL: i64 = 100;
pub const LEADERSHIP: i64 = 300;

/// Who may read what. A channel's audience can read what all its readers can.
pub struct Room(BTreeMap<PersonRef, Channels>);

impl Room {
    pub fn of(readers: &[(i64, &[i64])]) -> Arc<Self> {
        let reads = |(id, ids): &(i64, &[i64])| (person(*id), channels(ids));
        Arc::new(Self(readers.iter().map(reads).collect()))
    }

    /// The lead (1) reads #leadership too; staff (3) only #general.
    pub fn with_leadership() -> Arc<Self> {
        Self::of(&[(1, &[GENERAL, LEADERSHIP]), (3, &[GENERAL])])
    }

    /// Two people and #general.
    pub fn open() -> Arc<Self> {
        Self::of(&[(1, &[GENERAL]), (3, &[GENERAL])])
    }

    fn visible(&self, person: &PersonRef) -> Channels {
        self.0.get(person).cloned().unwrap_or_default()
    }
}

#[async_trait]
impl AclResolver for Room {
    async fn resolve_viewer(&self, person: &PersonRef) -> anyhow::Result<Viewer> {
        Ok(Viewer {
            person: person.clone(),
            visible_channels: self.visible(person),
        })
    }
}

#[async_trait]
impl AudienceResolver for Room {
    async fn resolve_for_channel(&self, destination: &ChannelRef) -> anyhow::Result<Audience> {
        let readers = || {
            self.0
                .iter()
                .filter(|(_, reads)| reads.contains(destination))
        };
        let shared = readers().map(|(_, reads)| reads.clone());
        Ok(Audience {
            mode: DeliveryMode::PublicChannel,
            members: readers().map(|(person, _)| person.clone()).collect(),
            readable_channels: shared.reduce(|a, b| &a & &b).unwrap_or_default(),
            destination: Some(destination.clone()),
        })
    }

    async fn resolve_private(&self, person: &PersonRef) -> anyhow::Result<Audience> {
        Ok(Audience::private(person.clone(), self.visible(person)))
    }
}

/// Keeps each question with the prompt it would be given.
pub struct Recording {
    text: String,
    /// Cites one message of every channel the *asker* may read, so the delivery guard is exercised
    /// rather than bypassed.
    cites: bool,
    seen: Mutex<Vec<Question>>,
    prompts: Mutex<Vec<(String, String)>>,
}

impl Recording {
    pub fn saying(text: &str) -> Arc<Self> {
        Arc::new(Self {
            text: text.into(),
            cites: false,
            seen: Mutex::default(),
            prompts: Mutex::default(),
        })
    }

    pub fn new() -> Arc<Self> {
        Self::saying("here you go")
    }

    pub fn citing() -> Arc<Self> {
        Arc::new(Self {
            text: "here you go".into(),
            cites: true,
            seen: Mutex::default(),
            prompts: Mutex::default(),
        })
    }

    pub fn seen(&self) -> Vec<Question> {
        self.seen.lock().unwrap().clone()
    }

    /// The questions, as they were asked.
    pub fn asked(&self) -> Vec<String> {
        self.seen()
            .into_iter()
            .map(|question| question.text)
            .collect()
    }

    /// The system and user parts of the last prompt.
    pub fn last_prompt(&self) -> (String, String) {
        self.prompts.lock().unwrap().last().cloned().unwrap()
    }
}

#[async_trait]
impl AnswerService for Recording {
    async fn answer(&self, question: &Question) -> anyhow::Result<Answer> {
        let prompt = with_context(
            "SYSTEM",
            &question.text,
            &prompt_context(question),
            utc("2026-09-17T14:30:00Z"),
        );
        self.prompts.lock().unwrap().push(prompt);
        self.seen.lock().unwrap().push(question.clone());
        let mut answer = Answer {
            consulted_channels: Some(channels(&[GENERAL])),
            ..Answer::new(&self.text)
        };
        if self.cites {
            let readable = question.asker.visible_channels.iter();
            let cite = |(id, channel): (i64, &ChannelRef)| {
                let url = format!("https://discord.com/{id}");
                Citation::corpus(channel.clone(), id, "someone", "text", url)
            };
            answer.citations = (0..).zip(readable).map(cite).collect();
        }
        Ok(answer)
    }
}

/// The front door over `room`, with nothing optional.
pub fn front(room: &Arc<Room>, answers: Arc<dyn AnswerService>) -> AskService {
    AskService::new(
        room.clone(),
        room.clone(),
        answers,
        Arc::new(RateLimiter::default()),
    )
}

pub fn in_general(asker: i64, text: &str) -> AskRequest {
    AskRequest {
        asker: person(asker),
        text: text.into(),
        destination: Some(channel(GENERAL)),
        location_id: GENERAL,
    }
}

pub fn in_dm(asker: i64, text: &str) -> AskRequest {
    AskRequest {
        asker: person(asker),
        text: text.into(),
        destination: None,
        location_id: asker,
    }
}

pub async fn ask(asks: &AskService, request: AskRequest) -> AskOutcome {
    asks.ask(&request, AskOptions::default()).await.unwrap()
}

/// The answer to a question that was not refused for the allowance.
pub async fn answer_to(asks: &AskService, request: AskRequest) -> Answer {
    ask(asks, request).await.scoped.unwrap().answer
}

pub async fn reply(asks: &AskService, request: AskRequest) -> String {
    answer_to(asks, request).await.text
}
