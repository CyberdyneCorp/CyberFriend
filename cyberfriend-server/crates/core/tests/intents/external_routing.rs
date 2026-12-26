//! Requests that name something other than the corpus. The tests of the answer service belong to its
//! own area.
use cyberfriend_core::app::routing::{explicit_web_search, mcp_change_request};

#[test]
fn naming_the_web_is_not_a_request_to_search_it() {
    for text in [
        "search the web for the latest Python release",
        "look up online who maintains FastAPI",
    ] {
        assert!(explicit_web_search(text), "{text:?}");
    }
    for text in [
        "can you search the web?",
        "what did we say about web search in the design doc",
    ] {
        assert!(!explicit_web_search(text), "{text:?}");
    }
}

#[test]
fn mcp_change_requests_are_recognised_in_both_directions() {
    for text in [
        "connect to a new MCP server at https://mcp.example.com",
        "please remove the github mcp server",
    ] {
        assert!(mcp_change_request(text), "{text:?}");
    }
    assert!(!mcp_change_request("what did we decide about the deploy"));
}
