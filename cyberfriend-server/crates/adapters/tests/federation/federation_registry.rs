//! Allowlist, namespacing, and the two very different ways a tool goes missing.
use std::time::Duration;

use cyberfriend_adapters::mcp_client::{
    config::{
        AllowedTool, FederationConfig, FederationLimits, ServerConfig, qualify, split_qualified,
    },
    registry::{Registration, ServerDiscovery, register},
    session::DiscoveredTool,
};
use cyberfriend_core::app::authorization::{CredentialScope, ToolEffect};

use super::support::{
    config, declared, github, linear, names, per_requester, read_tool, silent_tool, write_tool,
};

fn both(allowlist: Vec<AllowedTool>) -> FederationConfig {
    config(vec![github(), linear()], allowlist)
}

pub fn answered<const N: usize>(name: &str, tools: [DiscoveredTool; N]) -> ServerDiscovery {
    ServerDiscovery {
        name: name.into(),
        outcome: Ok(tools.into()),
    }
}

fn refused(name: &str) -> ServerDiscovery {
    ServerDiscovery {
        name: name.into(),
        outcome: Err("connection refused".into()),
    }
}

fn rejection(servers: Vec<ServerConfig>, allowlist: Vec<AllowedTool>) -> String {
    let built = FederationConfig::new(servers, allowlist, FederationLimits::default());
    built.unwrap_err().to_string()
}

fn effect(registration: &Registration, name: &str) -> ToolEffect {
    registration.get(name).unwrap().permit.effect
}

#[test]
fn discovered_but_unlisted_tool_is_not_registered() {
    let registration = register(
        &both(vec![AllowedTool::new("github", "search_issues")]),
        &[
            answered(
                "github",
                [
                    read_tool("search_issues", ""),
                    write_tool("close_issue", ""),
                    read_tool("list_repos", ""),
                ],
            ),
            answered("linear", []),
        ],
    )
    .unwrap();
    assert_eq!(registration.names(), names(["github:search_issues"]));
}

#[test]
fn a_tool_added_after_deployment_stays_unavailable() {
    let allowed = both(vec![AllowedTool::new("github", "search_issues")]);
    let search = || read_tool("search_issues", "");
    let before = register(&allowed, &[answered("github", [search()])]).unwrap();
    let after = [search(), write_tool("delete_repo", "")];
    let after = register(&allowed, &[answered("github", after)]).unwrap();
    assert_eq!(before.names(), names(["github:search_issues"]));
    assert_eq!(after.names(), before.names());
}

#[test]
fn listed_tool_missing_from_a_reachable_server_is_a_startup_error() {
    let refused = register(
        &both(vec![AllowedTool::new("github", "search_issues")]),
        &[answered("github", [read_tool("list_repos", "")])],
    )
    .unwrap_err();
    assert_eq!(
        refused.to_string(),
        "configured tools are not provided by their servers: github:search_issues"
    );
}

/// Looks like the case above from a distance, and must not behave the same: a restarting server must
/// not stop the whole deployment from booting.
#[test]
fn listed_tool_behind_an_unreachable_server_degrades_instead() {
    let registration = register(
        &both(vec![AllowedTool::new("github", "search_issues")]),
        &[refused("github")],
    )
    .unwrap();
    assert!(registration.names().is_empty());
    assert_eq!(registration.unavailable_tools, ["github:search_issues"]);
    assert_eq!(registration.unreachable_servers, ["github"]);
    assert!(registration.degraded());
}

#[test]
fn one_unreachable_server_does_not_hide_a_healthy_one() {
    let registration = register(
        &both(vec![
            AllowedTool::new("github", "search_issues"),
            AllowedTool::new("linear", "search"),
        ]),
        &[
            refused("github"),
            answered("linear", [read_tool("search", "")]),
        ],
    )
    .unwrap();
    assert_eq!(registration.names(), names(["linear:search"]));
    assert_eq!(registration.unavailable_tools, ["github:search_issues"]);
}

#[test]
fn same_named_tools_on_two_servers_do_not_collide() {
    let registration = register(
        &both(vec![
            AllowedTool::new("github", "search"),
            AllowedTool::new("linear", "search"),
        ]),
        &[
            answered("github", [read_tool("search", "search github")]),
            answered("linear", [read_tool("search", "search linear")]),
        ],
    )
    .unwrap();
    assert_eq!(
        registration.names(),
        names(["github:search", "linear:search"])
    );
    for server in ["github", "linear"] {
        let tool = registration.get(&qualify(server, "search")).unwrap();
        assert_eq!(tool.permit.server, server);
        assert_eq!(tool.permit.tool, "search");
        assert_eq!(tool.description, format!("search {server}"));
    }
    assert_eq!(
        split_qualified(&qualify("linear", "search")),
        ("linear", "search")
    );
    assert_eq!(split_qualified("no qualifier"), ("", ""));
}

