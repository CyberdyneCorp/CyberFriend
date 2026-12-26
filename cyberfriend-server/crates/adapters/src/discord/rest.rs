//! Discord's REST API: one client, one place that retries.
//!
//! The retries are discord.py's, for the callers were written against them. A request is tried five
//! times: a 429 waits for as long as Discord says, and a failing gateway (500, 502, 504, 524; for an
//! interaction any 5xx) waits 1, 3, 5, 7 and 9 seconds. Anything else is an error that keeps its
//! status, because "their messages are closed" (403) and "try later" are answered differently. A
//! lost connection is not retried: the message may have arrived.
//!
//! The token is in one header, and nothing here writes a header or the URL of an interaction, which
//! holds a token too.
use std::{
    collections::HashMap,
    fmt,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use reqwest::{
    Method, Response, StatusCode,
    header::{AUTHORIZATION, HeaderMap, HeaderValue},
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::{
    sync::{Mutex as AsyncMutex, watch},
    time::Instant,
};

use super::{
    model::{MessageData, User, snowflake},
    outbound::Body,
};

pub const DISCORD_API: &str = "https://discord.com/api/v10";

const ATTEMPTS: u32 = 5;
const TIMEOUT: Duration = Duration::from_secs(300);
const USER_AGENT: &str = concat!("DiscordBot (cyberfriend, ", env!("CARGO_PKG_VERSION"), ")");
/// How many rate limits are remembered before the idle ones are dropped.
const BUCKETS_KEPT: usize = 1000;

/// The token of the bot, which nothing can print.
#[derive(Clone)]
pub struct BotToken(String);

impl BotToken {
    pub fn new(token: &str) -> Self {
        Self(token.trim().to_owned())
    }

    pub(super) fn reveal(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for BotToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BotToken(***)")
    }
}

const UNKNOWN_MESSAGE: i64 = 10008;

#[derive(Debug, thiserror::Error)]
pub enum RestError {
    /// Discord answered, and refused.
    #[error("Discord answered {status} (code {code}): {message}")]
    Refused {
        status: u16,
        code: i64,
        message: String,
    },
    /// Nothing arrived. The text holds no URL.
    #[error("Discord could not be reached: {0}")]
    Unreachable(String),
    #[error("Discord's answer to {0} is not what was expected")]
    Unexpected(&'static str),
}

impl RestError {
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Refused { status, .. } => Some(*status),
            _ => None,
        }
    }

    /// Discord answered with an error, of whichever kind.
    pub fn is_refusal(&self) -> bool {
        self.status().is_some()
    }

    /// We may not: the person closed their direct messages, or a channel is not ours to write in.
    pub fn is_forbidden(&self) -> bool {
        self.status() == Some(403)
    }

    pub fn is_not_found(&self) -> bool {
        self.status() == Some(404)
    }
}

pub type Rest<T> = Result<T, RestError>;

/// A message we sent, and what it takes to change it later.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SentMessage {
    pub id: i64,
    pub channel_id: i64,
}

#[derive(Deserialize)]
struct SentData {
    #[serde(deserialize_with = "snowflake")]
    id: i64,
    #[serde(deserialize_with = "snowflake")]
    channel_id: i64,
}

#[derive(Deserialize)]
struct WithId {
    #[serde(deserialize_with = "snowflake")]
    id: i64,
}

/// Which limits a request falls under, and which failures are worth another try.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Surface {
    Api,
    /// The answers to an interaction, which need its token and not ours.
    Interaction,
}

struct Call {
    method: Method,
    path: String,
    /// The path with its ids left out, save the ones Discord limits separately.
    route: String,
    surface: Surface,
    body: Option<Value>,
}

impl Call {
    fn new(method: Method, path: String, route: String) -> Self {
        Self {
            method,
            path,
            route,
            surface: Surface::Api,
            body: None,
        }
    }

    fn plain(method: Method, path: String) -> Self {
        let route = path.clone();
        Self::new(method, path, route)
    }

    fn body(mut self, body: Value) -> Self {
        self.body = Some(body);
        self
    }

    fn interaction(mut self) -> Self {
        self.surface = Surface::Interaction;
        self
    }
}

/// A route may be used again at `until`. Holding the lock is what makes requests wait their turn.
type Bucket = Arc<AsyncMutex<Option<Instant>>>;

