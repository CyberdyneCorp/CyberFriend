//! A Discord on this machine: the parts of its REST API and gateway the bot uses.
//!
//! Everything above the wire is the real thing: the connection logs in, identifies, asks for the
//! members and resumes, and messages, buttons and forms go through HTTP. Give the process under test
//! [`DiscordWire::rest_url`] and [`DiscordWire::gateway_url`].
//!
//! The server does what Discord does and no more. The first follow-up to a deferred answer replaces it
//! and takes its visibility, a second answer to one interaction is refused, and a session can be
//! resumed with what it missed.
//!
//! Nothing here uses this project's crates, so any crate's tests can include the file with `#[path]`.
#![allow(dead_code, clippy::unwrap_used)]

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    net::SocketAddr,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use axum::{
    Router,
    body::Bytes,
    extract::{
        State, WebSocketUpgrade,
        ws::{CloseFrame, Message, WebSocket},
    },
    http::{
        HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri,
        header::{AUTHORIZATION, CONNECTION},
    },
    response::{IntoResponse, Response},
    routing::any,
};
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::mpsc, sync::watch, task::JoinHandle};

pub const APP_ID: i64 = 424_242;
pub const BOT_ID: i64 = 900_001;
/// The guild's owner, who is not a member: an owner passes every permission check.
pub const OWNER_ID: i64 = 900_002;
pub const TOKEN: &str = "zzz-discord-bot-token-zzz";

pub const VIEW_CHANNEL: u64 = 1 << 10;
pub const SEND_MESSAGES: u64 = 1 << 11;
pub const READ_MESSAGE_HISTORY: u64 = 1 << 16;
pub const READ: u64 = VIEW_CHANNEL | READ_MESSAGE_HISTORY;

const EPHEMERAL: u64 = 1 << 6;
/// How long a test waits for something to happen before it fails.
const PATIENCE: Duration = Duration::from_secs(8);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via {
    /// Quotes the message it answers.
    Reply,
    /// A plain message in a guild channel.
    Send,
    /// A plain message in direct messages.
    Dm,
    /// The first answer to an interaction.
    Response,
    FollowUp,
    /// The change of a message sent before.
    Edit,
}

/// One message Discord received from the bot, or one change of it.
#[derive(Clone, Debug)]
pub struct Sent {
    pub via: Via,
    pub channel_id: i64,
    pub content: String,
    pub ephemeral: bool,
    pub message_id: i64,
    /// Each button's label and custom id.
    pub buttons: Vec<(String, String)>,
    /// The labels of the buttons that cannot be pressed.
    pub disabled: BTreeSet<String>,
    /// The title and description of each embed.
    pub embeds: Vec<String>,
    /// What was sent, verbatim.
    pub payload: Value,
}

