//! The argument schema a server advertises travels with its tool.
use cyberfriend_adapters::mcp_client::{
    config::AllowedTool,
    registry::{Registration, ServerDiscovery, register},
    routing::ToolRouter,
    session::{DiscoveredTool, RemoteSessions, SessionFactory},
};
use cyberfriend_core::app::authorization::Arguments;
use serde_json::json;

use super::{
    servers::{Door, serve, stateless},
    support::{arguments, config, github, read_tool, server},
};

fn search_schema() -> Arguments {
    arguments(json!({
        "type": "object",
        "properties": {"query": {"type": "string"}},
        "required": ["query"],
    }))
}

fn registration() -> Registration {
    let advertised = DiscoveredTool {
        input_schema: search_schema(),
        ..read_tool("search_issues", "Search issues by text")
    };
    let discovered = ServerDiscovery {
        name: "github".into(),
        outcome: Ok(vec![advertised]),
    };
    let allowed = vec![AllowedTool::new("github", "search_issues")];
    register(&config(vec![github()], allowed), &[discovered]).unwrap()
}

#[test]
fn a_discovered_tool_carries_the_schema_its_server_advertised() {
    let registration = registration();
    let registered = registration.get("github:search_issues").unwrap();
    assert_eq!(registered.input_schema, search_schema());
}

#[tokio::test]
async fn a_real_mcp_server_supplies_the_schema_it_derives() {
    let probe = serve(stateless(), Door::open()).await;
    let server = server("probe", &probe.mcp(), 5.0);
    let session = RemoteSessions.open(&server).await.unwrap();
    let discovered = session.list_tools().await.unwrap();
    let search = discovered.iter().find(|tool| tool.name == "search_issues");
    let schema = &search.unwrap().input_schema;
    assert_eq!(schema["properties"]["q"], json!({"type": "string"}));
}

#[test]
fn routing_hands_the_schema_on_with_the_name() {
    let router = ToolRouter::new(3).unwrap();
    let routed = router.route("search the issues", &registration());
    let schemas: Vec<_> = routed.tools.iter().map(|tool| &tool.input_schema).collect();
    assert_eq!(schemas, [&search_schema()]);
}
