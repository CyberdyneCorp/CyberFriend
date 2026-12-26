//! Guilds, messages and clocks shared by the tests of the connection to Discord.
use std::{
    cell::RefCell,
    collections::BTreeSet,
    io,
    sync::{Arc, Mutex, Once},
    time::Duration,
};

use chrono::{DateTime, TimeZone as _, Utc};
use cyberfriend_adapters::{
    discord::{
        acl::{GuildProvider, PermissionCaches},
        cache::Guild,
        client::{Client, Connection, full_intents},
        model::{
            Author, Channel, ChatMessage, Member, Overwrite, OverwriteKind, Place, Role,
            TEXT_CHANNEL, User,
        },
        permissions::Permissions,
    },
    web::limits::Monotonic,
};
use cyberfriend_core::{
    app::scope::{ScopeProvider, StaticScope},
    domain::identity::{ChannelRef, PersonRef},
};

use crate::wire;

pub const GUILD: i64 = 7;

pub const READ: Permissions = Permissions(wire::READ);

pub fn ch(id: i64) -> ChannelRef {
    ChannelRef::new("discord", id)
}

pub fn person(id: i64) -> PersonRef {
    PersonRef::new("discord", id)
}

pub fn scope(channel_ids: &[i64]) -> Arc<dyn ScopeProvider> {
    Arc::new(StaticScope::new(channel_ids.iter().copied()))
}

// --- guilds ---------------------------------------------------------------------

/// The id of the role with this name.
pub fn role(name: &str) -> i64 {
    match name {
        "infra" => 11,
        "lead" => 12,
        "staff" => 13,
        "poster" => 14,
        _ => panic!("no role is called {name}"),
    }
}

pub fn member(id: i64, roles: &[&str]) -> Member {
    let name = format!("member{id}");
    Member {
        user: User {
            id,
            name,
            ..User::default()
        },
        roles: roles.iter().map(|name| role(name)).collect(),
        ..Member::default()
    }
}

pub fn bot(id: i64, roles: &[&str]) -> Member {
    let mut bot = member(id, roles);
    bot.user.bot = true;
    bot
}

/// A channel nobody reads until something opens it.
pub fn closed(id: i64) -> Channel {
    Channel {
        id,
        kind: TEXT_CHANNEL,
        name: format!("channel{id}"),
        position: 0,
        parent_id: None,
        overwrites: Vec::new(),
    }
}

pub fn public(id: i64) -> Channel {
    open_to(closed(id), OverwriteKind::Role, GUILD)
}

pub fn only_for(id: i64, roles: &[&str]) -> Channel {
    let open = |channel, name: &&str| open_to(channel, OverwriteKind::Role, role(name));
    roles.iter().fold(closed(id), open)
}

pub fn open_to(channel: Channel, kind: OverwriteKind, id: i64) -> Channel {
    overwritten(channel, kind, id, READ, Permissions::NONE)
}

pub fn overwritten(
    mut channel: Channel,
    kind: OverwriteKind,
    id: i64,
    allow: Permissions,
    deny: Permissions,
) -> Channel {
    channel.overwrites.push(Overwrite {
        id,
        kind,
        allow,
        deny,
    });
    channel
}

/// A guild where the roles grant nothing by themselves. Its owner is not a member.
pub fn guild(members: Vec<Member>, channels: Vec<Channel>) -> Guild {
    let role = |(position, id): (i64, i64)| {
        let role = Role {
            id,
            name: format!("role{id}"),
            permissions: Permissions::NONE,
            position,
        };
        (id, role)
    };
    Guild {
        id: GUILD,
        owner_id: Some(wire::OWNER_ID),
        members_complete: true,
        roles: (0..).zip([GUILD, 11, 12, 13, 14]).map(role).collect(),
        members: members
            .into_iter()
            .map(|member| (member.user.id, member))
            .collect(),
        channels: channels
            .into_iter()
            .map(|channel| (channel.id, channel))
            .collect(),
        ..Guild::default()
    }
}

/// A guild the test changes while the resolvers under test hold it.
#[derive(Clone)]
pub struct Held(Arc<Mutex<Guild>>);

impl Held {
    pub fn new(guild: Guild) -> Self {
        Self(Arc::new(Mutex::new(guild)))
    }

    pub fn provider(&self) -> GuildProvider {
        let held = self.0.clone();
        Arc::new(move || Some(Arc::new(held.lock().unwrap().clone())))
    }

    pub fn put(&self, member: Member) {
        self.0
            .lock()
            .unwrap()
            .members
            .insert(member.user.id, member);
    }
}

/// Caches as a process has them once its connection is up.
pub fn attached() -> Arc<PermissionCaches> {
    let caches = PermissionCaches::new();
    caches.attach("a test");
    caches
}

// --- time --------------------------------------------------------------------------

pub fn at(hour: u32, minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, 13, hour, minute, 0).unwrap()
}