impl Sent {
    /// The content and every embed, as a person reads the message.
    pub fn text(&self) -> String {
        let parts = std::iter::once(&self.content).chain(&self.embeds);
        parts
            .filter(|part| !part.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn labels(&self) -> Vec<&str> {
        self.buttons
            .iter()
            .map(|(label, _)| label.as_str())
            .collect()
    }
}

/// A form somebody was shown.
#[derive(Clone, Debug)]
pub struct ShownForm {
    pub custom_id: String,
    pub title: String,
    pub label: String,
    pub input_id: String,
    pub payload: Value,
}

#[derive(Clone, Debug)]
pub struct Request {
    pub method: String,
    /// With its query.
    pub path: String,
    pub body: Value,
}

struct Failure {
    method: Method,
    path: String,
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: Value,
}

#[derive(Default)]
struct Answered {
    channel_id: i64,
    /// The message a pressed button is on.
    message_id: Option<i64>,
    original: Option<i64>,
    /// Whether the answer still to come is ephemeral.
    thinking: Option<bool>,
    done: bool,
}

struct Socket {
    out: mpsc::UnboundedSender<Message>,
}

#[derive(Default)]
struct World {
    guilds: Vec<Value>,
    users: BTreeMap<i64, Value>,
    direct: BTreeMap<i64, i64>,
    history: BTreeMap<i64, Vec<Value>>,

    requests: Vec<Request>,
    failures: VecDeque<Failure>,
    sent: Vec<Sent>,
    deleted: Vec<i64>,
    forms: Vec<ShownForm>,
    commands: Option<Value>,
    interactions: HashMap<String, Answered>,
    next_id: i64,

    socket: Option<Socket>,
    session: u32,
    sequence: u64,
    log: Vec<(u64, String)>,
    identified: Vec<Value>,
    resumed: Vec<Value>,
    member_requests: usize,
    /// Members left out of `GUILD_CREATE`, and sent only when asked for.
    withhold_members: bool,
    chunk_size: usize,
    refuse_with: Option<u16>,
    forget_sessions: bool,
    silent_about_guilds: bool,
    /// The client language of whoever has another than American English.
    locales: BTreeMap<i64, String>,
    /// Says `Connection: close` on every answer over HTTP.
    closes_connections: bool,
}

struct Shared {
    world: Mutex<World>,
    changed: watch::Sender<u64>,
    address: SocketAddr,
}

pub struct DiscordWire {
    shared: Arc<Shared>,
    server: JoinHandle<()>,
}

impl Drop for DiscordWire {
    fn drop(&mut self) {
        self.server.abort();
    }
}

// --- what a guild is made of ------------------------------------------------------------------

pub fn user(id: i64, name: &str) -> Value {
    json!({"id": id.to_string(), "username": name, "global_name": null, "discriminator": "0"})
}

pub fn member(id: i64, name: &str, roles: &[i64]) -> Value {
    let roles: Vec<String> = roles.iter().map(i64::to_string).collect();
    json!({"user": user(id, name), "nick": null, "roles": roles, "deaf": false, "mute": false,
           "joined_at": "2024-01-01T00:00:00+00:00", "flags": 0})
}

pub fn role(id: i64, name: &str, permissions: u64, position: i64) -> Value {
    json!({"id": id.to_string(), "name": name, "permissions": permissions.to_string(),
           "position": position, "color": 0, "hoist": false, "managed": false, "mentionable": false})
}

/// An overwrite for a role.
pub fn role_overwrite(id: i64, allow: u64, deny: u64) -> Value {
    json!({"id": id.to_string(), "type": 0, "allow": allow.to_string(), "deny": deny.to_string()})
}

/// An overwrite for one member.
pub fn member_overwrite(id: i64, allow: u64, deny: u64) -> Value {
    json!({"id": id.to_string(), "type": 1, "allow": allow.to_string(), "deny": deny.to_string()})
}

pub fn text_channel(id: i64, name: &str, overwrites: &[Value]) -> Value {
    json!({"id": id.to_string(), "type": 0, "name": name, "position": 0, "parent_id": null,
           "permission_overwrites": overwrites})
}

pub fn thread(id: i64, parent: i64, kind: u8) -> Value {
    json!({"id": id.to_string(), "type": kind, "name": "a thread", "parent_id": parent.to_string(),
           "owner_id": OWNER_ID.to_string(), "message_count": 1, "member_count": 1,
           "thread_metadata": {"archived": false, "locked": false, "auto_archive_duration": 60,
                               "archive_timestamp": "2024-01-01T00:00:00+00:00"}})
}

/// A guild with @everyone allowed `everyone`, and the bot among its members.
pub fn guild(
    id: i64,
    everyone: u64,
    roles: &[Value],
    channels: &[Value],
    members: &[Value],
) -> Value {
    let mut all_roles = vec![role(id, "@everyone", everyone, 0)];
    all_roles.extend_from_slice(roles);
    let mut all_members = vec![member(BOT_ID, "cyberfriend", &[])];
    all_members[0]["user"]["bot"] = json!(true);
    all_members.extend_from_slice(members);
    json!({"id": id.to_string(), "name": "the server", "owner_id": OWNER_ID.to_string(),
           "roles": all_roles, "channels": channels, "threads": [], "emojis": [], "features": [],
           "member_count": all_members.len(), "members": all_members, "large": false})
}

/// A message as the gateway and the history of a channel carry it.
pub fn message(id: i64, channel_id: i64, author: &Value, content: &str) -> Value {
    json!({"id": id.to_string(), "channel_id": channel_id.to_string(), "author": author,
           "content": content, "timestamp": "2024-01-01T00:00:00+00:00", "edited_timestamp": null,
           "tts": false, "mention_everyone": false, "mentions": [], "mention_roles": [],
           "attachments": [], "embeds": [], "pinned": false, "type": 0})
}

// --- the server ---------------------------------------------------------------------------------

impl Shared {
    fn world(&self) -> MutexGuard<'_, World> {
        self.world.lock().unwrap()
    }

    fn touched(&self) {
        self.changed.send_modify(|count| *count += 1);
    }

    fn gateway_url(&self) -> String {
        format!("ws://{}", self.address)
    }

    fn dispatch(&self, kind: &str, data: Value) {
        let mut world = self.world();
        world.sequence += 1;
        let event = json!({"op": 0, "s": world.sequence, "t": kind, "d": data}).to_string();
        let sequence = world.sequence;
        world.log.push((sequence, event.clone()));
        if let Some(socket) = &world.socket {
            let _ = socket.out.send(Message::Text(event.into()));
        }
    }

    // --- the gateway --------------------------------------------------------------------

    async fn serve_gateway(self: Arc<Self>, mut socket: WebSocket) {
        let (out, mut queue) = mpsc::unbounded_channel();
        let hello = json!({"op": 10, "d": {"heartbeat_interval": 41_250}, "s": null, "t": null});
        let _ = out.send(Message::Text(hello.to_string().into()));
        loop {
            tokio::select! {
                queued = queue.recv() => {
                    let Some(frame) = queued else { break };
                    let closing = matches!(frame, Message::Close(_));
                    if socket.send(frame).await.is_err() || closing {
                        break;
                    }
                }
                received = socket.recv() => match received {
                    Some(Ok(Message::Text(text))) => {
                        self.gateway_command(&serde_json::from_str(&text).unwrap(), &out);
                    }
                    Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                    Some(Ok(_)) => {}
                },
            }
        }
        let mut world = self.world();
        if world
            .socket
            .as_ref()
            .is_some_and(|current| current.out.same_channel(&out))
        {
            world.socket = None;
        }
        drop(world);
        self.touched();
    }

    fn gateway_command(&self, command: &Value, out: &mpsc::UnboundedSender<Message>) {
        match command["op"].as_u64() {
            Some(1) => {
                let _ = out.send(Message::Text(json!({"op": 11}).to_string().into()));
            }
            Some(2) => self.identify(&command["d"], out),
            Some(6) => self.resume(&command["d"], out),
            Some(8) => self.send_members(&command["d"]),
            _ => {}
        }
        self.touched();
    }

    fn identify(&self, data: &Value, out: &mpsc::UnboundedSender<Message>) {
        let mut world = self.world();
        world.identified.push(data.clone());
        // Some libraries name the kind of the token here as in HTTP; Discord takes both.
        let token = data["token"].as_str().unwrap().trim_start_matches("Bot ");
        let wrong_token = (token != TOKEN).then_some(4004);
        if let Some(code) = world.refuse_with.or(wrong_token) {
            let _ = out.send(close(code));
            return;
        }
        world.session += 1;
        world.sequence = 0;
        world.log.clear();
        world.socket = Some(Socket { out: out.clone() });
        let guilds = world.guilds.clone();
        let bot = json!({"id": BOT_ID.to_string(), "username": "cyberfriend", "bot": true,
                         "discriminator": "0042", "global_name": null});
        let unavailable: Vec<Value> = guilds
            .iter()
            .map(|g| json!({"id": g["id"], "unavailable": true}))
            .collect();
        let ready = json!({"v": 10, "user": bot, "guilds": unavailable,
                           "session_id": format!("session-{}", world.session),
                           "resume_gateway_url": self.gateway_url(), "shard": [0, 1],
                           "application": {"id": APP_ID.to_string(), "flags": 0}});
        let (withheld, silent) = (world.withhold_members, world.silent_about_guilds);
        drop(world);
        self.dispatch("READY", ready);
        for mut guild in guilds.into_iter().filter(|_| !silent) {
            if withheld {
                let members = guild["members"].as_array_mut().unwrap();
                members.truncate(1);
            }
            self.dispatch("GUILD_CREATE", guild);
        }
    }

    fn resume(&self, data: &Value, out: &mpsc::UnboundedSender<Message>) {
        let mut world = self.world();
        world.resumed.push(data.clone());
        let session = format!("session-{}", world.session);
        if world.forget_sessions || data["session_id"] != session.as_str() {
            world.forget_sessions = false;
            let _ = out.send(Message::Text(
                json!({"op": 9, "d": false}).to_string().into(),
            ));
            return;
        }
        let seen = data["seq"].as_u64().unwrap();
        for (_, event) in world.log.iter().filter(|(sequence, _)| *sequence > seen) {
            let _ = out.send(Message::Text(event.clone().into()));
        }
        world.socket = Some(Socket { out: out.clone() });
        drop(world);
        self.dispatch("RESUMED", json!({}));
    }

    fn send_members(&self, data: &Value) {
        let mut world = self.world();
        world.member_requests += 1;
        let guild = world
            .guilds
            .iter()
            .find(|guild| guild["id"] == data["guild_id"]);
        let members = guild.unwrap()["members"].as_array().unwrap().clone();
        let chunks: Vec<_> = members
            .chunks(world.chunk_size)
            .map(<[_]>::to_vec)
            .collect();
        drop(world);
        for (index, members) in chunks.iter().enumerate() {
            let chunk = json!({"guild_id": data["guild_id"], "members": members,
                               "chunk_index": index, "chunk_count": chunks.len()});
            self.dispatch("GUILD_MEMBERS_CHUNK", chunk);
        }
    }

    // --- REST ------------------------------------------------------------------------------

    fn answer(&self, method: &Method, uri: &Uri, headers: &HeaderMap, body: &Bytes) -> Response {
        let body: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let path = uri.path().trim_start_matches("/api/v10").to_owned();
        let query = uri
            .query()
            .map_or_else(String::new, |query| format!("?{query}"));
        let mut world = self.world();
        world.requests.push(Request {
            method: method.to_string(),
            path: format!("{path}{query}"),
            body: body.clone(),
        });
        let planned = world
            .failures
            .iter()
            .position(|f| f.method == *method && path.contains(&f.path));
        if let Some(failure) = planned.and_then(|at| world.failures.remove(at)) {
            return failure.response();
        }
        let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
        let anonymous = matches!(segments[0], "interactions" | "webhooks");
        let ours = headers
            .get(AUTHORIZATION)
            .is_some_and(|sent| *sent == format!("Bot {TOKEN}"));
        if !anonymous && !ours {
            return refused(401, 0, "401: Unauthorized");
        }
        world.rest(method, &segments, &query, &body)
    }
}

fn close(code: u16) -> Message {
    Message::Close(Some(CloseFrame {
        code,
        reason: "".into(),
    }))
}

fn refused(status: u16, code: i64, message: &str) -> Response {
    ok_with(status, &json!({"code": code, "message": message}))
}

fn ok_with(status: u16, body: &Value) -> Response {
    let content_type = [("content-type", "application/json")];
    (
        StatusCode::from_u16(status).unwrap(),
        content_type,
        body.to_string(),
    )
        .into_response()
}

fn nothing() -> Response {
    StatusCode::NO_CONTENT.into_response()
}

impl Failure {
    fn response(self) -> Response {
        let mut response = refused(self.status, 0, "");
        *response.body_mut() = self.body.to_string().into();
        for (name, value) in self.headers {
            let name = HeaderName::from_static(name);
            response
                .headers_mut()
                .insert(name, HeaderValue::from_str(&value).unwrap());
        }
        response
    }
}

fn number(text: &str) -> i64 {
    text.parse().unwrap()
}

impl World {
    fn rest(&mut self, method: &Method, path: &[&str], query: &str, body: &Value) -> Response {
        match (method.as_str(), path) {
            ("GET", ["users", "@me"]) => ok_with(200, &user(BOT_ID, "cyberfriend")),
            ("GET", ["oauth2", "applications", "@me"]) => {
                ok_with(200, &json!({"id": APP_ID.to_string()}))
            }
            ("PUT", ["applications", _, .., "commands"]) => {
                self.commands = Some(body.clone());
                ok_with(200, body)
            }
            ("GET", ["users", id]) => match self.users.get(&number(id)) {
                Some(user) => ok_with(200, user),
                None => refused(404, 10013, "Unknown User"),
            },
            ("POST", ["users", "@me", "channels"]) => {
                let id = number(body["recipient_id"].as_str().unwrap());
                let channel = self.direct_channel(id);
                let recipients = [self.users.get(&id).cloned().unwrap_or(user(id, "someone"))];
                let channel =
                    json!({"id": channel.to_string(), "type": 1, "recipients": recipients});
                ok_with(200, &channel)
            }
            ("POST", ["channels", _, "typing"]) => nothing(),
            ("GET", ["channels", id, "messages"]) => self.page(number(id), query),
            ("GET", ["channels", id, "messages", message]) => {
                let held = self.history.get(&number(id)).into_iter().flatten();
                let mut found = held.filter(|held| held["id"] == **message);
                match found.next() {
                    Some(message) => ok_with(200, message),
                    None => refused(404, 10008, "Unknown Message"),
                }
            }
            ("POST", ["channels", id, "messages"]) => self.post(number(id), body),
            ("PATCH", ["channels", id, "messages", message]) => {
                self.record(Via::Edit, number(id), body, false, number(message))
            }
            ("DELETE", ["channels", _, "messages", message])
            | ("DELETE", ["webhooks", _, _, "messages", message])
                if *message != "@original" =>
            {
                self.deleted.push(number(message));
                nothing()
            }
            ("POST", ["interactions", _, token, "callback"]) => self.respond(token, body),
            ("POST", ["webhooks", _, token]) => self.follow_up(token, body),
            ("PATCH", ["webhooks", _, token, "messages", message]) => {
                self.edit_answer(token, message, body)
            }
            ("DELETE", ["webhooks", _, token, "messages", "@original"]) => {
                let answered = self.interactions.get_mut(*token).unwrap();
                answered.thinking = None;
                let gone = answered.original.or(answered.message_id);
                self.deleted.extend(gone);
                nothing()
            }
            _ => {
                panic!("the bot asked for something this Discord does not have: {method} {path:?}")
            }
        }
    }

