use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gamecode_core::codemode::bridge::CodemodeHost;
use gamecode_core::provider::BoxFuture;
use gamecode_core::provider::wire::build_assistant_message;
use gamecode_core::{
    AddonRegistry, Agent, AgentEvent, ApiError, ChatClient, ChatRequest, ChatResponse,
    CodemodeConfig, Config, HooksConfig, McpRegistry, Paths, Profile, SessionStore, ShellEnvPolicy,
    StartOpts, StopReason, ToolCall, ToolCallFunction, Usage, WebClient, edit,
};
use serde_json::{Map, json};
use tempfile::tempdir;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
struct ScriptedClient {
    responses: Arc<Mutex<VecDeque<Result<ChatResponse, ApiError>>>>,
    requests: Arc<Mutex<Vec<ChatRequest>>>,
}

impl ScriptedClient {
    fn new(items: Vec<Result<ChatResponse, ApiError>>) -> Self {
        Self {
            responses: Arc::new(Mutex::new(items.into())),
            requests: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl ChatClient for ScriptedClient {
    fn complete<'a>(
        &'a self,
        req: &'a ChatRequest,
        _events: &'a mpsc::UnboundedSender<AgentEvent>,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ChatResponse, ApiError>> {
        self.requests.lock().unwrap().push(req.clone());
        let next = self.responses.lock().unwrap().pop_front().unwrap();
        Box::pin(async move { next })
    }
}

fn config() -> Config {
    let mut profiles = BTreeMap::new();
    profiles.insert(
        "kimi".into(),
        Profile {
            base_url: "https://example.invalid/v1".into(),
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
        hooks: HooksConfig::default(),
        compaction: Default::default(),
        codemode: CodemodeConfig::default(),
        router: Default::default(),
        mcp_servers: Default::default(),
        profiles,
    }
}

#[test]
fn preview_reports_missing_file_and_successful_execute_writes() {
    let tmp = tempdir().unwrap();
    let missing = edit::EditArgs {
        path: "missing.rs".into(),
        edits: vec![gamecode_edit::TextEdit {
            old_text: "old".into(),
            new_text: "new".into(),
        }],
    };
    let preview = edit::preview(tmp.path(), &missing);
    assert!(preview.error.unwrap().contains("Could not edit file"));

    fs::write(tmp.path().join("main.rs"), "fn main() {\n    old();\n}\n").unwrap();
    let args = edit::EditArgs {
        path: "main.rs".into(),
        edits: vec![gamecode_edit::TextEdit {
            old_text: "old();".into(),
            new_text: "new();".into(),
        }],
    };
    let preview = edit::preview(tmp.path(), &args);
    assert!(preview.error.is_none());
    let diff = edit::execute(preview).expect("write edit");
    assert_eq!(diff.first_changed_line, Some(2));
    assert_eq!(
        fs::read_to_string(tmp.path().join("main.rs")).unwrap(),
        "fn main() {\n    new();\n}\n"
    );
}

#[tokio::test]
async fn agent_emits_edit_preview_and_result_events() {
    let tmp = tempdir().unwrap();
    let workdir = tmp.path().join("repo");
    fs::create_dir_all(&workdir).unwrap();
    fs::write(workdir.join("main.rs"), "fn main() {\n    old();\n}\n").unwrap();

    let call = ToolCall {
        id: "edit-1".into(),
        kind: "function".into(),
        function: ToolCallFunction {
            name: "edit".into(),
            arguments: json!({
                "path": "main.rs",
                "oldText": "old();",
                "newText": "new();"
            })
            .to_string(),
        },
    };
    let client = ScriptedClient::new(vec![
        Ok(ChatResponse {
            assistant: build_assistant_message("", std::slice::from_ref(&call), None, None),
            tool_calls: vec![call],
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
            paths: Paths::under_root(tmp.path().join("gamecode_home")),
            config: config(),
            profile_name: Some("kimi".into()),
            workdir: workdir.clone(),
        },
        client,
        tx,
    )
    .unwrap();

    let outcome = agent
        .run_turn("edit main.rs", CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(outcome.reason, StopReason::Done);
    assert_eq!(
        fs::read_to_string(workdir.join("main.rs")).unwrap(),
        "fn main() {\n    new();\n}\n"
    );

    let mut preview_ok = false;
    let mut result_ok = false;
    while let Ok(event) = rx.try_recv() {
        match event {
            AgentEvent::EditPreview { diff, error, .. } => {
                preview_ok = diff.is_some() && error.is_none();
            }
            AgentEvent::EditResult { diff, error, .. } => {
                result_ok = diff.is_some() && error.is_none();
            }
            _ => {}
        }
    }
    assert!(preview_ok && result_ok);
}

#[tokio::test]
async fn codemode_native_edit_returns_structured_diff() {
    let tmp = tempdir().unwrap();
    let workdir = tmp.path().join("repo");
    fs::create_dir_all(&workdir).unwrap();
    fs::write(workdir.join("main.rs"), "fn main() {\n    old();\n}\n").unwrap();

    let host = CodemodeHost {
        config: config(),
        session_id: "edit-codemode".into(),
        session_root: tmp.path().join("session"),
        workdir: workdir.clone(),
        turn: 1,
        registry: AddonRegistry::default(),
        mcp: McpRegistry::default(),
        web: WebClient::new().unwrap(),
        store: SessionStore::new(tmp.path().join("session/.state/store")),
        client: Arc::new(ScriptedClient::new(vec![])),
        sub_call_seq: Arc::new(AtomicUsize::new(0)),
    };
    let result = host
        .handle_call(
            "edit",
            "",
            json!({ "path": "main.rs", "oldText": "old();", "newText": "new();" }),
            Duration::from_secs(5),
            CancellationToken::new(),
        )
        .await
        .expect("codemode edit");
    assert!(
        result["text"]
            .as_str()
            .unwrap()
            .contains("Successfully replaced 1 block")
    );
    assert_eq!(result["diff"]["first_changed_line"], 2);
    assert_eq!(
        fs::read_to_string(workdir.join("main.rs")).unwrap(),
        "fn main() {\n    new();\n}\n"
    );
}
