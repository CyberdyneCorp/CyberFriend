//! What the bot says it can do names every command it registers.
use std::collections::BTreeSet;

use cyberfriend_adapters::discord::bot::commands::{global, of_the_guild};
use cyberfriend_core::app::self_description::{ALERTS, ALWAYS_AVAILABLE, NOTIFICATIONS, SCHEDULED};
use serde_json::Value;

const SUBCOMMAND: u64 = 1;

/// The commands as a person types them, with the subcommands of a group instead of the group.
fn typed(command: &Value) -> Vec<String> {
    let name = command["name"].as_str().unwrap();
    let options = command["options"].as_array().into_iter().flatten();
    let subcommands: Vec<_> = options
        .filter(|option| option["type"] == SUBCOMMAND)
        .map(|option| format!("{name} {}", option["name"].as_str().unwrap()))
        .collect();
    if subcommands.is_empty() {
        vec![name.to_owned()]
    } else {
        subcommands
    }
}

/// One that is added and not described goes unmentioned for ever.
#[test]
fn the_described_commands_are_exactly_the_registered_ones() {
    // Without `/account`, which the description leaves to the feature itself.
    let registered = [global(false), of_the_guild()];
    let registered: BTreeSet<String> = registered
        .iter()
        .flat_map(|commands| commands.as_array().unwrap())
        .flat_map(typed)
        .collect();
    let described = [&ALWAYS_AVAILABLE[..], &[NOTIFICATIONS], &SCHEDULED, &ALERTS];
    let described: BTreeSet<String> = described
        .concat()
        .iter()
        .map(|command| command.name.to_owned())
        .collect();
    assert_eq!(described, registered);
}