    fn new_id(&mut self) -> i64 {
        self.next_id += 1;
        self.next_id
    }

    fn direct_channel(&mut self, user_id: i64) -> i64 {
        if let Some(channel) = self.direct.get(&user_id) {
            return *channel;
        }
        let channel = self.new_id();
        self.direct.insert(user_id, channel);
        channel
    }

    fn is_direct(&self, channel_id: i64) -> bool {
        self.direct.values().any(|channel| *channel == channel_id)
    }

    /// Newest first, as Discord gives them.
    fn page(&self, channel_id: i64, query: &str) -> Response {
        let given = |name: &str| {
            let mut pairs = query
                .trim_start_matches('?')
                .split('&')
                .filter_map(|p| p.split_once('='));
            pairs
                .find(|(key, _)| *key == name)
                .map(|(_, value)| number(value))
        };
        let limit = usize::try_from(given("limit").unwrap()).unwrap();
        assert!(
            (1..=100).contains(&limit),
            "Discord refuses a page of {limit}"
        );
        let before = given("before").unwrap_or(i64::MAX);
        let id = |message: &&Value| number(message["id"].as_str().unwrap());
        let mut messages: Vec<&Value> = self
            .history
            .get(&channel_id)
            .into_iter()
            .flatten()
            .collect();
        messages.retain(|message| id(message) < before);
        messages.sort_by_key(|message| std::cmp::Reverse(id(message)));
        messages.truncate(limit);
        ok_with(200, &json!(messages))
    }

