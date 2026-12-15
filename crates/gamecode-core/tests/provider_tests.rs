use std::collections::BTreeMap;

use gamecode_core::provider::sse::SseAccumulator;
use gamecode_core::provider::wire::{build_request_body, parse_json_response};
use gamecode_core::{AgentEvent, ChatRequest, Message, Profile, ToolCall, ToolCallFunction};
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;

fn sample_profile(echo_reasoning: bool, fill_empty_reasoning: bool) -> Profile {
    let mut extra_body = Map::new();
    extra_body.insert("reasoning_effort".into(), json!("medium"));
    Profile {
        base_url: "https://api.moonshot.ai/v1".into(),
        api_key_env: "MOONSHOT_API_KEY".into(),
        model: "kimi-k3.1".into(),
        context_window: Some(128_000),
        echo_reasoning,
        fill_empty_reasoning,
        extra_headers: BTreeMap::new(),
        extra_body,
        pricing: None,
    }
}

#[test]
fn sse_merges_content_reasoning_details_tool_calls_and_usage_cost() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut acc = SseAccumulator::default();

    let stream = concat!(
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"plan \"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"reasoning_details\":[{\"index\":0,\"type\":\"reasoning.text\",\"text\":\"step1 \"}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"reasoning_details\":[{\"index\":0,\"type\":\"reasoning.text\",\"text\":\"step2\",\"signature\":\"sig_abc\"}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"Checking \"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"files.\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"bash\",\"arguments\":\"{\\\"command\\\":\\\"ls\\\"\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\",\\\"description\\\":\\\"List files\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":1200,\"completion_tokens\":80,\"prompt_tokens_details\":{\"cached_tokens\":900},\"cost\":0.0123}}\n\n",
        "data: [DONE]\n\n",
    );

    // Feed in awkward small slices to test line buffering across chunk boundaries.
    let mut done = false;
    for chunk in stream.as_bytes().chunks(17) {
        if acc.push_bytes(chunk, &tx).expect("valid SSE") {
            done = true;
            break;
        }
    }
    assert!(done);
    let resp = acc.finish();

    assert_eq!(resp.reply, "Checking files.");
    assert_eq!(resp.assistant.reasoning_content.as_deref(), Some("plan "));
    assert_eq!(resp.finish_reason.as_deref(), Some("tool_calls"));
    assert_eq!(resp.usage.prompt_tokens, 1200);
    assert_eq!(resp.usage.cached_tokens, 900);
    assert_eq!(resp.usage.completion_tokens, 80);
    assert_eq!(resp.usage.cost_usd, Some(0.0123));

    let details = resp
        .assistant
        .reasoning_details
        .as_ref()
        .expect("reasoning_details preserved");
    assert_eq!(details.len(), 1);
    assert_eq!(details[0]["text"], "step1 step2");
    assert_eq!(details[0]["signature"], "sig_abc");

    assert_eq!(resp.tool_calls.len(), 1);
    assert_eq!(resp.tool_calls[0].id, "call_1");
    assert_eq!(resp.tool_calls[0].function.name, "bash");
    assert_eq!(
        resp.tool_calls[0].function.arguments,
        r#"{"command":"ls","description":"List files"}"#
    );

    let mut text_deltas = String::new();
    let mut reasoning_deltas = String::new();
    while let Ok(ev) = rx.try_recv() {
        match ev {
            AgentEvent::TextDelta(t) => text_deltas.push_str(&t),
            AgentEvent::ReasoningDelta(r) => reasoning_deltas.push_str(&r),
            _ => {}
        }
    }
    assert_eq!(text_deltas, "Checking files.");
    assert_eq!(reasoning_deltas, "plan ");
}

#[test]
fn sse_surfaces_mid_stream_error_object() {
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut acc = SseAccumulator::default();
    let chunk = b"data: {\"error\":{\"message\":\"upstream overloaded\"}}\n\n";
    let err = acc.push_bytes(chunk, &tx).unwrap_err();
    assert!(err.body.contains("upstream overloaded"));
}

#[test]
fn wire_builder_echoes_fills_and_strips_reasoning() {
    let assistant_with_call = Message {
        role: "assistant".into(),
        content: None,
        tool_calls: Some(vec![ToolCall {
            id: "c1".into(),
            kind: "function".into(),
            function: ToolCallFunction {
                name: "bash".into(),
                arguments: "{}".into(),
            },
        }]),
        tool_call_id: None,
        reasoning_content: None,
        reasoning_details: Some(vec![json!({"type": "reasoning.text", "text": "hi"})]),
        extra: Map::new(),
    };

    // fill_empty_reasoning = true -> fills "" on tool_call turn for Moonshot/DeepSeek
    let req_fill = ChatRequest {
        system_prompt: "sys".into(),
        messages: vec![Message::user("go"), assistant_with_call.clone()],
        profile: sample_profile(true, true),
        include_tools: true,
    };
    let body = build_request_body(&req_fill);
    assert_eq!(body["reasoning_effort"], "medium");
    assert_eq!(body["messages"][0]["role"], "system");
    assert_eq!(body["messages"][2]["reasoning_content"], "");
    assert!(body["messages"][2]["reasoning_details"].is_array());
    assert_eq!(body["tools"][0]["function"]["name"], "bash");
    assert_eq!(body["tools"][1]["function"]["name"], "edit");
    assert_eq!(body["tools"][2]["function"]["name"], "codemode");
    assert!(gamecode_core::DEFAULT_PROMPT.contains("Tools: bash, edit, codemode"));

    // echo_reasoning = false -> strips reasoning fields completely
    let req_strip = ChatRequest {
        system_prompt: "sys".into(),
        messages: vec![assistant_with_call],
        profile: sample_profile(false, true),
        include_tools: true,
    };
    let stripped = build_request_body(&req_strip);
    assert_eq!(stripped["messages"][1].get("reasoning_content"), None);
    assert_eq!(stripped["messages"][1].get("reasoning_details"), None);
}

#[test]
fn parse_non_streaming_json_fallback() {
    let raw: Value = json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": "all done",
                "reasoning_content": "thought"
            },
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 50,
            "completion_tokens": 10,
            "cost": 0.001
        }
    });
    let resp = parse_json_response(&raw).expect("valid json response");
    assert_eq!(resp.reply, "all done");
    assert_eq!(resp.assistant.reasoning_content.as_deref(), Some("thought"));
    assert_eq!(resp.usage.cost_usd, Some(0.001));
}
