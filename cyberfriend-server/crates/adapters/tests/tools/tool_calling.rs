//! The schema the web tools advertise asks for the only kind of query the guard admits.
use cyberfriend_adapters::{
    mcp_client::session::DiscoveredTool,
    web::{
        provider::{WEB_QUERY_SCHEMA, web_tool},
        query::{ARG_ASKED, ARG_QUERY, MAX_QUERY_CHARS, QueryRefusal, check_query},
    },
};
use cyberfriend_core::app::reasoning::ports::ExternalTool;
use serde_json::{Value, json};

use crate::{support::arguments, web_tools::built};

/// Python also checks `DiscoveredTool`, whose schema cannot be left out here.
#[test]
fn a_tool_nobody_described_defaults_to_no_schema_rather_than_to_none() {
    assert!(
        ExternalTool::new("github:x", "github")
            .input_schema
            .is_empty()
    );
}

#[tokio::test]
async fn both_web_providers_advertise_the_query_schema() {
    let tools = built(Some("key"));
    let wikipedia = tools.providers["wikipedia"].list_tools().await.unwrap();
    let serpapi = tools.providers["serpapi"].list_tools().await.unwrap();

    let names: Vec<_> = wikipedia.iter().map(|tool| &*tool.name).collect();
    assert_eq!(names, ["search", "summary"]);
    for tool in wikipedia.iter().chain(&serpapi) {
        assert_eq!(tool.input_schema, *WEB_QUERY_SCHEMA.as_object().unwrap());
    }
}

#[test]
fn the_query_argument_is_the_one_the_provider_actually_reads() {
    let properties = WEB_QUERY_SCHEMA["properties"].as_object().unwrap();
    assert!(properties.keys().eq([ARG_QUERY]));
    assert_eq!(WEB_QUERY_SCHEMA["required"], json!([ARG_QUERY]));
}

/// A field for them would invite the model to write both halves of the comparison.
#[test]
fn the_model_is_never_offered_the_askers_own_words_as_an_argument() {
    assert_eq!(WEB_QUERY_SCHEMA["properties"].get(ARG_ASKED), None);
    assert_eq!(WEB_QUERY_SCHEMA["additionalProperties"], false);
}

#[test]
fn a_schema_conformant_query_can_never_be_refused_for_its_length() {
    let longest = &WEB_QUERY_SCHEMA["properties"][ARG_QUERY]["maxLength"];
    assert_eq!(*longest, MAX_QUERY_CHARS);
}

/// A schema inviting elaboration would make the model obey it and be refused every time.
#[test]
fn the_schema_asks_for_the_only_kind_of_query_the_guard_admits() {
    let asked = "what is the mars rover doing";
    let described = &WEB_QUERY_SCHEMA["properties"][ARG_QUERY]["description"];

    assert!(check_query(asked, "mars rover").is_ok());
    let elaborated = check_query(asked, "mars rover perseverance nasa latest status");
    assert_eq!(
        elaborated.unwrap_err().refusal,
        QueryRefusal::NotFromQuestion
    );
    assert!(described.as_str().unwrap().contains("only words"));
}

#[test]
fn a_provider_may_state_its_own_schema() {
    let own: Value = json!({"type": "object", "properties": {"q": {"type": "string"}}});
    let stated = DiscoveredTool {
        input_schema: arguments(own.clone()),
        ..web_tool("search", "x")
    };
    assert_eq!(stated.input_schema, arguments(own));
    let unstated = web_tool("search", "x").input_schema;
    assert_eq!(unstated, *WEB_QUERY_SCHEMA.as_object().unwrap());
}