    fn post(&mut self, channel_id: i64, body: &Value) -> Response {
        let via = if body.get("message_reference").is_some() {
            Via::Reply
        } else if self.is_direct(channel_id) {
            Via::Dm
        } else {
            Via::Send
        };
        let id = self.new_id();
        self.record(via, channel_id, body, false, id)
    }

    fn record(
        &mut self,
        via: Via,
        channel_id: i64,
        body: &Value,
        ephemeral: bool,
        message_id: i64,
    ) -> Response {
        self.sent
            .push(sent(via, channel_id, body, ephemeral, message_id));
        ok_with(
            200,
            &json!({"id": message_id.to_string(), "channel_id": channel_id.to_string()}),
        )
    }

    fn respond(&mut self, token: &str, body: &Value) -> Response {
        let new_id = self.new_id();
        let answered = self.interactions.get_mut(token).unwrap();
        if answered.done {
            return refused(400, 40060, "Interaction has already been acknowledged.");
        }
        answered.done = true;
        let (data, channel_id) = (&body["data"], answered.channel_id);
        let ephemeral = data["flags"].as_u64().unwrap_or_default() & EPHEMERAL != 0;
        let mut message_id = answered.message_id;
        match body["type"].as_u64() {
            Some(4) => {
                answered.original = Some(new_id);
                message_id = Some(new_id);
                self.sent
                    .push(sent(Via::Response, channel_id, data, ephemeral, new_id));
            }
            Some(5) => answered.thinking = Some(ephemeral),
            Some(7) => {
                self.sent.push(sent(
                    Via::Edit,
                    channel_id,
                    data,
                    false,
                    message_id.unwrap(),
                ));
            }
            Some(9) => self.forms.push(shown(data)),
            _ => {}
        }
        let message = message_id.map(|id| json!({"id": id.to_string()}));
        ok_with(
            200,
            &json!({"interaction": {}, "resource": {"type": body["type"], "message": message}}),
        )
    }