pub struct RestClient {
    http: reqwest::Client,
    base: String,
    token: BotToken,
    buckets: Mutex<HashMap<String, Bucket>>,
    /// When the limit on everything we send is over.
    paused_until: watch::Sender<Option<Instant>>,
}

impl fmt::Debug for RestClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RestClient")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

impl RestClient {
    /// `base` is the API with its version, [`DISCORD_API`] unless something stands in for Discord.
    pub fn new(base: &str, token: BotToken) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .user_agent(USER_AGENT)
            .build()?;
        Ok(Self {
            http,
            base: base.trim_end_matches('/').to_owned(),
            token,
            buckets: Mutex::default(),
            paused_until: watch::Sender::new(None),
        })
    }

    // --- the account --------------------------------------------------------------

    pub async fn current_user(&self) -> Rest<User> {
        self.read(Call::plain(Method::GET, "/users/@me".into()), "users/@me")
            .await
    }

    pub async fn application_id(&self) -> Rest<i64> {
        let call = Call::plain(Method::GET, "/oauth2/applications/@me".into());
        let application: WithId = self.read(call, "applications/@me").await?;
        Ok(application.id)
    }

    /// Replaces every global command, or every command of one guild, with `commands`.
    pub async fn sync_commands(
        &self,
        application_id: i64,
        guild_id: Option<i64>,
        commands: &Value,
    ) -> Rest<()> {
        let scope = guild_id.map_or_else(String::new, |id| format!("/guilds/{id}"));
        let path = format!("/applications/{application_id}{scope}/commands");
        self.send(Call::plain(Method::PUT, path).body(commands.clone()))
            .await?;
        Ok(())
    }

    // --- people --------------------------------------------------------------------

    pub async fn user(&self, id: i64) -> Rest<User> {
        let call = Call::new(Method::GET, format!("/users/{id}"), "/users/{user}".into());
        self.read(call, "users").await
    }

    /// The channel of our direct messages with someone, opened if it was not.
    pub async fn open_direct_channel(&self, user_id: i64) -> Rest<i64> {
        let call = Call::plain(Method::POST, "/users/@me/channels".into())
            .body(json!({"recipient_id": user_id.to_string()}));
        let channel: WithId = self.read(call, "users/@me/channels").await?;
        Ok(channel.id)
    }

    // --- messages ------------------------------------------------------------------

    pub async fn send_message(
        &self,
        channel_id: i64,
        body: &Body,
        reply_to: Option<&Value>,
    ) -> Rest<SentMessage> {
        let mut payload = body.json();
        if let Some(reference) = reply_to {
            payload["message_reference"] = reference.clone();
        }
        let path = format!("/channels/{channel_id}/messages");
        self.sent(Call::plain(Method::POST, path).body(payload))
            .await
    }

    pub async fn edit_message(&self, message: &SentMessage, body: &Body) -> Rest<()> {
        let call = Self::on_message(Method::PATCH, message.channel_id, message.id);
        self.send(call.body(body.json())).await?;
        Ok(())
    }

    pub async fn delete_message(&self, channel_id: i64, message_id: i64) -> Rest<()> {
        self.send(Self::on_message(Method::DELETE, channel_id, message_id))
            .await?;
        Ok(())
    }

    fn on_message(method: Method, channel_id: i64, message_id: i64) -> Call {
        let route = format!("/channels/{channel_id}/messages/{{message}}");
        Call::new(
            method,
            format!("/channels/{channel_id}/messages/{message_id}"),
            route,
        )
    }

    pub async fn trigger_typing(&self, channel_id: i64) -> Rest<()> {
        let path = format!("/channels/{channel_id}/typing");
        self.send(Call::plain(Method::POST, path)).await?;
        Ok(())
    }

    /// One page of a channel's messages, newest first. At most a hundred.
    pub(super) async fn messages(
        &self,
        channel_id: i64,
        before: Option<i64>,
        limit: usize,
    ) -> Rest<Vec<MessageData>> {
        let route = format!("/channels/{channel_id}/messages");
        let before = before.map_or_else(String::new, |id| format!("&before={id}"));
        let path = format!("{route}?limit={limit}{before}");
        self.read(Call::new(Method::GET, path, route), "messages")
            .await
    }

    /// One message, or `None` when Discord says that there is no such message in the channel.
    pub(super) async fn message(
        &self,
        channel_id: i64,
        message_id: i64,
    ) -> Rest<Option<MessageData>> {
        let call = Self::on_message(Method::GET, channel_id, message_id);
        match self.read(call, "message").await {
            Ok(message) => Ok(Some(message)),
            // Not every 404: one about the channel says nothing about the message.
            Err(RestError::Refused {
                code: UNKNOWN_MESSAGE,
                ..
            }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    // --- interactions --------------------------------------------------------------

    /// The first answer to an interaction. Gives the id of the message, when it made one.
    pub(super) async fn answer_interaction(
        &self,
        interaction_id: i64,
        token: &str,
        answer: Value,
    ) -> Rest<Option<i64>> {
        #[derive(Default, Deserialize)]
        struct Answered {
            #[serde(default)]
            resource: Option<Resource>,
        }
        #[derive(Deserialize)]
        struct Resource {
            #[serde(default)]
            message: Option<WithId>,
        }
        let path = format!("/interactions/{interaction_id}/{token}/callback?with_response=true");
        let route = format!("/interactions/{interaction_id}/callback");
        let call = Call::new(Method::POST, path, route)
            .interaction()
            .body(answer);
        let answered: Answered = serde_json::from_value(self.send(call).await?).unwrap_or_default();
        Ok(answered
            .resource
            .and_then(|resource| resource.message)
            .map(|message| message.id))
    }

    pub(super) async fn follow_up(
        &self,
        application_id: i64,
        token: &str,
        payload: Value,
    ) -> Rest<SentMessage> {
        let path = format!("/webhooks/{application_id}/{token}?wait=true");
        self.sent(Self::on_webhook(Method::POST, path, token).body(payload))
            .await
    }

    /// Changes one of our messages to an interaction. `@original` is the first of them.
    pub(super) async fn edit_answer(
        &self,
        application_id: i64,
        token: &str,
        message: &str,
        body: &Body,
    ) -> Rest<()> {
        let path = format!("/webhooks/{application_id}/{token}/messages/{message}");
        self.send(Self::on_webhook(Method::PATCH, path, token).body(body.json()))
            .await?;
        Ok(())
    }

    pub(super) async fn delete_answer(
        &self,
        application_id: i64,
        token: &str,
        message: &str,
    ) -> Rest<()> {
        let path = format!("/webhooks/{application_id}/{token}/messages/{message}");
        self.send(Self::on_webhook(Method::DELETE, path, token))
            .await?;
        Ok(())
    }

    fn on_webhook(method: Method, path: String, token: &str) -> Call {
        Call::new(method, path, format!("/webhooks/{token}")).interaction()
    }

    // --- one request -----------------------------------------------------------------

    async fn sent(&self, call: Call) -> Rest<SentMessage> {
        let sent: SentData = self.read(call, "messages").await?;
        Ok(SentMessage {
            id: sent.id,
            channel_id: sent.channel_id,
        })
    }

    async fn read<T: DeserializeOwned>(&self, call: Call, what: &'static str) -> Rest<T> {
        let answer = self.send(call).await?;
        serde_json::from_value(answer).map_err(|_| RestError::Unexpected(what))
    }

    async fn send(&self, call: Call) -> Rest<Value> {
        let bucket = self.bucket(&format!("{} {}", call.method, call.route));
        let mut free_at = bucket.lock().await;
        if let Some(until) = free_at.take() {
            tokio::time::sleep_until(until).await;
        }
        let mut refused = RestError::Unexpected("a request");
        for attempt in 0..ATTEMPTS {
            if call.surface == Surface::Api {
                self.wait_for_everyone().await;
            }
            let response = self.request(&call).await?;
            let status = response.status();
            *free_at = exhausted_until(status, response.headers());
            let proxied = response.headers().contains_key("via");
            let answer = Answer::read(response).await?;
            if status.is_success() {
                return Ok(answer.json.unwrap_or(Value::Null));
            }
            let wait = answer.wait(status, proxied, call.surface, attempt);
            refused = answer.refusal(status);
            let Some(wait) = wait else {
                return Err(refused);
            };
            if status == StatusCode::TOO_MANY_REQUESTS {
                self.limited(&call, &answer, wait);
            }
            tokio::time::sleep(wait).await;
        }
        Err(refused)
    }

    async fn request(&self, call: &Call) -> Rest<Response> {
        let mut request = self
            .http
            .request(call.method.clone(), format!("{}{}", self.base, call.path));
        if call.surface == Surface::Api {
            let mut value = HeaderValue::from_str(&format!("Bot {}", self.token.reveal()))
                .map_err(|_| RestError::Unreachable("the token is not valid in a header".into()))?;
            value.set_sensitive(true);
            request = request.header(AUTHORIZATION, value);
        }
        if let Some(body) = &call.body {
            request = request.json(body);
        }
        request.send().await.map_err(unreachable)
    }

    fn limited(&self, call: &Call, answer: &Answer, wait: Duration) {
        // The route, never the path: the path of an interaction holds its token.
        let route = if call.surface == Surface::Api {
            &call.route
        } else {
            "interaction"
        };
        let global = answer.is_global();
        tracing::warn!(
            method = %call.method,
            route,
            retry_after = wait.as_secs_f64(),
            global,
            "discord.rate_limited"
        );
        if global && call.surface == Surface::Api {
            self.paused_until.send_replace(Some(Instant::now() + wait));
        }
    }

    async fn wait_for_everyone(&self) {
        let until = *self.paused_until.borrow();
        if let Some(until) = until {
            tokio::time::sleep_until(until).await;
        }
    }

    fn bucket(&self, key: &str) -> Bucket {
        let mut buckets = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
        if buckets.len() > BUCKETS_KEPT {
            // One in use is held by the request using it, one that is exhausted keeps its time.
            buckets.retain(|_, bucket| {
                Arc::strong_count(bucket) > 1
                    || bucket
                        .try_lock()
                        .is_ok_and(|until| until.is_some_and(|at| at > Instant::now()))
            });
        }
        buckets.entry(key.to_owned()).or_default().clone()
    }
}

fn unreachable(error: reqwest::Error) -> RestError {
    // reqwest names the URL in its text, and the URL of an interaction holds a token.
    let error = error.without_url();
    let cause = std::error::Error::source(&error).map(|cause| format!(": {cause}"));
    RestError::Unreachable(format!("{error}{}", cause.unwrap_or_default()))
}

fn header<T: std::str::FromStr>(headers: &HeaderMap, name: &str) -> Option<T> {
    headers.get(name)?.to_str().ok()?.parse().ok()
}

/// When the route may be used again, if this answer used the last request it allowed.
fn exhausted_until(status: StatusCode, headers: &HeaderMap) -> Option<Instant> {
    let remaining: u64 = header(headers, "x-ratelimit-remaining")?;
    if remaining > 0 || status == StatusCode::TOO_MANY_REQUESTS {
        return None;
    }
    let seconds: f64 = header(headers, "x-ratelimit-reset-after")?;
    Some(Instant::now() + Duration::try_from_secs_f64(seconds).ok()?)
}

/// The body of an answer: JSON where Discord wrote it, text where something in between did.
struct Answer {
    json: Option<Value>,
}

impl Answer {
    async fn read(response: Response) -> Rest<Self> {
        let bytes = response.bytes().await.map_err(unreachable)?;
        Ok(Self {
            json: serde_json::from_slice(&bytes).ok(),
        })
    }

    /// How long to wait before the next try, or `None` when there is no point in one.
    fn wait(
        &self,
        status: StatusCode,
        proxied: bool,
        surface: Surface,
        attempt: u32,
    ) -> Option<Duration> {
        let backoff = Duration::from_secs(1 + 2 * u64::from(attempt));
        match status.as_u16() {
            // Without `Via` the 429 is not Discord's but Cloudflare's, and says we are banned.
            429 if proxied => {
                let seconds = self.json.as_ref()?.get("retry_after")?.as_f64()?;
                Duration::try_from_secs_f64(seconds).ok()
            }
            500 | 502 | 504 | 524 => Some(backoff),
            501.. if surface == Surface::Interaction => Some(backoff),
            _ => None,
        }
    }

    fn is_global(&self) -> bool {
        let global = self.json.as_ref().and_then(|json| json.get("global"));
        global.and_then(Value::as_bool).unwrap_or_default()
    }

    fn refusal(&self, status: StatusCode) -> RestError {
        let field = |name| self.json.as_ref().and_then(|json| json.get(name));
        RestError::Refused {
            status: status.as_u16(),
            code: field("code").and_then(Value::as_i64).unwrap_or_default(),
            message: field("message")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        }
    }
}
