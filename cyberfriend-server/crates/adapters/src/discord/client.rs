//! One connection to Discord: the REST client, the gateway, and what both have taught us.
//!
//! `twilight-gateway` keeps the socket: it identifies, sends heartbeats, resumes a session that broke
//! off and starts a new one where that is refused. Its messages are read here as plain JSON, taken
//! into the [`Cache`], and passed on to the listeners.
//!
//! A process may open one connection per token. Two would both receive every message.
use std::{
    fmt,
    pin::pin,
    sync::{
        Arc, PoisonError, RwLock,
        atomic::{AtomicI64, Ordering},
    },
    time::Duration,
};

use futures_util::StreamExt as _;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
    time::timeout,
};
pub use twilight_gateway::Intents;
use twilight_gateway::{
    CloseFrame, ConfigBuilder, Message, MessageSender, Shard, ShardId, ShardState,
    error::{ReceiveMessageError, ReceiveMessageErrorType},
};

use super::{
    cache::{Cache, Guild},
    events::{Event, Listener},
    interactions::{Interaction, InteractionData, InteractionKind},
    model::{ChatMessage, User},
    outbox::Outbox,
    rest::{BotToken, DISCORD_API, Rest, RestClient},
    ui::Views,
};

/// How long to wait for one more guild before the ones that came are taken for all of them.
const GUILD_WAIT: Duration = Duration::from_secs(2);
/// How long to wait for the members of a guild, at least.
const MEMBERS_WAIT: Duration = Duration::from_secs(5);
const MEMBERS_PER_SECOND: usize = 10_000;
/// How soon the members are asked for again when some never came.
const MEMBERS_RETRY: Duration = Duration::from_secs(60);
/// Discord shows "typing" for ten seconds at most.
const TYPING_EVERY: Duration = Duration::from_secs(5);
const HISTORY_PAGE: usize = 100;

/// Everything the archive and the answers need: the guild with its members and channels, messages
/// and reactions everywhere, and what was written in them.
///
/// The members and the content of messages are privileged and switched on in Discord's developer
/// portal. Without them the connection is refused.
pub fn full_intents() -> Intents {
    permission_intents() | Intents::MESSAGE_CONTENT
}

/// The guild and its members, for a process that only computes who may read what. Discord's default
/// events come with it, as in Python, and no text of any message.
pub fn permission_intents() -> Intents {
    let privileged = Intents::GUILD_MEMBERS | Intents::GUILD_PRESENCES | Intents::MESSAGE_CONTENT;
    (Intents::all() - privileged) | Intents::GUILD_MEMBERS
}

/// Where Discord is, and as whom to connect.
#[derive(Clone, Debug)]
pub struct Connection {
    pub token: BotToken,
    pub intents: Intents,
    /// The REST API with its version.
    pub rest_url: String,
    /// The gateway to start a session at; Discord's own unless something stands in for it. A session
    /// resumes where Discord says.
    pub gateway_url: Option<String>,
}