    fn follow_up(&mut self, token: &str, body: &Value) -> Response {
        let new_id = self.new_id();
        let answered = self.interactions.get_mut(token).unwrap();
        if !answered.done {
            return refused(404, 10015, "Unknown Webhook");
        }
        let asked = body["flags"].as_u64().unwrap_or_default() & EPHEMERAL != 0;
        let ephemeral = answered
            .thinking
            .take()
            .inspect(|_| answered.original = Some(new_id));
        let channel_id = answered.channel_id;
        self.record(
            Via::FollowUp,
            channel_id,
            body,
            ephemeral.unwrap_or(asked),
            new_id,
        )
    }

    fn edit_answer(&mut self, token: &str, message: &str, body: &Value) -> Response {
        let new_id = self.new_id();
        let answered = self.interactions.get_mut(token).unwrap();
        let ephemeral = answered.thinking.take();
        let message_id = match message {
            "@original" => answered.original.or(answered.message_id).unwrap_or(new_id),
            id => number(id),
        };
        let channel_id = answered.channel_id;
        self.record(
            Via::Edit,
            channel_id,
            body,
            ephemeral.unwrap_or(false),
            message_id,
        )
    }
}

fn sent(via: Via, channel_id: i64, body: &Value, ephemeral: bool, message_id: i64) -> Sent {
    let rows = body["components"].as_array().into_iter().flatten();
    let buttons: Vec<&Value> = rows
        .flat_map(|row| row["components"].as_array().unwrap())
        .collect();
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let label = |button: &&&Value| text(&button["label"]);
    let embeds = body["embeds"].as_array().into_iter().flatten();
    Sent {
        via,
        channel_id,
        content: text(&body["content"]),
        ephemeral,
        message_id,
        buttons: buttons
            .iter()
            .map(|b| (label(&b), text(&b["custom_id"])))
            .collect(),
        disabled: buttons
            .iter()
            .filter(|b| b["disabled"] == true)
            .map(|b| label(&b))
            .collect(),
        embeds: embeds
            .map(|e| format!("{}\n{}", text(&e["title"]), text(&e["description"])))
            .collect(),
        payload: body.clone(),
    }
}

fn shown(form: &Value) -> ShownForm {
    let input = &form["components"][0]["components"][0];
    let text = |value: &Value| value.as_str().unwrap().to_owned();
    ShownForm {
        custom_id: text(&form["custom_id"]),
        title: text(&form["title"]),
        label: text(&input["label"]),
        input_id: text(&input["custom_id"]),
        payload: form.clone(),
    }
}

async fn gateway(State(shared): State<Arc<Shared>>, upgrade: WebSocketUpgrade) -> Response {
    upgrade.on_upgrade(|socket| shared.serve_gateway(socket))
}

async fn rest(
    State(shared): State<Arc<Shared>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut response = shared.answer(&method, &uri, &headers, &body);
    if shared.world().closes_connections {
        let close = HeaderValue::from_static("close");
        response.headers_mut().insert(CONNECTION, close);
    }
    shared.touched();
    response
}

// --- what a test does ------------------------------------------------------------------------------

impl DiscordWire {
    /// A Discord with these guilds. Their members are the users it knows.
    pub async fn start(guilds: &[Value]) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let mut world = World {
            guilds: guilds.to_vec(),
            next_id: 1_300_000_000_000_000_000,
            chunk_size: 1000,
            ..World::default()
        };
        for member in guilds
            .iter()
            .flat_map(|guild| guild["members"].as_array().unwrap())
        {
            let user = member["user"].clone();
            world
                .users
                .insert(number(user["id"].as_str().unwrap()), user);
        }
        let shared = Arc::new(Shared {
            world: Mutex::new(world),
            changed: watch::Sender::new(0),
            address: listener.local_addr().unwrap(),
        });
        let router = Router::new()
            .route("/", any(gateway))
            .fallback(rest)
            .with_state(shared.clone());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { shared, server }
    }

