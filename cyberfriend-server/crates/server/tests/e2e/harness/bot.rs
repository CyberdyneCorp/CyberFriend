//! People, conversations and turns over the assembled process.
//!
//! A [`Turn`] is what one message or command produced, seen only at the edges. None of it depends on
//! how the bot decides internally what to do with a question, so the scenarios go on passing when that
//! is rewritten, and fail when its effect changes.
//!
//! The bot handles every event in a task of its own and tells nobody when it is done. So each test has
//! a runtime of its own with one thread, and a turn is over when no task is left on it but those that
//! were there before and those that wait for a button. No turn sleeps for a fixed time.
//!
//! After a turn the harness fails the scenario if a request was refused, even when the provider that
//! made it swallowed the error; if a handler ended in an error; and if the bot named a command that
//! Discord does not offer where it was named.
use std::{
    collections::{BTreeSet, HashMap},
    sync::{
        Arc, LazyLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
use cyberfriend_adapters::discord::events::Event;
use cyberfriend_core::{
    app::{
        ingest::EmbeddingWorker,
        language::{Language, detect},
    },
    domain::{
        identity::PersonRef,
        messages::{Message, Window},
    },
    testing::Shared,
};
use cyberfriend_server::entrypoints::bot::Process;
use regex::Regex;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::{runtime::Handle, sync::watch, task::JoinHandle, time::sleep};

use super::{
    budget::Stopwatch,
    discord::{Discord, GENERAL, Person},
    ingest::{Capture, channel_ref},
    model::{HashEmbeddings, ScriptedChat},
    process::{FakeClock, PROVISIONING_KEY},
    web::{BLOCKSCOUT_HOSTS, FakeWeb, INFURA_HOSTS, PRICE_HOST},
};
use crate::{
    composing,
    database::TestDatabase,
    discord_wire::{BOT_ID, Sent, ShownForm, TOKEN, Via, message, user},
};

/// Who wrote the seeded archive: somebody who is not a member of the guild.
pub const COLLEAGUE: i64 = 800_001;

/// A turn that takes longer hangs.
pub const PATIENCE: Duration = Duration::from_secs(9);

const MARKET_HOSTS: [&str; 2] = [PRICE_HOST, "api.frankfurter.dev"];
const WEB_HOSTS: [&str; 3] = ["en.wikipedia.org", "pt.wikipedia.org", "serpapi.com"];

/// What the process is given to keep to itself.
const CREDENTIALS: [&str; 7] = [
    TOKEN,
    "e2e-key",
    "e2e-infura",
    "e2e-coingecko",
    "e2e-media",
    "sk-e2e",
    PROVISIONING_KEY,
];

static COMMAND_MENTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[\s`(*])/([a-z][a-z0-9_-]{1,31})\b").unwrap());

/// The fixed English replies of the Python release (`parity/export_e2e_replies.py`). A turn in
/// Portuguese may quote none.
static ENGLISH_FIXED_REPLIES: LazyLock<Vec<String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../fixtures/english_fixed_replies.json")).unwrap()
});

/// What the bot did that no scenario may let pass.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Violation {
    #[error("no fixture for {0:?}")]
    UnexpectedEgress(Vec<String>),
    #[error("the model was asked for something the script does not know: {0:?}")]
    UnscriptedCall(Vec<String>),
    #[error("a credential was logged: {0}")]
    SecretLogged(String),
    #[error("the bot failed to handle it: {0}")]
    HandlerFailed(String),
    #[error("/{name} is not offered in {place}")]
    CommandNotOffered { name: String, place: &'static str },
    #[error("the bot said /{name} in {place}, where Discord does not offer it: {text:?}")]
    CommandMentionedButNotOffered {
        name: String,
        place: &'static str,
        text: String,
    },
}

/// Which edge an answer came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Corpus,
    Chain,
    Market,
    Web,
    None,
}

/// What one message or command produced, seen from outside the process.
#[derive(Clone, Debug)]
pub struct Turn {
    pub sent: Vec<Sent>,
    pub searched: bool,
    pub hosts: BTreeSet<String>,
    /// The stages the model was asked for.
    pub schemas: Vec<String>,
    pub forms: Vec<ShownForm>,
    /// What the process wrote to its log.
    pub log: String,
}

impl Turn {
    pub fn text(&self) -> String {
        let texts: Vec<String> = self
            .sent
            .iter()
            .map(|sent| sent.text().trim_matches('\n').to_owned())
            .collect();
        texts.join("\n")
    }

    /// The one message sent.
    pub fn only(&self) -> &Sent {
        let [sent] = &self.sent[..] else {
            panic!("not one message: {:#?}", self.sent)
        };
        sent
    }

    /// The one message that has buttons.
    pub fn with_buttons(&self) -> &Sent {
        let found: Vec<&Sent> = self
            .sent
            .iter()
            .filter(|sent| !sent.buttons.is_empty())
            .collect();
        assert_eq!(
            found.len(),
            1,
            "not one message with buttons: {:#?}",
            self.sent
        );
        found[0]
    }

    pub fn via(&self) -> Vec<Via> {
        self.sent.iter().map(|sent| sent.via).collect()
    }

    /// The one form shown.
    pub fn form(&self) -> &ShownForm {
        let [form] = &self.forms[..] else {
            panic!("not one form: {:#?}", self.forms)
        };
        form
    }

    /// Nothing was searched and no model was asked.
    pub fn assert_no_reasoning(&self) {
        assert!(!self.searched, "searched for {}", self.text());
        assert_eq!(self.schemas, [""; 0]);
    }

    pub fn edge(&self) -> Edge {
        let touched = |hosts: &[&str]| hosts.iter().any(|host| self.hosts.contains(*host));
        if touched(&INFURA_HOSTS) || touched(&BLOCKSCOUT_HOSTS) {
            Edge::Chain
        } else if touched(&MARKET_HOSTS) {
            Edge::Market
        } else if touched(&WEB_HOSTS) {
            Edge::Web
        } else if self.searched {
            Edge::Corpus
        } else {
            Edge::None
        }
    }

    #[track_caller]
    pub fn assert_says(&self, parts: &[&str]) {
        let text = self.text();
        for part in parts {
            assert!(text.contains(part), "{part:?} is not in {text:?}");
        }
    }

    #[track_caller]
    pub fn assert_hides(&self, parts: &[&str]) {
        let text = self.text();
        for part in parts {
            assert!(!text.contains(part), "{part:?} is in {text:?}");
        }
    }

    #[track_caller]
    pub fn assert_english(&self) {
        assert_eq!(foreign_text(&self.text(), Language::English), None);
    }

    #[track_caller]
    pub fn assert_portuguese(&self) {
        assert_eq!(foreign_text(&self.text(), Language::Portuguese), None);
    }
}

/// A line in the other language, or a fixed English reply in a Portuguese text.
pub fn foreign_text(text: &str, language: Language) -> Option<String> {
    let portuguese = language == Language::Portuguese;
    let other = if portuguese {
        Language::English
    } else {
        Language::Portuguese
    };
    let mut lines = text.lines();
    let foreign = lines.find(|line| {
        !line.starts_with("-#") && line.split_whitespace().count() >= 4 && detect(line) == other
    });
    let fixed = || {
        let mut replies = ENGLISH_FIXED_REPLIES.iter();
        replies
            .find(|reply| portuguese && text.contains(reply.as_str()))
            .cloned()
    };
    foreign.map(str::to_owned).or_else(fixed)
}

/// Turns the sizes of everything that was recorded before something happened.
struct Before {
    sent: usize,
    forms: usize,
    web: usize,
    refused: usize,
    calls: usize,
    unscripted: usize,
}

/// The connection of the bot, aborted before the database it uses is dropped.
struct Running(JoinHandle<()>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Ingest, a sweep or the console may reach out between two turns, and nobody would look.
impl Drop for E2EBot {
    fn drop(&mut self) {
        let unnoticed = self.unanswered() > self.reported.load(Ordering::SeqCst);
        if unnoticed && !std::thread::panicking() {
            let (hosts, asked) = (self.web.refused.get(), self.chat.unscripted.get());
            panic!("outside of a turn: no fixture for {hosts:?}, no answer for {asked:?}");
        }
    }
}

/// The assembled process, its edges, and the people around it.
pub struct E2EBot {
    _running: Running,
    pub process: Process,
    pub ingest: Capture,
    pub discord: Discord,
    pub chat: Arc<ScriptedChat>,
    pub web: Arc<FakeWeb>,
    pub clock: FakeClock,
    /// The id of each archived message, by its text.
    pub corpus: Shared<HashMap<String, i64>>,
    /// Everything logged so far, up to the last turn.
    log: Shared<String>,
    /// The newest message the bot was handed.
    delivered: watch::Receiver<i64>,
    /// The tasks an idle process has.
    idle: AtomicUsize,
    /// The forms whose time is up.
    forms_closed: AtomicUsize,
    /// How many refused requests and questions some turn has already failed for.
    reported: AtomicUsize,
    database: TestDatabase,
    _stopwatch: Stopwatch,
}

impl E2EBot {
    /// The default deployment over a seeded archive.
    pub async fn start() -> Self {
        super::Deployment::default().seeded().start().await
    }

    #[expect(clippy::too_many_arguments, reason = "the parts it is made of")]
    pub async fn connect(
        process: Process,
        discord: Discord,
        chat: Arc<ScriptedChat>,
        web: Arc<FakeWeb>,
        clock: FakeClock,
        ingest: Capture,
        database: TestDatabase,
        stopwatch: Stopwatch,
    ) -> Self {
        let (ready, mut is_ready) = watch::channel(false);
        let (delivery, delivered) = watch::channel(0);
        // After the bot's own listener, so whatever is reported here was handed to the bot before.
        process
            .bot
            .client()
            .listen(Arc::new(move |event: &Event| match event {
                Event::Ready { .. } => drop(ready.send_replace(true)),
                Event::Message(message) => drop(delivery.send_replace(message.id)),
                _ => {}
            }));
        let running = process.bot.clone();
        let running = tokio::spawn(async move { running.run().await.unwrap() });
        let up = tokio::time::timeout(PATIENCE, is_ready.wait_for(|ready| *ready)).await;
        up.expect("the bot did not connect").unwrap();
        let bot = Self {
            _running: Running(running),
            process,
            ingest,
            discord,
            chat,
            web,
            clock,
            corpus: Shared::default(),
            log: Shared::default(),
            delivered,
            idle: AtomicUsize::new(0),
            forms_closed: AtomicUsize::new(0),
            reported: AtomicUsize::new(0),
            database,
            _stopwatch: stopwatch,
        };
        bot.idle.store(bot.steady_tasks().await, Ordering::Relaxed);
        bot
    }

    pub fn pool(&self) -> &PgPool {
        &self.database
    }

    pub fn database(&self) -> &TestDatabase {
        &self.database
    }

    /// Moves what was logged since the last time to the log of the scenario.
    fn keep_log(&self) -> String {
        let log = composing::logged();
        self.log.lock().push_str(&log);
        log
    }

    /// Everything logged so far.
    pub fn log(&self) -> String {
        self.keep_log();
        self.log.get()
    }

    /// Counts anew what an idle process has, after a scenario started something beside the bot.
    pub async fn idle_again(&self) {
        let idle = self.steady_tasks().await - self.waiting_for_somebody();
        self.idle.store(idle, Ordering::Relaxed);
    }

    // --- people ---------------------------------------------------------------------------

    pub async fn person(&self, name: &str) -> Person {
        self.person_with(name, &[]).await
    }

    pub async fn person_with(&self, name: &str, roles: &[i64]) -> Person {
        let person = self.discord.join(name, roles);
        self.deliver().await;
        person
    }

    pub async fn set_roles(&self, person: &Person, roles: &[i64]) {
        self.discord.set_roles(person, roles);
        self.deliver().await;
    }

    pub fn dm<'a>(&'a self, who: &'a Person) -> Conversation<'a> {
        Conversation {
            bot: self,
            who,
            channel: None,
        }
    }

    pub fn channel<'a>(&'a self, id: i64, who: &'a Person) -> Conversation<'a> {
        Conversation {
            bot: self,
            who,
            channel: Some(id),
        }
    }

    // --- turns ----------------------------------------------------------------------------

    /// Waits until the bot was handed every event sent so far: one more follows them, a message from a
    /// bot, which nobody reacts to.
    async fn deliver(&self) {
        let id = self.discord.new_id();
        let mut author = user(BOT_ID, "cyberfriend");
        author["bot"] = json!(true);
        self.discord
            .dispatch("MESSAGE_CREATE", message(id, GENERAL, &author, ""));
        let mut delivered = self.delivered.clone();
        let seen = tokio::time::timeout(PATIENCE, delivered.wait_for(|seen| *seen == id)).await;
        seen.expect("the gateway delivered nothing").unwrap();
    }

    fn tasks() -> usize {
        Handle::current().metrics().num_alive_tasks()
    }

    /// The number of tasks once it has stopped changing.
    async fn steady_tasks(&self) -> usize {
        let (mut last, mut steady) = (Self::tasks(), 0);
        while steady < 5 {
            sleep(Duration::from_millis(2)).await;
            let now = Self::tasks();
            steady = if now == last { steady + 1 } else { 0 };
            last = now;
        }
        last
    }

    /// How many tasks wait for somebody to press a button or fill in a form.
    fn waiting_for_somebody(&self) -> usize {
        let views = self.process.bot.client().views();
        let messages: BTreeSet<i64> = self.discord.sent().iter().map(|s| s.message_id).collect();
        let open = messages
            .iter()
            .filter(|id| views.timeout_on(**id).is_some())
            .count();
        open + self.discord.forms().len() - self.forms_closed.load(Ordering::Relaxed)
    }

    async fn settle(&self) {
        let start = Instant::now();
        loop {
            let expected = self.idle.load(Ordering::Relaxed) + self.waiting_for_somebody();
            let tasks = Self::tasks();
            if tasks <= expected {
                // Whatever was still ending when the bot was counted idle has ended.
                self.idle.fetch_sub(expected - tasks, Ordering::Relaxed);
                return;
            }
            assert!(
                start.elapsed() < PATIENCE,
                "the bot is not done after {PATIENCE:?}: {} task(s) left. It sent {:#?} and logged\n{}",
                tasks - expected,
                self.discord.sent(),
                composing::logged(),
            );
            sleep(Duration::from_millis(1)).await;
        }
    }

    /// Runs `act` and everything it sets off to the end, and tells what it touched.
    pub async fn try_turn(&self, act: impl Future<Output = ()>) -> Result<Turn, Violation> {
        self.keep_log();
        let before = Before {
            sent: self.discord.sent().len(),
            forms: self.discord.forms().len(),
            web: self.web.calls.lock().len(),
            refused: self.web.refused.lock().len(),
            calls: self.chat.calls.lock().len(),
            unscripted: self.chat.unscripted.lock().len(),
        };
        act.await;
        self.deliver().await;
        self.settle().await;
        self.process.conversations.drain().await;
        self.settle().await;
        let log = self.keep_log();
        let turn = Turn {
            sent: self.discord.sent().split_off(before.sent),
            searched: searched(&log),
            hosts: self.web.hosts_since(before.web),
            schemas: self.chat.stages_since(before.calls),
            forms: self.discord.forms().split_off(before.forms),
            log,
        };
        self.check(&before, &turn)?;
        Ok(turn)
    }

    pub async fn turn(&self, act: impl Future<Output = ()>) -> Turn {
        self.try_turn(act)
            .await
            .unwrap_or_else(|violation| panic!("{violation}"))
    }

    /// The requests and the questions that nothing answers for, of the whole scenario.
    fn unanswered(&self) -> usize {
        self.web.refused.lock().len() + self.chat.unscripted.lock().len()
    }

    fn check(&self, before: &Before, turn: &Turn) -> Result<(), Violation> {
        self.reported.store(self.unanswered(), Ordering::SeqCst);
        let refused = self.web.refused.lock()[before.refused..].to_vec();
        if !refused.is_empty() {
            return Err(Violation::UnexpectedEgress(refused));
        }
        let unscripted = self.chat.unscripted.lock()[before.unscripted..].to_vec();
        if !unscripted.is_empty() {
            return Err(Violation::UnscriptedCall(unscripted));
        }
        if let Some(failure) = failure(&turn.log) {
            return Err(Violation::HandlerFailed(failure));
        }
        if let Some(line) = leaked(&turn.log) {
            return Err(Violation::SecretLogged(line));
        }
        for sent in &turn.sent {
            self.check_commands_offered(sent)?;
        }
        Ok(())
    }

    pub fn check_commands_offered(&self, sent: &Sent) -> Result<(), Violation> {
        let direct = self.discord.is_direct(sent.channel_id);
        let (offered, text) = (self.discord.offered(direct), sent.text());
        let mut named = COMMAND_MENTION
            .captures_iter(&text)
            .map(|found| found[1].to_owned());
        match named.find(|name| !offered.contains(name)) {
            None => Ok(()),
            Some(name) => Err(Violation::CommandMentionedButNotOffered {
                name,
                place: place(direct),
                text,
            }),
        }
    }

    // --- buttons that nobody presses ------------------------------------------------------

    /// How long the buttons of a message wait. A message without live buttons fails.
    pub fn view_timeout(&self, sent: &Sent) -> Duration {
        let timeout = self
            .process
            .bot
            .client()
            .views()
            .timeout_on(sent.message_id);
        timeout.expect("no live buttons on that message")
    }

    /// Nobody answers the buttons of `sent` before their time is up. Without live buttons nothing
    /// happens.
    pub async fn expire(&self, sent: &Sent) -> Turn {
        let timeout = self
            .process
            .bot
            .client()
            .views()
            .timeout_on(sent.message_id);
        self.turn(async {
            if let Some(timeout) = timeout {
                self.pass_time(timeout + Duration::from_millis(1)).await;
                // A form opened by a button waits no longer than the button.
                self.forms_closed
                    .store(self.discord.forms().len(), Ordering::Relaxed);
            }
        })
        .await
    }

    /// Lets `time` pass for every timer of the process at once. Its clock stands still.
    pub async fn pass_time(&self, time: Duration) {
        tokio::time::pause();
        tokio::time::advance(time).await;
        tokio::time::resume();
    }

    // --- the archive ------------------------------------------------------------------------

    /// Somebody says something in a channel, not to the bot, and ingest captures it. Nothing is
    /// extracted yet.
    pub async fn chatter(
        &self,
        channel_id: i64,
        who: &Person,
        content: &str,
        mentions: &[&Person],
        at: DateTime<Utc>,
    ) -> i64 {
        let said = self.discord.chatter(who, channel_id, content, mentions, at);
        let id = said["id"].as_str().unwrap().parse().unwrap();
        assert!(
            self.ingest.deliver(said).await,
            "not indexable: {content:?}"
        );
        self.corpus.lock().insert(content.to_owned(), id);
        id
    }

    /// Somebody deletes the message with this text.
    pub async fn delete(&self, content: &str) {
        self.ingest.delete(self.message_id(content)).await;
    }

    pub fn message_id(&self, content: &str) -> i64 {
        self.corpus.lock()[content]
    }

    /// Runs the extraction pass, and gives the stages the model was asked for.
    pub async fn extract_asks(&self) -> Vec<String> {
        let calls = self.chat.calls.lock().len();
        self.ingest.extract().await;
        self.chat.stages_since(calls)
    }

    /// The same for one pass over history.
    pub async fn drain_backlog(&self) -> Vec<String> {
        let calls = self.chat.calls.lock().len();
        self.ingest.drain_backlog().await;
        self.chat.stages_since(calls)
    }

    async fn embed(&self) {
        let embeddings = Arc::new(HashEmbeddings(crate::database::DIMENSIONS));
        EmbeddingWorker::new(self.ingest.store(), embeddings)
            .run_once()
            .await
            .unwrap();
    }

    /// Archived messages of [`COLLEAGUE`], each a window of its own, written the way ingest writes them.
    pub async fn seed_corpus(&self, said: &[(i64, &str, DateTime<Utc>)]) {
        for (channel_id, text, at) in said {
            let line = (COLLEAGUE, "Colleague", *text, *at);
            self.archive(*channel_id, &[line], text).await;
        }
        self.embed().await;
    }

    /// One archived window of what several people said (author, name, text, time).
    ///
    /// Rendered as windowing renders it, so the window holds every author's words, which is what an
    /// answer about one author must not show.
    pub async fn seed_conversation(
        &self,
        channel_id: i64,
        lines: &[(i64, &str, &str, DateTime<Utc>)],
    ) -> Vec<i64> {
        let rendered: Vec<String> = lines
            .iter()
            .map(|(_, name, text, _)| format!("{name}: {text}"))
            .collect();
        let ids = self.archive(channel_id, lines, &rendered.join("\n")).await;
        self.embed().await;
        ids
    }

    async fn archive(
        &self,
        channel_id: i64,
        lines: &[(i64, &str, &str, DateTime<Utc>)],
        window: &str,
    ) -> Vec<i64> {
        let (store, channel) = (self.ingest.store(), channel_ref(channel_id));
        let messages: Vec<Message> = lines
            .iter()
            .map(|(author, name, text, at)| Message {
                author_display: (*name).to_owned(),
                ..Message::new(
                    self.discord.new_id(),
                    channel.clone(),
                    person_ref(*author),
                    *text,
                    *at,
                )
            })
            .collect();
        store.upsert_messages(&messages).await.unwrap();
        let ids: Vec<i64> = messages.iter().map(|m| m.platform_message_id).collect();
        let window = Window {
            channel: channel.clone(),
            thread_id: None,
            message_ids: ids.clone(),
            text: window.to_owned(),
            starts_at: messages[0].created_at,
            ends_at: messages.last().unwrap().created_at,
            window_id: None,
        };
        store.replace_windows(&channel, &[window]).await.unwrap();
        let known = lines
            .iter()
            .zip(&ids)
            .map(|((_, _, text, _), id)| ((*text).to_owned(), *id));
        self.corpus.lock().extend(known);
        ids
    }

    // --- what is stored -----------------------------------------------------------------------

    /// Every stored (kind, value) about somebody, in the order saved.
    pub async fn fact_rows(&self, who: &Person) -> Vec<(String, String)> {
        let rows = sqlx::query_as(
            "SELECT f.kind, f.value FROM person_fact f \
             JOIN person_platform_id p ON p.person_id = f.person_id \
             WHERE p.platform = 'discord' AND p.platform_user_id = $1 ORDER BY f.id",
        );
        rows.bind(who.id).fetch_all(self.pool()).await.unwrap()
    }

    /// One value per kind. For a kind with several, see [`fact_rows`](Self::fact_rows).
    pub async fn facts_of(&self, who: &Person) -> HashMap<String, String> {
        self.fact_rows(who).await.into_iter().collect()
    }

    /// Every stored decision, oldest first, whatever an answer would show.
    pub async fn decision_rows(&self) -> Vec<DecisionRow> {
        sqlx::query_as(
            "SELECT source_message_id, channel_id, summary, topic, evidence_message_ids, \
             embedding IS NOT NULL AS embedded FROM decision ORDER BY decided_at, id",
        )
        .fetch_all(self.pool())
        .await
        .unwrap()
    }
}

#[derive(Debug, sqlx::FromRow)]
pub struct DecisionRow {
    pub source_message_id: i64,
    pub channel_id: i64,
    pub summary: String,
    pub topic: Option<String>,
    pub evidence_message_ids: Vec<i64>,
    pub embedded: bool,
}

pub fn person_ref(id: i64) -> PersonRef {
    PersonRef::new("discord", id)
}

fn place(direct: bool) -> &'static str {
    if direct { "a DM" } else { "the guild" }
}

/// Whether the archive was searched. What searches it is no edge, so the statement is looked for.
fn searched(log: &str) -> bool {
    log.lines().any(|line| {
        line.contains("sqlx::query")
            && line.contains("plainto_tsquery")
            && line.contains("conversation_window")
    })
}

/// The first event, command, button or form that ended in an error, which the process only logs.
fn failure(log: &str) -> Option<String> {
    let mut lines = log.lines();
    let failed = |line: &&str| {
        line.contains(r#""level":"ERROR""#) && line.contains(r#""message":"discord."#)
    };
    lines.find(failed).map(str::to_owned)
}

/// The first line of the log that holds a credential of the process. What a library writes at DEBUG is
/// left out: production does not log that.
fn leaked(log: &str) -> Option<String> {
    let mut lines = log
        .lines()
        .filter(|line| !line.contains(r#""level":"DEBUG""#));
    lines
        .find(|line| CREDENTIALS.iter().any(|secret| line.contains(secret)))
        .map(str::to_owned)
}

/// One person talking to the bot in one place: in direct messages, or in a channel.
pub struct Conversation<'a> {
    bot: &'a E2EBot,
    pub who: &'a Person,
    channel: Option<i64>,
}

impl Conversation<'_> {
    /// Where memory files this conversation.
    pub fn location_id(&self) -> i64 {
        self.channel
            .unwrap_or_else(|| self.bot.discord.direct_channel(self.who.id))
    }

    fn send(&self, content: &str) {
        let discord = &self.bot.discord;
        match self.channel {
            None => discord.direct_message(self.who.id, content),
            Some(channel) => {
                let content = format!("<@{BOT_ID}> {content}");
                discord.channel_message(super::GUILD_ID, channel, self.who.id, content.trim_end())
            }
        };
    }

    /// A direct message, or a message in the channel that mentions the bot.
    pub async fn say(&self, content: &str) -> Turn {
        self.try_say(content)
            .await
            .unwrap_or_else(|violation| panic!("{violation}"))
    }

    pub async fn try_say(&self, content: &str) -> Result<Turn, Violation> {
        self.bot.try_turn(async { self.send(content) }).await
    }

    /// A recorded voice message, without text.
    pub async fn say_voice(&self, files: &[Value]) -> Turn {
        self.say_audio(files, true).await
    }

    /// Without `recorded`, an audio file that was uploaded.
    pub async fn say_audio(&self, files: &[Value], recorded: bool) -> Turn {
        let say = async {
            self.bot
                .discord
                .voice_message(self.who, self.channel, files, recorded)
        };
        self.bot.turn(say).await
    }

    /// Runs a command here ("forget", "alert list") with its options.
    pub async fn slash(&self, name: &str, options: Value) -> Turn {
        self.try_slash(name, options)
            .await
            .unwrap_or_else(|violation| panic!("{violation}"))
    }

    pub async fn try_slash(&self, name: &str, options: Value) -> Result<Turn, Violation> {
        let (discord, direct) = (&self.bot.discord, self.channel.is_none());
        let Some(data) = discord.invocation(name, &options, direct) else {
            return Err(Violation::CommandNotOffered {
                name: name.to_owned(),
                place: place(direct),
            });
        };
        let guild = self.channel.map(|_| super::GUILD_ID);
        let run = async { discord.command(self.who.id, guild, self.location_id(), data) };
        self.bot.try_turn(run).await
    }

    /// Presses the button with this label on a message of the bot.
    pub async fn press(&self, sent: &Sent, label: &str) -> Turn {
        self.bot
            .turn(async { self.bot.discord.press(self.who.id, sent, label) })
            .await
    }

    /// Fills in a form the bot opened here, and sends it.
    pub async fn submit(&self, form: &ShownForm, typed: &str) -> Turn {
        let channel = self.location_id();
        self.bot
            .turn(async { self.bot.discord.submit(self.who.id, channel, form, typed) })
            .await
    }

    /// The question of each turn that is remembered of this conversation.
    pub async fn memory_turns(&self) -> Vec<String> {
        let rows = sqlx::query_scalar(
            "SELECT t.question FROM conversation_turn t JOIN person_platform_id p ON p.person_id = t.person_id \
             WHERE p.platform = 'discord' AND p.platform_user_id = $1 AND t.location_id = $2 \
             ORDER BY t.id",
        );
        let rows = rows.bind(self.who.id).bind(self.location_id());
        rows.fetch_all(self.bot.pool()).await.unwrap()
    }
}
