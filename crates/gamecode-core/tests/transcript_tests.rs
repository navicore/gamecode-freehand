use std::fs;

use gamecode_core::meter;
use gamecode_core::transcript::{EditCheck, Transcript};
use gamecode_core::{Message, Meta, Pricing, ToolCall, ToolCallFunction, Usage};
use serde_json::Map;
use tempfile::tempdir;

#[test]
fn invalid_json_edit_keeps_previous_items_and_reports_parse_error() {
    let dir = tempdir().expect("tempdir");
    let path = dir.path().join("transcript.json");
    let last_good = dir.path().join("last_good.json");

    let mut t = Transcript::new(path.clone(), last_good);
    t.items.push(Message::user("hello"));
    t.save(true).expect("save");

    fs::write(&path, b"{ not valid json").expect("corrupt");
    let check = t.reload_if_edited("before call").expect("reload");
    assert!(matches!(check, Some(EditCheck::ParseError(_))));
    assert_eq!(t.items.len(), 1);

    // Unchanged broken file does not re-trigger on next check.
    assert!(
        t.reload_if_edited("before call")
            .expect("reload 2")
            .is_none()
    );
}

#[test]
fn repair_unpaired_tool_calls_inserts_missing_tool_results() {
    let dir = tempdir().expect("tempdir");
    let mut t = Transcript::new(
        dir.path().join("transcript.json"),
        dir.path().join("last_good.json"),
    );
    t.items.push(Message::user("run two commands"));
    t.items.push(Message {
        role: "assistant".into(),
        content: None,
        tool_calls: Some(vec![
            ToolCall {
                id: "call_ok".into(),
                kind: "function".into(),
                function: ToolCallFunction {
                    name: "bash".into(),
                    arguments: "{}".into(),
                },
            },
            ToolCall {
                id: "call_missing".into(),
                kind: "function".into(),
                function: ToolCallFunction {
                    name: "bash".into(),
                    arguments: "{}".into(),
                },
            },
        ]),
        tool_call_id: None,
        reasoning_content: None,
        reasoning_details: None,
        extra: Map::new(),
    });
    t.items.push(Message::tool_result("call_ok", "ok"));

    let fixed = t.repair_unpaired_tool_calls();
    assert_eq!(fixed, 1);
    assert!(
        t.items
            .iter()
            .any(|m| { m.role == "tool" && m.tool_call_id.as_deref() == Some("call_missing") })
    );
}

#[test]
fn meter_prefers_usage_cost_and_falls_back_to_profile_pricing() {
    let mut meta = Meta {
        session_id: "s1".into(),
        profile: "kimi".into(),
        model: "kimi-k3.1".into(),
        workdir: "/tmp".into(),
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        turn: 2,
        bash_calls: 1,
        input_tokens: 0,
        cached_tokens: 0,
        output_tokens: 0,
        last_context_tokens: 0,
        cost_usd: 0.0,
        cost_known: true,
        elapsed_s: 0.0,
        transcript_sha: String::new(),
        transcript_edit_pending: false,
        status: "running".into(),
    };
    let pricing = Some(Pricing {
        input_per_m: 2.0,
        cached_input_per_m: 0.2,
        output_per_m: 10.0,
    });
    // Fallback to pricing: (500_000 * 2.0 + 500_000 * 0.2 + 100_000 * 10.0) / 1e6 = 2.10
    meter::record_usage(
        &mut meta,
        &Usage {
            prompt_tokens: 1_000_000,
            cached_tokens: 500_000,
            completion_tokens: 100_000,
            cost_usd: None,
        },
        pricing,
    );
    assert!((meta.cost_usd - 2.10).abs() < 1e-6);

    // Direct usage.cost (OpenRouter) overrides pricing table
    meter::record_usage(
        &mut meta,
        &Usage {
            prompt_tokens: 2000,
            cached_tokens: 1000,
            completion_tokens: 100,
            cost_usd: Some(0.04),
        },
        pricing,
    );
    assert!((meta.cost_usd - 2.14).abs() < 1e-6);

    let line = meter::format_status_line(&meta, Some(128_000), 90.0);
    assert!(line.contains("[harness] turn 2"));
    assert!(line.contains("context 2,000 / 128,000 tokens"));
    assert!(line.contains("$2.14"));
    assert!(line.contains("1.5 min elapsed"));
}