    pub fn rest_url(&self) -> String {
        format!("http://{}/api/v10", self.shared.address)
    }

    pub fn gateway_url(&self) -> String {
        self.shared.gateway_url()
    }

    /// Waits until `look` finds something, and fails the test when it never does.
    pub async fn until<T>(&self, what: &str, mut look: impl FnMut(&Self) -> Option<T>) -> T {
        let mut changes = self.shared.changed.subscribe();
        let found = tokio::time::timeout(PATIENCE, async {
            loop {
                if let Some(found) = look(self) {
                    return found;
                }
                // The timeout covers what changes in the process and not here.
                let _ = tokio::time::timeout(Duration::from_millis(20), changes.changed()).await;
            }
        });
        found
            .await
            .unwrap_or_else(|_| panic!("it never happened: {what}"))
    }

    // --- what the bot did -------------------------------------------------------------

    pub fn sent(&self) -> Vec<Sent> {
        self.shared.world().sent.clone()
    }

    /// Waits for the `count`th message, and gives it.
    pub async fn nth(&self, count: usize) -> Sent {
        self.until(&format!("message {count}"), |wire| {
            wire.sent().get(count - 1).cloned()
        })
        .await
    }

    pub fn deleted(&self) -> Vec<i64> {
        self.shared.world().deleted.clone()
    }

