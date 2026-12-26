use std::process::ExitCode;

use clap::{Parser, Subcommand};
use cyberfriend_adapters::documents::worker;
use cyberfriend_server::{
    admin,
    entrypoints::{self, decisions_backfill::Arguments},
    logging, mcp,
};

/// CyberFriend: chat memory and answers for Discord.
#[derive(Parser)]
#[command(name = "cyberfriend", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create or upgrade the database schema, then exit
    Migrate,
    /// Answer questions on Discord
    Bot,
    /// Capture Discord into the corpus; exactly one runs at a time
    Ingest,
    /// Put history captured before the decision log back in the extraction queue
    DecisionsBackfill(Arguments),
    /// Check that a local health endpoint answers 200
    Probe { url: String },
    /// Serve the admin console
    Admin {
        #[command(subcommand)]
        command: Option<AdminCommand>,
    },
    /// Serve the corpus to MCP clients, each bounded by what its token's person may read
    Mcp {
        #[command(subcommand)]
        command: Option<McpCommand>,
    },
}

#[derive(Subcommand)]
enum AdminCommand {
    /// Issue, list and revoke console credentials
    #[command(subcommand)]
    IssueToken(admin::issue_token::Command),
}

#[derive(Subcommand)]
enum McpCommand {
    /// Issue, rotate or revoke MCP access tokens
    IssueToken {
        #[command(subcommand)]
        command: mcp::issue_token::TokenCommand,
    },
}

fn main() -> anyhow::Result<ExitCode> {
    // Before any thread exists: their stacks would count against the child's memory limit.
    if let Some(code) = worker::run_if_requested(std::env::args()) {
        return Ok(code);
    }
    serve(Cli::parse().command)?;
    Ok(ExitCode::SUCCESS)
}

#[tokio::main]
async fn serve(command: Command) -> anyhow::Result<()> {
    logging::configure(tracing::Level::INFO)?;
    match command {
        Command::Migrate => entrypoints::migrate::run().await,
        Command::Bot => entrypoints::bot::run().await,
        Command::Ingest => entrypoints::ingest::run().await,
        Command::DecisionsBackfill(asked) => entrypoints::decisions_backfill::run(asked).await,
        Command::Probe { url } => entrypoints::probe::run(&url).await,
        Command::Admin { command: None } => entrypoints::admin::run().await,
        Command::Admin {
            command: Some(AdminCommand::IssueToken(command)),
        } => admin::issue_token::run(command).await,
        Command::Mcp { command: None } => entrypoints::mcp::run().await,
        Command::Mcp {
            command: Some(McpCommand::IssueToken { command }),
        } => mcp::issue_token::run(command).await,
    }
}
