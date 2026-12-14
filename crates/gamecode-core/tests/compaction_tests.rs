use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::sync::{Arc, Mutex};

use gamecode_core::compaction;
use gamecode_core::provider::BoxFuture;
use gamecode_core::provider::wire::build_assistant_message;
use gamecode_core::{
    Agent, AgentEvent, ApiError, ChatClient, ChatRequest, ChatResponse, CompactionConfig, Config,
    Message, Paths, Profile, ShellEnvPolicy, StartOpts, StopReason, ToolCall, ToolCallFunction,
    Usage,
};
use serde_json::{Map, Value, json};
use tempfile::tempdir;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
struct ScriptedClient {
    responses: Arc<Mutex<VecDeque<Result<ChatResponse, ApiError>>>>,
    seen_requests: Arc<Mutex<Vec<ChatRequest>>>,
}

impl ScriptedClient {
    fn new(items: Vec<Result<ChatResponse, ApiError>>) -> Self {
        Self {
            responses: Arc::new(Mutex::new(items.into())),
            seen_requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn requests(&self) -> Vec<ChatRequest> {
        self.seen_requests.lock().expect("lock").clone()
    }
}

impl ChatClient for ScriptedClient {
    fn complete<'a>(
        &'a self,
        req: &'a ChatRequest,
        _events: &'a mpsc::UnboundedSender<AgentEvent>,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ChatResponse, ApiError>> {
        self.seen_requests.lock().expect("lock").push(req.clone());
        let next = self
            .responses
            .lock()
            .expect("lock")
            .pop_front()
            .expect("missing scripted response");
        Box::pin(async move { next })
    }
}

fn config_with_compaction(compaction: CompactionConfig) -> Config {
    let mut profiles = BTreeMap::new();
    profiles.insert(
        "kimi".into(),
        Profile {
            base_url: "https://api.kimi.com/coding/v1".into(),
            api_key_env: String::new(),
            model: "k3.1-pro".into(),
            context_window: Some(1000),
            echo_reasoning: true,
            fill_empty_reasoning: true,
            extra_headers: BTreeMap::new(),
            extra_body: Map::new(),
            pricing: None,
        },
    );
    Config {
        default_profile: "kimi".into(),
        bash_timeout_s: 30,
        tool_output_max_chars: 40_000,
        stall_timeout_s: 30,
        max_turns: Some(10),
        max_cost_usd: None,
        shell_env: ShellEnvPolicy::default(),
        skill_dirs: Vec::new(),
        addon_dirs: Vec::new(),
        command_dirs: Vec::new(),
        hooks: Default::default(),
        compaction,
        codemode: Default::default(),
        router: Default::default(),
        mcp_servers: Default::default(),
        profiles,
    }
}

#[test]
fn prepare_plan_never_splits_tool_call_from_tool_result() {
    let call = ToolCall {
        id: "c1".into(),
        kind: "function".into(),
        function: ToolCallFunction {
            name: "bash".into(),
            arguments: r#"{"command":"ls","description":"List"}"#.into(),
        },
    };
    let items = vec![
        Message::user("first task ".repeat(40)),
        build_assistant_message("", std::slice::from_ref(&call), None, None),
        Message::tool_result("c1", "big tool output ".repeat(50)),
        Message::user("follow up question"),
    ];

    // Even with a tiny keep_recent_tokens budget, cut cannot land at index 2 (the tool result).
    let plan = compaction::prepare_plan(&items, 10).expect("plan exists");
    assert_ne!(
        plan.cut_index, 2,
        "must not separate tool_calls from tool result"
    );
    assert!(plan.cut_index == 1 || plan.cut_index == 3);
}

#[tokio::test]
async fn overflow_triggers_forced_compaction_without_tools_and_retries() {
    let tmp = tempdir().expect("tempdir");
    let workdir = tmp.path().join("repo");
    fs::create_dir_all(&workdir).expect("mkdir");
    let paths = Paths::under_root(tmp.path().join("gamecode_home"));

    let call = ToolCall {
        id: "c1".into(),
        kind: "function".into(),
        function: ToolCallFunction {
            name: "bash".into(),
            arguments: json!({"command": "echo hi", "description": "Print hi"}).to_string(),
        },
    };

    // Turn 1: bash call succeeds (creates history).
    // Turn 2: API fails with context_length_exceeded -> forced compaction call (no tools!) -> retry succeeds.
    let client = ScriptedClient::new(vec![
        Ok(ChatResponse {
            assistant: build_assistant_message("", std::slice::from_ref(&call), None, None),
            tool_calls: vec![call],
            reply: String::new(),
            usage: Usage::default(),
            finish_reason: Some("tool_calls".into()),
        }),
        Err(ApiError::http(
            400,
            "context_length_exceeded: prompt is too long".into(),
            None,
        )),
        Ok(ChatResponse {
            assistant: build_assistant_message("## Goal\nCompacted checkpoint", &[], None, None),
            tool_calls: Vec::new(),
            reply: "## Goal\nCompacted checkpoint".into(),
            usage: Usage::default(),
            finish_reason: Some("stop".into()),
        }),
        Ok(ChatResponse {
            assistant: build_assistant_message("Finished after compaction", &[], None, None),
            tool_calls: Vec::new(),
            reply: "Finished after compaction".into(),
            usage: Usage::default(),
            finish_reason: Some("stop".into()),
        }),
    ]);

    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut agent = Agent::start(
        StartOpts {
            paths,
            config: config_with_compaction(CompactionConfig {
                enabled: false,
                threshold_tokens: None,
                reserve_tokens: 200,
                keep_recent_tokens: 1,
            }),
            profile_name: Some("kimi".into()),
            workdir,
        },
        client.clone(),
        tx,
    )
    .expect("start");

    let out = agent
        .run_turn("start work", CancellationToken::new())
        .await
        .expect("run");
    assert_eq!(out.reason, StopReason::Done);
    assert_eq!(out.reply, "Finished after compaction");

    let reqs = client.requests();
    assert_eq!(reqs.len(), 4);
    // Request 3 is the summarization call: must NOT include tool definitions.
    assert!(!reqs[2].include_tools);
    // Request 4 is the retried turn: must start with the <summary> checkpoint.
    let first_msg = reqs[3].messages[0]
        .content
        .as_ref()
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(first_msg.contains("<summary>") && first_msg.contains("Compacted checkpoint"));

    // Pre-compaction archive must be written under .state/.
    assert!(
        agent
            .session_root()
            .join(".state")
            .join("compacted_t002.json")
            .is_file()
    );

    let mut saw_compacted = false;
    while let Ok(ev) = rx.try_recv() {
        if matches!(ev, AgentEvent::Compacted { forced: true, .. }) {
            saw_compacted = true;
        }
    }
    assert!(saw_compacted);
}

#[tokio::test]
async fn double_overflow_stops_gracefully_with_context_full() {
    let tmp = tempdir().expect("tempdir");
    let workdir = tmp.path().join("repo");
    fs::create_dir_all(&workdir).expect("mkdir");
    let paths = Paths::under_root(tmp.path().join("gamecode_home"));

    // Single-message turn cannot be split -> compaction returns false -> StopReason::ContextFull.
    let client = ScriptedClient::new(vec![Err(ApiError::http(
        400,
        "maximum context length exceeded".into(),
        None,
    ))]);

    let (tx, _rx) = mpsc::unbounded_channel();
    let mut agent = Agent::start(
        StartOpts {
            paths,
            config: config_with_compaction(CompactionConfig::default()),
            profile_name: Some("kimi".into()),
            workdir,
        },
        client,
        tx,
    )
    .expect("start");

    let out = agent
        .run_turn("huge single prompt", CancellationToken::new())
        .await
        .expect("run");
    assert_eq!(out.reason, StopReason::ContextFull);
}