    pub fn forms(&self) -> Vec<ShownForm> {
        self.shared.world().forms.clone()
    }

    pub async fn form(&self) -> ShownForm {
        self.until("a form", |wire| wire.forms().last().cloned())
            .await
    }

    /// The commands as the bot synced them.
    pub fn commands(&self) -> Option<Value> {
        self.shared.world().commands.clone()
    }

    pub fn requests(&self) -> Vec<Request> {
        self.shared.world().requests.clone()
    }

    /// The sessions started, each with what it asked for.
    pub fn identified(&self) -> Vec<Value> {
        self.shared.world().identified.clone()
    }

    pub fn resumed(&self) -> Vec<Value> {
        self.shared.world().resumed.clone()
    }

    pub fn member_requests(&self) -> usize {
        self.shared.world().member_requests
    }

    pub fn is_connected(&self) -> bool {
        self.shared.world().socket.is_some()
    }

    // --- what the server does ------------------------------------------------------------

    /// Answers the next request with this method and `path` in its path with an error.
    pub fn fail_next(&self, method: &str, path: &str, status: u16) {
        self.answer_next(
            method,
            path,
            status,
            &[],
            json!({"code": 0, "message": "no"}),
        );
    }

    pub fn answer_next(
        &self,
        method: &str,
        path: &str,
        status: u16,
        headers: &[(&'static str, &str)],
        body: Value,
    ) {
        self.shared.world().failures.push_back(Failure {
            method: method.parse().unwrap(),
            path: path.to_owned(),
            status,
            headers: headers
                .iter()
                .map(|(name, value)| (*name, (*value).to_owned()))
                .collect(),
            body,
        });
    }

    /// Sends members only when asked, `chunk_size` at a time.
    pub fn withhold_members(&self, chunk_size: usize) {
        let mut world = self.shared.world();
        (world.withhold_members, world.chunk_size) = (true, chunk_size);
    }

    /// Names its guilds in `READY` and never describes them.
    pub fn stay_silent_about_guilds(&self) {
        self.shared.world().silent_about_guilds = true;
    }

    /// Closes every new session with `code` at once.
    pub fn refuse_with(&self, code: u16) {
        self.shared.world().refuse_with = Some(code);
    }

    /// The next attempt to resume is refused.
    pub fn forget_session(&self) {
        self.shared.world().forget_sessions = true;
    }

    /// Breaks the connection off.
    pub fn drop_connection(&self, code: u16) {
        let mut world = self.shared.world();
        let socket = world.socket.take().unwrap();
        let _ = socket.out.send(close(code));
    }

    /// Sends an event. While nobody is connected it waits for the session to be resumed.
    pub fn dispatch(&self, kind: &str, data: Value) {
        self.shared.dispatch(kind, data);
    }

    /// Keeps no connection of the REST API open, so that an idle process under test has no task left
    /// but the ones it means to keep.
    pub fn close_connections(&self) {
        self.shared.world().closes_connections = true;
    }

    /// The language of somebody's Discord client.
    pub fn speaks(&self, id: i64, locale: &str) {
        self.shared.world().locales.insert(id, locale.to_owned());
    }

    pub fn knows_user(&self, id: i64, name: &str) {
        self.shared.world().users.insert(id, user(id, name));
    }

    /// Messages of a channel's past.
    pub fn has_history(&self, channel_id: i64, messages: Vec<Value>) {
        self.shared.world().history.insert(channel_id, messages);
    }

    /// The direct messages with someone.
    pub fn direct_channel(&self, user_id: i64) -> i64 {
        self.shared.world().direct_channel(user_id)
    }

    pub fn new_id(&self) -> i64 {
        self.shared.world().new_id()
    }

    /// Somebody writes in a guild channel. Gives the id of the message.
    pub fn channel_message(&self, guild_id: i64, channel_id: i64, by: i64, content: &str) -> i64 {
        let mut message = self.message_by(by, channel_id, content);
        message["guild_id"] = json!(guild_id.to_string());
        self.write(message)
    }

    /// Somebody writes to the bot directly.
    pub fn direct_message(&self, by: i64, content: &str) -> i64 {
        let channel_id = self.direct_channel(by);
        self.write(self.message_by(by, channel_id, content))
    }

    fn message_by(&self, by: i64, channel_id: i64, content: &str) -> Value {
        let mut world = self.shared.world();
        let author = world
            .users
            .get(&by)
            .cloned()
            .unwrap_or_else(|| user(by, "someone"));
        let mut message = message(world.new_id(), channel_id, &author, content);
        if content.contains(&format!("<@{BOT_ID}>")) {
            message["mentions"] = json!([user(BOT_ID, "cyberfriend")]);
        }
        message
    }

    fn write(&self, message: Value) -> i64 {
        let id = number(message["id"].as_str().unwrap());
        self.dispatch("MESSAGE_CREATE", message);
        id
    }

    // --- interactions -----------------------------------------------------------------------

    /// Somebody uses a slash command. `guild_id` is `None` in direct messages.
    pub fn command(&self, by: i64, guild_id: Option<i64>, channel_id: i64, data: Value) {
        self.interact(2, by, guild_id, channel_id, data, None);
    }

    /// The same from a server, without the channel that Discord always names.
    pub fn command_without_channel(&self, by: i64, guild_id: i64, data: Value) {
        let mut interaction = self.interaction(2, by, Some(guild_id), 0, data, None);
        interaction.as_object_mut().unwrap().remove("channel_id");
        self.dispatch("INTERACTION_CREATE", interaction);
    }

    /// Somebody types in an option that Discord asks the bot to complete.
    pub fn autocomplete(&self, by: i64, guild_id: Option<i64>, channel_id: i64, data: Value) {
        self.interact(4, by, guild_id, channel_id, data, None);
    }

    /// Somebody presses the button with this label on a message.
    pub fn press(&self, by: i64, message: &Sent, label: &str) {
        let button = message.buttons.iter().find(|(shown, _)| shown == label);
        let (_, custom_id) = button.unwrap_or_else(|| panic!("no [{label}] in {message:?}"));
        self.press_id(by, message.channel_id, message.message_id, custom_id);
    }

    pub fn press_id(&self, by: i64, channel_id: i64, message_id: i64, custom_id: &str) {
        let data = json!({"custom_id": custom_id, "component_type": 2});
        self.interact(
            3,
            by,
            self.guild_of(channel_id),
            channel_id,
            data,
            Some(message_id),
        );
    }

    /// Somebody fills in a form and sends it.
    pub fn submit(&self, by: i64, channel_id: i64, form: &ShownForm, typed: &str) {
        let input = json!({"type": 4, "custom_id": form.input_id, "value": typed});
        let data = json!({"custom_id": form.custom_id,
                          "components": [{"type": 1, "components": [input]}]});
        self.interact(5, by, self.guild_of(channel_id), channel_id, data, None);
    }

    fn guild_of(&self, channel_id: i64) -> Option<i64> {
        let world = self.shared.world();
        let id = channel_id.to_string();
        let mut guilds = world.guilds.iter();
        let guild = guilds.find(|guild| {
            guild["channels"]
                .as_array()
                .unwrap()
                .iter()
                .any(|channel| channel["id"] == id.as_str())
        });
        guild.map(|guild| number(guild["id"].as_str().unwrap()))
    }

    fn interact(
        &self,
        kind: u8,
        by: i64,
        guild_id: Option<i64>,
        channel_id: i64,
        data: Value,
        message_id: Option<i64>,
    ) {
        let interaction = self.interaction(kind, by, guild_id, channel_id, data, message_id);
        self.dispatch("INTERACTION_CREATE", interaction);
    }

    fn interaction(
        &self,
        kind: u8,
        by: i64,
        guild_id: Option<i64>,
        channel_id: i64,
        data: Value,
        message_id: Option<i64>,
    ) -> Value {
        let mut world = self.shared.world();
        let id = world.new_id();
        let token = format!("interaction-token-{id}");
        let answered = Answered {
            channel_id,
            message_id,
            ..Answered::default()
        };
        world.interactions.insert(token.clone(), answered);
        let who = world
            .users
            .get(&by)
            .cloned()
            .unwrap_or_else(|| user(by, "someone"));
        let locale = world
            .locales
            .get(&by)
            .cloned()
            .unwrap_or_else(|| "en-US".to_owned());
        drop(world);
        let mut interaction = json!({"id": id.to_string(), "application_id": APP_ID.to_string(),
                                     "type": kind, "token": token, "version": 1, "data": data,
                                     "channel_id": channel_id.to_string(), "locale": locale});
        match guild_id {
            Some(guild_id) => {
                interaction["guild_id"] = json!(guild_id.to_string());
                interaction["member"] = json!({"user": who, "nick": null, "roles": []});
            }
            None => interaction["user"] = who,
        }
        if let Some(message_id) = message_id {
            interaction["message"] =
                json!({"id": message_id.to_string(), "channel_id": channel_id.to_string()});
        }
        interaction
    }
}