impl Connection {
    pub fn new(token: &str, intents: Intents) -> Self {
        Self {
            token: BotToken::new(token),
            intents,
            rest_url: DISCORD_API.to_owned(),
            gateway_url: None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectionError {
    /// The gateway will not have us: a wrong token, or an intent that is not switched on.
    #[error("Discord closed the connection for good (code {0})")]
    Refused(u16),
    #[error("Discord closed the connection for good")]
    Closed,
}

pub struct Client {
    connection: Connection,
    outbox: Arc<Outbox>,
    listeners: RwLock<Vec<Arc<dyn Listener>>>,
    application_id: AtomicI64,
    /// Changes when a guild or its last member arrives.
    arrivals: watch::Sender<u64>,
    closing: watch::Sender<bool>,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("connection", &self.connection)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct Dispatch {
    op: u8,
    #[serde(default)]
    t: Option<String>,
    #[serde(default)]
    d: Value,
}

impl Client {
    pub fn new(connection: Connection) -> anyhow::Result<Arc<Self>> {
        let rest = RestClient::new(&connection.rest_url, connection.token.clone())?;
        Ok(Arc::new(Self {
            connection,
            outbox: Arc::new(Outbox::new(rest)),
            listeners: RwLock::default(),
            application_id: AtomicI64::new(0),
            arrivals: watch::Sender::new(0),
            closing: watch::Sender::new(false),
        }))
    }

    /// Tells `listener` about every event from now on, after the listeners added before it.
    pub fn listen(&self, listener: Arc<dyn Listener>) {
        let mut listeners = self
            .listeners
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        listeners.push(listener);
    }

    /// Sends messages.
    pub fn outbox(&self) -> &Arc<Outbox> {
        &self.outbox
    }

    pub fn rest(&self) -> &Arc<RestClient> {
        &self.outbox.rest
    }

    pub fn cache(&self) -> &Cache {
        &self.outbox.cache
    }

    pub fn views(&self) -> &Arc<Views> {
        &self.outbox.views
    }

    pub fn guild(&self, id: i64) -> Option<Arc<Guild>> {
        self.cache().guild(id)
    }

    /// Our own account, once logged in.
    pub fn user_id(&self) -> Option<i64> {
        self.cache().me().map(|me| me.id)
    }

    // --- the connection -------------------------------------------------------------

    /// Checks the token and learns who we are. Commands can be synced after it.
    pub async fn login(&self) -> Rest<User> {
        let me = self.rest().current_user().await?;
        self.application_id
            .store(self.rest().application_id().await?, Ordering::SeqCst);
        self.cache().set_me(me.clone());
        Ok(me)
    }

    /// Replaces the global commands, or the ones of a guild. Only after [`login`](Self::login).
    pub async fn sync_commands(&self, guild_id: Option<i64>, commands: &Value) -> Rest<()> {
        let application_id = self.application_id.load(Ordering::SeqCst);
        self.rest()
            .sync_commands(application_id, guild_id, commands)
            .await
    }

    /// Ends [`run`](Self::run).
    pub fn close(&self) {
        self.closing.send_replace(true);
    }

    /// Stays connected until [`close`](Self::close), or until Discord refuses for good.
    pub async fn run(self: &Arc<Self>) -> Result<(), ConnectionError> {
        let mut shard = self.shard();
        let mut closing = self.closing.subscribe();
        // Without the value it waited for, which would keep the whole future on one thread.
        let mut closed = pin!(async move { drop(closing.wait_for(|closing| *closing).await) });
        let (ready, mut settled) = mpsc::unbounded_channel();
        let mut session = Session {
            sender: shard.sender(),
            ready,
            settling: None,
            up: false,
            close_code: None,
        };
        loop {
            tokio::select! {
                biased;
                () = &mut closed => {
                    shard.close(CloseFrame::NORMAL);
                    // Discord answers a close with one of its own, unless it is gone already.
                    let _ = timeout(GUILD_WAIT, async {
                        while matches!(shard.next().await, Some(Ok(Message::Text(_)))) {}
                    })
                    .await;
                    return Ok(());
                }
                Some(()) = settled.recv() => self.announce_ready(),
                received = shard.next() => match received {
                    None => return Err(session.refusal()),
                    Some(received) => self.receive(received, shard.state(), &mut session),
                }
            }
        }
    }

    fn shard(&self) -> Shard {
        let connection = &self.connection;
        let token = connection.token.reveal().to_owned();
        let mut config = ConfigBuilder::new(token, connection.intents).large_threshold(250);
        if let Some(url) = &connection.gateway_url {
            config = config.proxy_url(url.trim_end_matches('/').to_owned());
        }
        Shard::with_config(ShardId::ONE, config.build())
    }

    fn receive(
        self: &Arc<Self>,
        received: Result<Message, ReceiveMessageError>,
        state: ShardState,
        session: &mut Session,
    ) {
        let mut failed = false;
        match received {
            Ok(Message::Text(text)) => self.dispatch_text(&text, session),
            Ok(Message::Close(frame)) => session.close_code = frame.map(|frame| frame.code),
            Err(error) => {
                failed = matches!(error.kind(), ReceiveMessageErrorType::Reconnect);
                // The error holds the event that could not be read, which is what somebody wrote.
                tracing::warn!(reconnecting = failed, "discord.gateway_error");
            }
        }
        let down = matches!(
            state,
            ShardState::Disconnected { .. } | ShardState::FatallyClosed
        );
        if failed || (down && session.up) {
            self.emit(&Event::Disconnected);
        }
        session.up = !down;
    }

    fn dispatch_text(self: &Arc<Self>, text: &str, session: &mut Session) {
        let Ok(Dispatch {
            op: 0,
            t: Some(kind),
            d,
        }) = serde_json::from_str(text)
        else {
            return;
        };
        self.dispatch(&kind, d);
        // After the dispatch, which has noted the guilds to wait for.
        if kind == "READY" {
            session.settle(self);
        }
    }

    /// Takes in one event of the gateway and tells the listeners.
    pub fn dispatch(self: &Arc<Self>, kind: &str, data: Value) {
        match kind {
            "RESUMED" => self.emit(&Event::Resumed),
            "INTERACTION_CREATE" => {
                if let Some(interaction) = self.interaction(data) {
                    self.interacted(interaction);
                }
            }
            _ => {
                for event in self.cache().apply(kind, &data) {
                    self.emit(&event);
                }
                if matches!(kind, "GUILD_CREATE" | "GUILD_MEMBERS_CHUNK") {
                    self.arrivals.send_modify(|count| *count += 1);
                }
            }
        }
    }

    fn emit(&self, event: &Event) {
        // Cloned, so that a listener may add another without waiting for itself.
        let listeners = self
            .listeners
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        for listener in &listeners {
            listener.on_event(event);
        }
    }

    fn announce_ready(&self) {
        let user = self.cache().me().map(|me| me.tag()).unwrap_or_default();
        let guilds = self.cache().guild_count();
        self.emit(&Event::Ready { user, guilds });
    }

    // --- interactions -----------------------------------------------------------------

    fn interaction(&self, data: Value) -> Option<Interaction> {
        match serde_json::from_value::<InteractionData>(data) {
            Ok(data) => data.interaction(self.outbox.clone()),
            Err(error) => {
                tracing::error!(category = ?error.classify(), "discord.interaction_unreadable");
                None
            }
        }
    }

    fn interacted(self: &Arc<Self>, interaction: Interaction) {
        match interaction.kind {
            InteractionKind::Command | InteractionKind::Autocomplete => {
                self.emit(&Event::Command(interaction));
            }
            InteractionKind::Button | InteractionKind::Form => {
                let views = self.views().clone();
                tokio::spawn(async move { answer_view(&views, &interaction).await });
            }
        }
    }

    // --- the members ------------------------------------------------------------------

    /// Waits for the guilds and all their members, says so, and keeps later guilds complete.
    async fn settle(self: Arc<Self>, sender: MessageSender, ready: mpsc::UnboundedSender<()>) {
        let mut arrivals = self.arrivals.subscribe();
        while self.unavailable_guilds() {
            if timeout(GUILD_WAIT, arrivals.changed()).await.is_err() {
                break;
            }
        }
        self.complete_members(&sender).await;
        let _ = ready.send(());
        loop {
            let _ = timeout(MEMBERS_RETRY, arrivals.changed()).await;
            self.complete_members(&sender).await;
        }
    }

    fn unavailable_guilds(&self) -> bool {
        self.cache()
            .guild_ids()
            .into_iter()
            .any(|id| self.guild(id).is_none())
    }

    async fn complete_members(&self, sender: &MessageSender) {
        for id in self.cache().guild_ids() {
            let Some(guild) = self.guild(id).filter(|guild| !guild.members_complete) else {
                continue;
            };
            let request = json!({
                "op": 8,
                "d": {"guild_id": id.to_string(), "query": "", "limit": 0, "presences": false},
            });
            let mut arrivals = self.arrivals.subscribe();
            if sender.send(request.to_string()).is_err() {
                return;
            }
            let expected = guild.member_count.unwrap_or_default() / MEMBERS_PER_SECOND;
            let patience = MEMBERS_WAIT.max(Duration::from_secs(expected as u64));
            let complete = || self.guild(id).is_none_or(|guild| guild.members_complete);
            let arrived = timeout(patience, async {
                while !complete() && arrivals.changed().await.is_ok() {}
            });
            if arrived.await.is_err() {
                tracing::warn!(guild_id = id, "discord.members_incomplete");
            }
        }
    }

    // --- messages -----------------------------------------------------------------------

    /// Shows "typing" in a channel until the answer is dropped.
    pub fn typing(&self, channel_id: i64) -> Typing {
        let rest = self.rest().clone();
        Typing(tokio::spawn(async move {
            while rest.trigger_typing(channel_id).await.is_ok() {
                tokio::time::sleep(TYPING_EVERY).await;
            }
        }))
    }

    /// Up to `limit` messages of a channel older than `before`, newest first.
    pub async fn history(
        &self,
        channel_id: i64,
        mut before: Option<i64>,
        limit: usize,
    ) -> Rest<Vec<ChatMessage>> {
        let mut read = Vec::new();
        while read.len() < limit {
            let wanted = HISTORY_PAGE.min(limit - read.len());
            let page = self.rest().messages(channel_id, before, wanted).await?;
            let last = page.len() < HISTORY_PAGE;
            before = page.last().map(|message| message.id);
            read.extend(
                page.into_iter()
                    .map(|message| self.cache().place_message(message)),
            );
            if last {
                break;
            }
        }
        Ok(read)
    }

    /// One message as it stands, or `None` when it no longer exists.
    pub async fn message(&self, channel_id: i64, message_id: i64) -> Rest<Option<ChatMessage>> {
        let found = self.rest().message(channel_id, message_id).await?;
        Ok(found.map(|message| self.cache().place_message(message)))
    }
}

async fn answer_view(views: &Views, interaction: &Interaction) {
    if interaction.kind == InteractionKind::Form {
        views
            .submit(interaction.custom_id(), interaction.typed(), interaction)
            .await;
    } else {
        views.press(interaction.custom_id(), interaction).await;
    }
}

/// See [`Client::typing`].
#[derive(Debug)]
pub struct Typing(JoinHandle<()>);

impl Drop for Typing {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Session {
    sender: MessageSender,
    ready: mpsc::UnboundedSender<()>,
    settling: Option<JoinHandle<()>>,
    up: bool,
    close_code: Option<u16>,
}

impl Session {
    fn settle(&mut self, client: &Arc<Client>) {
        if let Some(earlier) = self.settling.take() {
            earlier.abort();
        }
        let settling = client
            .clone()
            .settle(self.sender.clone(), self.ready.clone());
        self.settling = Some(tokio::spawn(settling));
    }

    fn refusal(&self) -> ConnectionError {
        self.close_code
            .map_or(ConnectionError::Closed, ConnectionError::Refused)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(settling) = self.settling.take() {
            settling.abort();
        }
    }
}
