//! The operator's command, and that a token is shown there once and nowhere else.
use std::{process::Command, sync::Arc};

use clap::Parser;
use cyberfriend_core::{
    app::tokens::{InMemoryTokenStore, TokenDirectory, TokenStore},
    testing::acl_resolver::FakeAcl,
};
use cyberfriend_server::mcp::{
    auth::Authenticator,
    issue_token::{TokenCommand, execute},
};

use crate::support::{alice, bob, capture_logs, logged};

#[derive(Parser)]
struct Arguments {
    #[command(subcommand)]
    command: TokenCommand,
}

async fn run(store: &dyn TokenStore, arguments: &[&str]) -> String {
    let arguments = [&["issue-token"], arguments].concat();
    let command = Arguments::parse_from(arguments).command;
    let mut out = Vec::new();
    execute(store, command, &mut out).await.unwrap();
    String::from_utf8(out).unwrap()
}

#[tokio::test]
async fn a_token_is_printed_when_issued_and_never_again() {
    capture_logs();
    let store = InMemoryTokenStore::default();
    let printed = run(&store, &["issue", "1001", "--label", "laptop"]).await;
    let (person, token) = printed.trim_end().split_once('\n').unwrap();
    assert_eq!(person, "discord:1001");
    assert!(token.starts_with("cfm_"), "{token}");
    assert_eq!(store.person_for_token(token).await.unwrap(), Some(alice()));

    let record = store.active_tokens().await.unwrap().remove(0);
    let listed = run(&store, &["list"]).await;
    let hash = &record.token_hash[..12];
    assert_eq!(listed, format!("discord:1001  {hash}...  laptop\n"));
    assert!(!format!("{record:?}{}", logged()).contains(token));
}

#[tokio::test]
async fn rotating_and_revoking_concern_one_person() {
    let store = InMemoryTokenStore::default();
    let bobs = store.issue(&bob(), "").await.unwrap();
    let old = store.issue(&alice(), "").await.unwrap();

    let printed = run(&store, &["rotate", "1001"]).await;
    let new = printed.lines().nth(1).unwrap();
    assert_eq!(store.person_for_token(&old.token).await.unwrap(), None);
    assert_eq!(store.person_for_token(new).await.unwrap(), Some(alice()));

    let revoked = run(&store, &["revoke", "1001"]).await;
    assert_eq!(revoked, "revoked 1 token(s) for discord:1001\n");
    assert_eq!(store.person_for_token(new).await.unwrap(), None);
    let still = store.person_for_token(&bobs.token).await.unwrap();
    assert_eq!(still, Some(bob()));
}

#[tokio::test]
async fn debug_output_shows_no_token() {
    let store = Arc::new(InMemoryTokenStore::default());
    let issued = store.issue(&alice(), "laptop").await.unwrap();
    let authenticator = Authenticator::new(store, Arc::new(FakeAcl::default()));
    let shown = format!("{issued:?} {authenticator:?}");
    assert!(!shown.contains(&issued.token), "{shown}");
}

/// The command as an operator runs it.
#[test]
fn the_program_has_the_subcommands_of_the_python_release() {
    let help = |arguments: &[&str]| {
        let program = env!("CARGO_BIN_EXE_cyberfriend");
        let output = Command::new(program).args(arguments).arg("--help").output();
        let output = output.unwrap();
        assert!(output.status.success(), "{arguments:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    assert!(help(&["mcp"]).contains("issue-token"));
    let commands = help(&["mcp", "issue-token"]);
    for command in ["issue", "rotate", "revoke", "list"] {
        assert!(commands.contains(command), "{command}");
        help(&["mcp", "issue-token", command]);
    }
}

/// Without its settings the process says which are missing, and serves nothing.
#[test]
fn the_server_refuses_to_start_without_its_settings() {
    let directory = std::env::temp_dir();
    let output = Command::new(env!("CARGO_BIN_EXE_cyberfriend"))
        .arg("mcp")
        .current_dir(directory)
        .env_clear()
        .output()
        .unwrap();
    assert!(!output.status.success());
    let said = String::from_utf8(output.stderr).unwrap().to_lowercase();
    for setting in ["discord_token", "discord_guild_id", "database_url"] {
        assert!(said.contains(setting), "{setting}: {said}");
    }
}
