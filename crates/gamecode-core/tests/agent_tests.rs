use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::sync::{Arc, Mutex};

use gamecode_core::provider::BoxFuture;
use gamecode_core::provider::wire::build_assistant_message;
use gamecode_core::{
    Agent, AgentEvent, ApiError, ChatClient, ChatRequest, ChatResponse, Config, CoreError, Paths,
    Pricing, Profile, ResumeOpts, ShellEnvPolicy, StartOpts, StopReason, ToolCall,
    ToolCallFunction, Usage,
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
            .expect("scripted response missing");
        Box::pin(async move { next })
    }
}

fn test_config() -> Config {
    let mut profiles = BTreeMap::new();
    profiles.insert(
        "kimi".into(),
        Profile {
            base_url: "https://api.moonshot.ai/v1".into(),
            api_key_env: String::new(),
            model: "kimi-k3.1".into(),
            context_window: Some(128_000),
            echo_reasoning: true,
            fill_empty_reasoning: true,
            extra_headers: BTreeMap::new(),
            extra_body: Map::new(),
            pricing: Some(Pricing {
                input_per_m: 2.0,
                cached_input_per_m: 0.2,
                output_per_m: 10.0,
            }),
        },
    );
    profiles.insert(
        "flash".into(),
        Profile {
            base_url: "https://openrouter.ai/api/v1".into(),
            api_key_env: String::new(),
            model: "deepseek/deepseek-flash".into(),
            context_window: Some(64_000),
            echo_reasoning: true,
            fill_empty_reasoning: false,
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
        compaction: Default::default(),
        codemode: Default::default(),
        router: Default::default(),
        mcp_servers: Default::default(),
        profiles,
    }
}

fn bash_response(call_id: &str, cmd: &str, desc: &str, usage: Usage) -> ChatResponse {
    let call = ToolCall {
        id: call_id.into(),
        kind: "function".into(),
        function: ToolCallFunction {
            name: "bash".into(),
            arguments: json!({ "command": cmd, "description": desc }).to_string(),
        },
    };
    let assistant = build_assistant_message("", std::slice::from_ref(&call), None, None);
    ChatResponse {
        assistant,
        tool_calls: vec![call],
        reply: String::new(),
        usage,
        finish_reason: Some("tool_calls".into()),
    }
}

fn text_response(reply: &str, usage: Usage) -> ChatResponse {
    let assistant = build_assistant_message(reply, &[], None, None);
    ChatResponse {
        assistant,
        tool_calls: Vec::new(),
        reply: reply.into(),
        usage,
        finish_reason: Some("stop".into()),
    }
}

#[tokio::test]
async fn mid_turn_transcript_edit_preserves_tail_and_400_reverts_to_last_good() {
    let tmp = tempdir().expect("tempdir");
    let workdir = tmp.path().join("repo");
    fs::create_dir_all(&workdir).expect("mkdir");
    let paths = Paths::under_root(tmp.path().join("gamecode_home"));

    // Turn 1: bash rewrites $GAMECODE_SESSION/transcript.json with a pruned item.
    // Turn 2: API rejects edited transcript with HTTP 400 -> harness auto-reverts to last_good.
    // Turn 3: API accepts reverted transcript and replies.
    let edit_cmd = r#"printf '{"items":[{"role":"user","content":"pruned"}]}' > "$GAMECODE_SESSION/transcript.json""#;
    let client = ScriptedClient::new(vec![
        Ok(bash_response(
            "call_edit",
            edit_cmd,
            "Prune transcript file",
            Usage {
                prompt_tokens: 1000,
                cached_tokens: 500,
                completion_tokens: 100,
                cost_usd: None,
            },
        )),
        Err(ApiError::http(400, "invalid message sequence".into(), None)),
        Ok(text_response(
            "Recovered cleanly",
            Usage {
                prompt_tokens: 800,
                cached_tokens: 0,
                completion_tokens: 20,
                cost_usd: Some(0.05),
            },
        )),
    ]);

    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut agent = Agent::start(
        StartOpts {
            paths: paths.clone(),
            config: test_config(),
            profile_name: Some("kimi".into()),
            workdir: workdir.clone(),
        },
        client.clone(),
        tx,
    )
    .expect("start agent");

    let outcome = agent
        .run_turn("original prompt", CancellationToken::new())
        .await
        .expect("turn succeeds");

    assert_eq!(outcome.reason, StopReason::Done);
    assert_eq!(outcome.reply, "Recovered cleanly");

    // Verify request 2 sent the edited prefix + preserved current-turn assistant/tool tail.
    let reqs = client.requests();
    assert_eq!(reqs.len(), 3);
    assert_eq!(
        reqs[1].messages[0].content,
        Some(Value::String("pruned".into()))
    );
    assert_eq!(reqs[1].messages[1].role, "assistant");
    assert_eq!(reqs[1].messages[2].role, "tool");

    // Verify request 3 restored original prompt + appended revert note.
    assert_eq!(
        reqs[2].messages[0].content,
        Some(Value::String("original prompt".into()))
    );
    assert!(reqs[2].messages.iter().any(|m| {
        m.content
            .as_ref()
            .and_then(Value::as_str)
            .is_some_and(|s| s.contains("restored"))
    }));

    // External call traces must live outside the session directory.
    assert!(!agent.trace_dir().starts_with(agent.session_root()));
    assert!(agent.trace_dir().join("req_001.json").is_file());

    let mut saw_edit = false;
    let mut saw_revert = false;
    while let Ok(ev) = rx.try_recv() {
        if matches!(ev, AgentEvent::TranscriptEdited { .. }) {
            saw_edit = true;
        }
        if matches!(ev, AgentEvent::TranscriptReverted { .. }) {
            saw_revert = true;
        }
    }
    assert!(saw_edit);
    assert!(saw_revert);
}

#[tokio::test]
async fn resume_enforces_profile_immutability_and_flock() {
    let tmp = tempdir().expect("tempdir");
    let workdir = tmp.path().join("project");
    fs::create_dir_all(&workdir).expect("mkdir");
    let paths = Paths::under_root(tmp.path().join("gamecode_home"));

    let (tx, _rx) = mpsc::unbounded_channel();
    let client = ScriptedClient::new(vec![Ok(text_response("hello", Usage::default()))]);
    let mut first = Agent::start(
        StartOpts {
            paths: paths.clone(),
            config: test_config(),
            profile_name: Some("kimi".into()),
            workdir: workdir.clone(),
        },
        client,
        tx,
    )
    .expect("start");
    let sid = first.session_id().to_string();
    first
        .run_turn("hi", CancellationToken::new())
        .await
        .expect("run");

    // While `first` holds the flock, opening the same session must fail with SessionBusy.
    let (tx2, _rx2) = mpsc::unbounded_channel();
    let busy = Agent::resume(
        ResumeOpts {
            paths: paths.clone(),
            config: test_config(),
            profile_override: None,
            session_prefix: Some(sid[..8].to_string()),
            workdir: workdir.clone(),
        },
        ScriptedClient::new(vec![]),
        tx2,
    );
    assert!(matches!(busy, Err(CoreError::SessionBusy(_))));

    drop(first);

    // After release, conflicting `-m flash` must fail with ProfileMismatch.
    let (tx3, _rx3) = mpsc::unbounded_channel();
    let mismatch = Agent::resume(
        ResumeOpts {
            paths: paths.clone(),
            config: test_config(),
            profile_override: Some("flash".into()),
            session_prefix: None,
            workdir: workdir.clone(),
        },
        ScriptedClient::new(vec![]),
        tx3,
    );
    assert!(matches!(mismatch, Err(CoreError::ProfileMismatch(..))));

    // Resuming with matching cwd and no conflicting profile succeeds and keeps history.
    let (tx4, _rx4) = mpsc::unbounded_channel();
    let client4 = ScriptedClient::new(vec![Ok(text_response("continued", Usage::default()))]);
    let mut resumed = Agent::resume(
        ResumeOpts {
            paths,
            config: test_config(),
            profile_override: None,
            session_prefix: None,
            workdir,
        },
        client4.clone(),
        tx4,
    )
    .expect("resume");
    assert_eq!(resumed.session_id(), sid);
    let out = resumed
        .run_turn("follow up", CancellationToken::new())
        .await
        .expect("follow up");
    assert_eq!(out.reply, "continued");
    assert!(client4.requests()[0].messages.len() >= 3);
}
