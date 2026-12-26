//! The slash commands as they are registered, and as Discord reports their use.
//!
//! Commands about the person themselves are global, because Discord never lists a guild's commands in
//! a direct message, which is exactly where `/forget` is looked for. None of them acts on a channel.
//! `/index` and `/unindex` do, so they belong to the guild. They ask for no permission here: Manage
//! Channels may be granted on one channel alone, and is checked when the command runs.
//!
//! The bot answers from one server's archive, so it can be installed there and not by a person.
use anyhow::Context as _;
use cyberfriend_core::ports::schedules::{MAX_INTERVAL_HOURS, MIN_INTERVAL_HOURS};
use serde_json::{Value, json};

const COMMAND: u8 = 1;
const TEXT: u8 = 3;
const INTEGER: u8 = 4;
const CHANNEL: u8 = 7;

/// Where a command can be used.
const IN_GUILD: u8 = 0;
const IN_DIRECT_MESSAGE: u8 = 1;

const INSTALLED_IN_GUILD: u8 = 0;

// --- registering ---------------------------------------------------------------------

fn command(name: &str, description: &str, options: &[Value], contexts: &[u8]) -> Value {
    json!({
        "name": name,
        "description": description,
        "type": COMMAND,
        "options": options,
        "nsfw": false,
        "dm_permission": true,
        "default_member_permissions": null,
        "contexts": contexts,
        "integration_types": [INSTALLED_IN_GUILD],
    })
}

/// Usable in the server and in a direct message.
fn anywhere(name: &str, description: &str, options: &[Value]) -> Value {
    command(name, description, options, &[IN_GUILD, IN_DIRECT_MESSAGE])
}

fn subcommand(name: &str, description: &str, options: &[Value]) -> Value {
    json!({"name": name, "description": description, "type": COMMAND, "options": options})
}

fn option(kind: u8, name: &str, description: &str) -> Value {
    json!({"type": kind, "name": name, "description": description, "required": true})
}

fn choice(name: &str, description: &str, choices: &[(&str, &str)]) -> Value {
    let mut option = option(TEXT, name, description);
    option["choices"] = choices
        .iter()
        .map(|(name, value)| json!({"name": name, "value": value}))
        .collect();
    option
}

fn resolve() -> Value {
    let mut ask = option(
        TEXT,
        "ask",
        "Which one — pick from your own outstanding asks",
    );
    ask["autocomplete"] = json!(true);
    let outcomes = [
        ("Done", "done"),
        ("Not mine", "not_mine"),
        ("This was never a request", "not_a_request"),
    ];
    let outcome = choice("outcome", "What actually happened to it", &outcomes);
    anywhere(
        "resolve",
        "Close or dismiss something I said was asked of you",
        &[ask, outcome],
    )
}

fn schedule() -> Value {
    let hours = format!("How often, in hours ({MIN_INTERVAL_HOURS}-{MAX_INTERVAL_HOURS})");
    let create = [
        option(TEXT, "question", "What I should ask, in your own words"),
        option(INTEGER, "every_hours", &hours),
    ];
    let delete = [option(
        INTEGER,
        "task",
        "The number shown by `/schedule list`",
    )];
    anywhere(
        "schedule",
        "Questions I ask for you on a schedule",
        &[
            subcommand("create", "Ask me something on a schedule", &create),
            subcommand("list", "Show the questions I ask for you", &[]),
            subcommand("delete", "Stop one of your scheduled questions", &delete),
        ],
    )
}

/// Without `create`: an alert is asked for in words and confirmed with a button, which shows what
/// will be watched before anything is.
fn alert() -> Value {
    let delete = [option(
        INTEGER,
        "alert",
        "The number shown by `/alert list`",
    )];
    anywhere(
        "alert",
        "Your alerts (LP range and edge, health factor, BTC/ETH price)",
        &[
            subcommand("list", "Show your alerts", &[]),
            subcommand("delete", "Stop one of your alerts", &delete),
        ],
    )
}

fn account() -> Value {
    let link = "DM me a link to link my CyberdyneAuth account";
    anywhere(
        "account",
        "Your CyberdyneAuth account",
        &[
            subcommand("create", "Create my CyberdyneAuth account", &[]),
            subcommand("link", link, &[]),
        ],
    )
}

