//! The commands Discord is told about, against what discord.py registers.
use cyberfriend_adapters::discord::bot::commands::{global, of_the_guild};
use serde_json::Value;

use crate::support::{Answers, Desk, GUILD, desk};

fn fixture() -> Vec<Value> {
    let raw = include_str!("../fixtures/bot_commands.json");
    serde_json::from_str(raw).unwrap()
}

#[test]
fn every_combination_of_features_registers_what_the_python_release_does() {
    let cases = fixture();
    assert!(cases.len() > 10);
    for case in cases {
        let features = case["features"].as_array().unwrap();
        let accounts = features.iter().any(|name| name == "accounts");
        assert_eq!(global(accounts), case["global"], "{features:?}");
        assert_eq!(of_the_guild(), case["guild"], "{features:?}");
    }
}

/// Both scopes: the guild's registration also takes away the copies there of what is global now.
#[tokio::test]
async fn both_scopes_are_registered_at_startup() {
    let Desk { wire, .. } = desk(&Answers::saying("ok")).await;
    let requests = wire.requests();
    let registered = |path: &str| {
        let puts: Vec<_> = requests
            .iter()
            .filter(|request| request.method == "PUT" && request.path.ends_with(path))
            .map(|request| request.body.clone())
            .collect();
        assert_eq!(puts.len(), 1, "{path}");
        puts[0].clone()
    };
    assert_eq!(registered("/applications/424242/commands"), global(false));
    let guild = format!("/guilds/{GUILD}/commands");
    assert_eq!(registered(&guild), of_the_guild());
}
