//! Commands about the person themselves are offered in direct messages.
//!
//! Discord never lists a server's commands there, and once all of them were a server's.
use std::collections::BTreeSet;

use cyberfriend_adapters::discord::bot::commands::{global, of_the_guild};
use serde_json::Value;

const PERSONAL: [&str; 10] = [
    "ask",
    "resolve",
    "forget",
    "notifications",
    "channels",
    "schedule",
    "alert",
    "suggest",
    "suggestions",
    "privacy",
];
const DM_ONLY: &str = "connect";
const IN_GUILD: u64 = 0;
const IN_DM: u64 = 1;
const USER_INSTALL: u64 = 1;

fn commands(registered: &Value) -> Vec<Value> {
    registered.as_array().unwrap().clone()
}

fn names(commands: &[Value]) -> BTreeSet<&str> {
    commands
        .iter()
        .map(|command| command["name"].as_str().unwrap())
        .collect()
}

fn holds(command: &Value, list: &str, value: u64) -> bool {
    command[list]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| *v == value)
}

#[test]
fn personal_commands_are_global_and_allowed_in_a_dm() {
    let mut registered = commands(&global(false));
    registered.retain(|command| command["name"] != DM_ONLY);
    assert_eq!(names(&registered), BTreeSet::from(PERSONAL));
    for command in &registered {
        let name = &command["name"];
        assert!(holds(command, "contexts", IN_DM), "{name}");
        assert!(holds(command, "contexts", IN_GUILD), "{name}");
        assert!(!holds(command, "integration_types", USER_INSTALL), "{name}");
    }
}

#[test]
fn channel_commands_stay_in_the_server_only() {
    let registered = commands(&of_the_guild());
    assert_eq!(names(&registered), BTreeSet::from(["index", "unindex"]));
}

/// A key typed into a server's command line is in front of the channel.
#[test]
fn connect_is_offered_in_a_dm_and_not_in_the_server() {
    let registered = commands(&global(false));
    let mut connect = registered.iter().filter(|c| c["name"] == DM_ONLY);
    let connect = connect.next().unwrap();
    assert!(holds(connect, "contexts", IN_DM));
    assert!(!holds(connect, "contexts", IN_GUILD));
    assert!(!holds(connect, "integration_types", USER_INSTALL));
}