/// The commands offered everywhere. `/account` only where accounts can be requested.
pub fn global(accounts: bool) -> Value {
    let scopes = [("This conversation", "here"), ("Everywhere", "everywhere")];
    let settings = [("off", "off"), ("on", "on")];
    let key = "Your CyberWealth connected-app key (cwk_live_...)";
    let mut commands = vec![
        anywhere(
            "ask",
            "Ask about what's been said",
            &[option(TEXT, "question", "What do you want to know?")],
        ),
        resolve(),
        anywhere(
            "forget",
            "Erase what I remember of our conversation",
            &[choice(
                "scope",
                "Just this conversation, or everywhere",
                &scopes,
            )],
        ),
        // On every deployment: this is what stops the one feature that messages people who did not
        // ask.
        anywhere(
            "notifications",
            "Turn direct messages about things asked of you on or off",
            &[choice(
                "setting",
                "Whether I may message you about them",
                &settings,
            )],
        ),
        anywhere(
            "channels",
            "List the channels I archive that you can read",
            &[],
        ),
        schedule(),
        alert(),
        anywhere(
            "suggest",
            "Suggest something I should do",
            &[option(TEXT, "text", "What you'd like me to be able to do")],
        ),
        anywhere("suggestions", "Show your suggestions and their status", &[]),
        anywhere("privacy", "See what I hold about you", &[]),
        // Not even listed in the server, where typing a key would put it in front of the channel.
        command(
            "connect",
            "Connect your CyberWealth key (DM only)",
            &[option(TEXT, "key", key)],
            &[IN_DIRECT_MESSAGE],
        ),
    ];
    if accounts {
        commands.push(account());
    }
    commands.into()
}

/// The commands that act on a channel.
pub fn of_the_guild() -> Value {
    const TEXT_CHANNELS: [u8; 2] = [0, 5];
    let on_channel = |name, description| {
        let mut channel = option(CHANNEL, "channel", "The channel to change");
        channel["channel_types"] = json!(TEXT_CHANNELS);
        let mut command = command(name, description, &[channel], &[IN_GUILD]);
        command["dm_permission"] = json!(false);
        command["integration_types"] = Value::Null;
        command
    };
    json!([
        on_channel(
            "index",
            "Archive a channel so people who can read it can search it",
        ),
        on_channel(
            "unindex",
            "Stop archiving a channel and delete what was archived",
        ),
    ])
}

// --- running -----------------------------------------------------------------------------

/// A use of a command: which one, group first, and what its options were filled in with.
pub(super) struct Invocation<'a> {
    pub path: Vec<&'a str>,
    options: &'a [Value],
}

fn options_of(command: &Value) -> &[Value] {
    let options = command.get("options").and_then(Value::as_array);
    options.map_or(&[], Vec::as_slice)
}

fn name_of(named: &Value) -> Option<&str> {
    named.get("name")?.as_str()
}

impl<'a> Invocation<'a> {
    pub fn read(data: &'a Value) -> anyhow::Result<Self> {
        let mut path = vec![name_of(data).context("a command without a name")?];
        let mut options = options_of(data);
        if let [subcommand] = options
            && subcommand.get("type").and_then(Value::as_u64) == Some(COMMAND.into())
        {
            path.push(name_of(subcommand).context("a subcommand without a name")?);
            options = options_of(subcommand);
        }
        Ok(Self { path, options })
    }

    fn value(&self, name: &str) -> Option<&'a Value> {
        let option = self.options.iter().find(|o| name_of(o) == Some(name))?;
        option.get("value")
    }

    pub fn text(&self, name: &str) -> anyhow::Result<&'a str> {
        let value = self.value(name).and_then(Value::as_str);
        value.with_context(|| format!("the option {name} is missing"))
    }

    pub fn integer(&self, name: &str) -> anyhow::Result<i64> {
        let value = self.value(name).and_then(Value::as_i64);
        value.with_context(|| format!("the option {name} is not a whole number"))
    }

    /// The id of what was picked. Only the id is used: what Discord says about it is looked up again.
    pub fn id(&self, name: &str) -> anyhow::Result<i64> {
        let id = self.text(name)?.parse();
        id.with_context(|| format!("the option {name} is not an id"))
    }

    /// The option being typed, and what stands there so far.
    pub fn being_typed(&self) -> Option<(&'a str, &'a str)> {
        let focused = |option: &&Value| option.get("focused") == Some(&Value::Bool(true));
        let option = self.options.iter().find(focused)?;
        Some((name_of(option)?, option.get("value")?.as_str()?))
    }
}