#[test]
fn a_server_name_cannot_forge_a_qualifier() {
    let forged = ServerConfig::new("git:hub", "x", Duration::from_secs(1));
    assert_eq!(
        forged.unwrap_err().to_string(),
        "server name 'git:hub' must be lowercase alphanumeric, '_' or '-', and must not contain ':'"
    );
    let tool = AllowedTool::new("github", "search:issues");
    assert_eq!(
        tool.validate().unwrap_err().to_string(),
        "tool name 'search:issues' must not be empty or contain ':'"
    );
    assert!(rejection(vec![github()], vec![tool]).contains("must not be empty"));
}

#[test]
fn unannotated_tool_counts_as_mutating() {
    let registration = register(
        &both(vec![AllowedTool::new("github", "run_workflow")]),
        &[answered("github", [silent_tool("run_workflow", "")])],
    )
    .unwrap();
    let effect = effect(&registration, "github:run_workflow");
    assert_eq!(effect, ToolEffect::Undetermined);
    assert!(effect.mutates());
}

#[test]
fn a_server_may_tighten_but_not_loosen_the_operators_declaration() {
    let sync = AllowedTool {
        effect: Some(ToolEffect::Mutating),
        ..per_requester("github", "sync", true)
    };
    let peek = declared("github", "peek", ToolEffect::ReadOnly);
    let registration = register(
        &both(vec![sync, peek]),
        &[answered(
            "github",
            [read_tool("sync", ""), write_tool("peek", "")],
        )],
    )
    .unwrap();
    assert_eq!(effect(&registration, "github:sync"), ToolEffect::Mutating);
    assert_eq!(effect(&registration, "github:peek"), ToolEffect::Mutating);
}

#[test]
fn operator_silence_is_not_a_determination_whatever_the_server_claims() {
    let registration = register(
        &both(vec![AllowedTool::new("github", "search")]),
        &[answered("github", [read_tool("search", "")])],
    )
    .unwrap();
    let effect = effect(&registration, "github:search");
    assert_eq!(effect, ToolEffect::Undetermined);
    assert!(effect.mutates());
}

#[test]
fn only_the_operator_can_mark_a_tool_read_only() {
    let registration = register(
        &both(vec![declared("github", "search", ToolEffect::ReadOnly)]),
        &[answered("github", [read_tool("search", "")])],
    )
    .unwrap();
    let effect = effect(&registration, "github:search");
    assert_eq!(effect, ToolEffect::ReadOnly);
    assert!(!effect.mutates());
}

#[test]
fn allowlist_naming_an_unconfigured_server_is_rejected() {
    assert_eq!(
        rejection(vec![github()], vec![AllowedTool::new("jira", "search")]),
        "jira:search names server 'jira', which is not configured"
    );
}

#[test]
fn duplicate_allowlist_entries_are_rejected() {
    let entry = AllowedTool::new("github", "search");
    assert_eq!(
        rejection(vec![github()], vec![entry.clone(), entry]),
        "duplicate allowlist entry github:search"
    );
    assert_eq!(
        rejection(vec![github(), github()], vec![]),
        "duplicate server 'github'"
    );
}

/// Every server member would wield them through the bot.
#[test]
fn ambient_credentials_cannot_be_configured() {
    let ambient = AllowedTool {
        credential: CredentialScope::Ambient,
        ..AllowedTool::new("github", "search")
    };
    assert_eq!(
        rejection(vec![github()], vec![ambient]),
        "github:search: ambient credentials are never granted; use per-requester or a narrow \
         read-only identity"
    );
}

#[test]
fn a_read_only_identity_cannot_be_granted_mutation() {
    let entry = AllowedTool {
        mutation_enabled: true,
        ..AllowedTool::new("github", "close_issue")
    };
    assert_eq!(
        rejection(vec![github()], vec![entry]),
        "github:close_issue: a read-only identity cannot be granted mutation; mutating tools must \
         act per-requester"
    );
}

#[test]
fn declaring_read_only_while_enabling_mutation_is_rejected() {
    let entry = AllowedTool {
        effect: Some(ToolEffect::ReadOnly),
        ..per_requester("github", "search", true)
    };
    assert_eq!(
        rejection(vec![github()], vec![entry]),
        "github:search: declared read-only but mutation_enabled is set"
    );
}

#[test]
fn budgets_must_be_positive() {
    let cases = [
        (
            "max_tools_per_run must be at least 1",
            FederationLimits {
                max_tools_per_run: 0,
                ..FederationLimits::default()
            },
        ),
        (
            "max_result_chars must be at least 1",
            FederationLimits {
                max_result_chars: 0,
                ..FederationLimits::default()
            },
        ),
        (
            "call_timeout_seconds must be positive",
            FederationLimits {
                call_timeout: Duration::ZERO,
                ..FederationLimits::default()
            },
        ),
    ];
    for (expected, limits) in cases {
        let refused = FederationConfig::new(vec![github()], vec![], limits).unwrap_err();
        assert_eq!(refused.to_string(), expected);
    }
}

#[test]
fn empty_configuration_is_valid_and_means_no_federation() {
    let registration = register(&FederationConfig::default(), &[]).unwrap();
    assert!(registration.names().is_empty());
    assert!(!registration.degraded());
}
