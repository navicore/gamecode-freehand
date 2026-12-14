use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use gamecode_core::provider::BoxFuture;
use gamecode_core::provider::wire::build_assistant_message;
use gamecode_core::{
    Agent, AgentEvent, ApiError, ChatClient, ChatRequest, ChatResponse, Config, HookEntry,
    HooksConfig, Paths, Profile, ShellEnvPolicy, StartOpts, StopReason, ToolCall, ToolCallFunction,
    Usage, hooks,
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

fn config_with_hooks(hooks_cfg: HooksConfig) -> Config {
    let mut profiles = BTreeMap::new();
    profiles.insert(
        "kimi".into(),
        Profile {
            base_url: "https://api.kimi.com/coding/v1".into(),
            api_key_env: String::new(),
            model: "k3.1-pro".into(),
            context_window: Some(128_000),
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
        hooks: hooks_cfg,
        compaction: Default::default(),
        codemode: Default::default(),
        router: Default::default(),
        mcp_servers: Default::default(),
        profiles,
    }
}

#[tokio::test]
async fn pre_bash_blocks_forbidden_command_and_observational_hooks_receive_json() {
    let tmp = tempdir().expect("tempdir");
    let workdir = tmp.path().join("repo");
    fs::create_dir_all(&workdir).expect("mkdir");
    let paths = Paths::under_root(tmp.path().join("gamecode_home"));
    let log_file = tmp.path().join("hook_events.jsonl");
    let marker_file = workdir.join("should_not_exist");

    // pre_bash blocks commands mentioning "git push" with a refusal reason on stderr.
    let pre_cmd = r#"payload=$(cat); case "$payload" in *"git push"*) echo "git push is forbidden" >&2; exit 1;; esac"#;
    let log_cmd = format!("cat >> {}", log_file.display());

    let hooks_cfg = HooksConfig {
        on_session_start: vec![HookEntry::Command(log_cmd.clone())],
        pre_bash: vec![HookEntry::Detailed {
            command: pre_cmd.into(),
            timeout_s: 5.0,
        }],
        post_bash: vec![HookEntry::Command(log_cmd.clone())],
        post_turn: vec![HookEntry::Command(log_cmd)],
    };

    let blocked_call = ToolCall {
        id: "call_block".into(),
        kind: "function".into(),
        function: ToolCallFunction {
            name: "bash".into(),
            arguments: json!({
                "command": format!("git push && touch {}", marker_file.display()),
                "description": "Push to remote"
            })
            .to_string(),
        },
    };
    let ok_call = ToolCall {
        id: "call_ok".into(),
        kind: "function".into(),
        function: ToolCallFunction {
            name: "bash".into(),
            arguments: json!({
                "command": "echo allowed",
                "description": "Echo allowed"
            })
            .to_string(),
        },
    };

    let client = ScriptedClient::new(vec![
        Ok(ChatResponse {
            assistant: build_assistant_message("", std::slice::from_ref(&blocked_call), None, None),
            tool_calls: vec![blocked_call],
            reply: String::new(),
            usage: Usage::default(),
            finish_reason: Some("tool_calls".into()),
        }),
        Ok(ChatResponse {
            assistant: build_assistant_message("", std::slice::from_ref(&ok_call), None, None),
            tool_calls: vec![ok_call],
            reply: String::new(),
            usage: Usage::default(),
            finish_reason: Some("tool_calls".into()),
        }),
        Ok(ChatResponse {
            assistant: build_assistant_message("done", &[], None, None),
            tool_calls: Vec::new(),
            reply: "done".into(),
            usage: Usage::default(),
            finish_reason: Some("stop".into()),
        }),
    ]);

    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut agent = Agent::start(
        StartOpts {
            paths,
            config: config_with_hooks(hooks_cfg),
            profile_name: Some("kimi".into()),
            workdir: workdir.clone(),
        },
        client.clone(),
        tx,
    )
    .expect("start");

    let out = agent
        .run_turn("test hooks", CancellationToken::new())
        .await
        .expect("run");
    assert_eq!(out.reason, StopReason::Done);
    assert!(!marker_file.exists(), "blocked command must not execute");

    // Confirm refusal reason was returned to the model as tool output.
    let req2 = &client.requests()[1];
    let tool_msg = req2
        .messages
        .iter()
        .find(|m| m.tool_call_id.as_deref() == Some("call_block"))
        .expect("blocked tool result");
    let text = tool_msg
        .content
        .as_ref()
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(
        text.contains("blocked by hook: git push is forbidden"),
        "got: {text}"
    );

    // Confirm HookBlocked event was emitted.
    let mut saw_blocked = false;
    while let Ok(ev) = rx.try_recv() {
        if let AgentEvent::HookBlocked { reason, .. } = ev
            && reason.contains("git push is forbidden")
        {
            saw_blocked = true;
        }
    }
    assert!(saw_blocked);

    // Confirm on_session_start, post_bash (for allowed call), and post_turn logged valid JSON.
    let logged = fs::read_to_string(&log_file).expect("read log");
    let events: Vec<String> = logged
        .lines()
        .map(|l| {
            serde_json::from_str::<Value>(l).expect("valid json")["event"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(events, vec!["on_session_start", "post_bash", "post_turn"]);
}

#[tokio::test]
async fn hook_spawning_background_process_does_not_hang_on_pipe_eof() {
    let dir = tempdir().expect("tempdir");
    let hooks_cfg = HooksConfig {
        post_turn: vec![HookEntry::Detailed {
            command: "(sleep 2 >/dev/null 2>&1 &); exit 0".into(),
            timeout_s: 5.0,
        }],
        ..Default::default()
    };
    let started = Instant::now();
    let res = hooks::run_event(&hooks_cfg, "post_turn", Map::new(), dir.path(), false).await;
    assert!(res.is_none());
    assert!(
        started.elapsed().as_secs_f64() < 1.5,
        "hook waited for background child: {:?}",
        started.elapsed()
    );
}
