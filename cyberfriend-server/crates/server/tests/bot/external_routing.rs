//! A request for the web, through the answer service the bot is composed with.
use std::sync::Arc;

use cyberfriend_core::{
    app::{
        clock::fixed_clock,
        reasoning::ports::{ExternalTool, ToolCall, ToolCompletion, ToolOutcome},
    },
    ports::answers::AnswerService,
    testing::{
        reasoning::{FakeRetrieval, evidence, question},
        tool_surface::{ScriptedSurface, object},
    },
};
use cyberfriend_server::composition::build_answers;
use serde_json::json;

use crate::support::{Chat, now};

#[tokio::test]
async fn the_bot_s_answer_constructor_routes_an_explicit_web_request_outside() {
    let search = "serpapi:search";
    let surface = Arc::new(ScriptedSurface {
        tools: vec![ExternalTool::new(search, "serpapi")],
        completion: Ok(ToolCompletion {
            call: Some(ToolCall {
                name: search.into(),
                arguments: object(json!({"query": "python release"})),
                call_id: "w1".into(),
            }),
            ..ToolCompletion::default()
        }),
        outcome: Ok(ToolOutcome {
            invoked: true,
            source_system: "web".into(),
            text: "Python 3.14.0 is the newest major release.".into(),
            attribution: "SerpApi".into(),
            ..ToolOutcome::default()
        }),
        ..ScriptedSurface::default()
    });
    let retrieval = FakeRetrieval::serving([vec![evidence(1)]]);
    let chat = Arc::new(Chat::default());
    let clock = fixed_clock(now());
    let answers = build_answers(retrieval.clone(), chat, Some(surface.clone()), clock);

    let asked = question("search the web for the latest Python release");
    let answer = answers.answer(&asked).await.unwrap();

    assert_eq!(retrieval.count(), 0);
    assert_eq!(surface.invocations.get().len(), 1);
    let refusal = cyberfriend_core::app::reasoning::service::MCP_CHANGE_REFUSAL;
    assert_ne!(answer.text, refusal);
}