/// A monotonic clock that stands still until it is moved.
#[derive(Clone, Default)]
pub struct Ticker(Arc<Mutex<Duration>>);

impl Ticker {
    pub fn clock(&self) -> Monotonic {
        let now = self.0.clone();
        Arc::new(move || *now.lock().unwrap())
    }

    pub fn set(&self, seconds: u64) {
        *self.0.lock().unwrap() = Duration::from_secs(seconds);
    }
}

// --- messages -------------------------------------------------------------------------

pub fn user(id: i64) -> User {
    User {
        id,
        name: format!("member{id}"),
        ..User::default()
    }
}

pub fn bot_user(id: i64) -> User {
    User {
        bot: true,
        ..user(id)
    }
}

/// "hi", said by member 7 in channel 100 at noon.
pub fn raw(id: i64) -> ChatMessage {
    ChatMessage {
        id,
        place: Place::channel(100),
        guild_id: Some(GUILD),
        author: Author {
            user: user(7),
            nick: None,
        },
        content: "hi".to_owned(),
        created_at: at(12, 0),
        edited_at: None,
        mentions: Vec::new(),
        reply_to: None,
        voice: false,
        attachments: Vec::new(),
    }
}

pub fn said(id: i64, content: &str) -> ChatMessage {
    ChatMessage {
        content: content.to_owned(),
        ..raw(id)
    }
}

pub fn by_bot(message: ChatMessage) -> ChatMessage {
    ChatMessage {
        author: Author {
            user: bot_user(9),
            nick: None,
        },
        ..message
    }
}

/// The same message in a public thread of its channel.
pub fn in_thread(message: ChatMessage, thread: i64) -> ChatMessage {
    let place = Place {
        id: thread,
        kind: Some(11),
        thread_of: Some(message.place.id),
    };
    ChatMessage { place, ..message }
}

// --- connections -----------------------------------------------------------------------

/// How to reach a Discord on this machine.
pub fn connection_to(discord: &wire::DiscordWire) -> Connection {
    Connection {
        rest_url: discord.rest_url(),
        gateway_url: Some(discord.gateway_url()),
        ..Connection::new(wire::TOKEN, full_intents())
    }
}

/// A client that has logged in and is connected; the task ends with the test.
pub async fn connected(discord: &wire::DiscordWire) -> Arc<Client> {
    let client = Client::new(connection_to(discord)).unwrap();
    client.login().await.unwrap();
    run(&client);
    let settled = |_: &_| {
        let guild = client.guild(GUILD)?;
        guild.members_complete.then_some(())
    };
    discord.until("the guild and its members", settled).await;
    client
}

pub fn run(client: &Arc<Client>) {
    let client = client.clone();
    tokio::spawn(async move { client.run().await });
}

/// A client nobody runs: it only knows what a test dispatches to it.
pub fn offline() -> Arc<Client> {
    let connection = Connection {
        rest_url: "http://127.0.0.1:9/api/v10".to_owned(),
        ..Connection::new(wire::TOKEN, full_intents())
    };
    Client::new(connection).unwrap()
}

/// Waits until `look` finds something, and fails the test when it never does.
pub async fn until<T>(mut look: impl FnMut() -> Option<T>) -> T {
    for _ in 0..1000 {
        if let Some(found) = look() {
            return found;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("it never happened");
}

pub fn ids(values: &[i64]) -> BTreeSet<i64> {
    values.iter().copied().collect()
}

// --- log lines ----------------------------------------------------------------

thread_local! {
    static CAPTURED: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// The subscriber's writer: to the buffer of the thread, and so of the test, that logs.
struct ThisThread;

impl io::Write for ThisThread {
    fn write(&mut self, line: &[u8]) -> io::Result<usize> {
        CAPTURED.with_borrow_mut(|captured| captured.extend_from_slice(line));
        Ok(line.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Notes what this test logs from here on, fields and other crates included.
///
/// One subscriber for the whole process: with one per test, a log line that another thread is the
/// first to reach stays switched off for every test.
pub fn capture_logs() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::TRACE)
            .with_writer(|| ThisThread)
            .init();
        tracing::callsite::rebuild_interest_cache();
    });
    CAPTURED.take();
}

/// Everything logged since [`capture_logs`].
pub fn logged() -> String {
    String::from_utf8(CAPTURED.take()).unwrap()
}

/// Lets this much time pass at once, for every timer of the test.
pub async fn pass(time: Duration) {
    tokio::time::pause();
    tokio::time::advance(time).await;
    tokio::time::resume();
}

/// What `work` comes to when whatever it sleeps for passes in no time.
pub async fn hurried<T>(work: impl Future<Output = T>) -> T {
    let mut work = std::pin::pin!(work);
    loop {
        tokio::select! {
            done = &mut work => return done,
            () = tokio::time::sleep(Duration::from_millis(20)) => pass(Duration::from_secs(1)).await,
        }
    }
}
