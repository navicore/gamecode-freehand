use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use gamecode_core::codemode::bridge::CodemodeHost;
use gamecode_core::codemode::{CodemodeArgs, run_codemode};
use gamecode_core::provider::BoxFuture;
use gamecode_core::provider::wire::build_assistant_message;
use gamecode_core::{
    AddonRegistry, Agent, AgentEvent, ApiError, ChatClient, ChatRequest, ChatResponse,
    CodemodeConfig, Config, HookEntry, HooksConfig, Paths, Profile, SessionStore, ShellEnvPolicy,
    StartOpts, StopReason, ToolCall, ToolCallFunction, Usage,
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

fn write_executable(dir: &Path, name: &str, script: &str) {
    fs::create_dir_all(dir).expect("mkdir");
    let path = dir.join(name);
    fs::write(&path, script).expect("write addon");
    let mut perms = fs::metadata(&path).expect("meta").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).expect("chmod");
}

fn make_config(hooks: HooksConfig) -> Config {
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
    profiles.insert(
        "flash".into(),
        Profile {
            base_url: "https://openrouter.ai/api/v1".into(),
            api_key_env: String::new(),
            model: "deepseek/deepseek-v4.1-flash".into(),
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
        hooks,
        compaction: Default::default(),
        codemode: CodemodeConfig::default(),
        router: Default::default(),
        mcp_servers: Default::default(),
        profiles,
    }
}

fn install_sample_addons(addons_dir: &Path) {
    // Single-tool add-on: echoes doubled value after optional sleep_ms.
    write_executable(
        addons_dir,
        "doubler",
        r#"#!/bin/sh
if [ "$1" = "--describe" ]; then
  echo '{"name":"doubler","description":"Double a number after optional delay","parameters":{"type":"object","properties":{"n":{"type":"number"},"sleep":{"type":"string"}}}}'
  exit 0
fi
python3 -c '
import json, sys, time
d = json.load(sys.stdin)
if d.get("fail"):
    sys.stderr.write("intentional addon failure\n")
    sys.exit(2)
if d.get("sleep"):
    time.sleep(float(d["sleep"]))
print(json.dumps({"doubled": d["n"] * 2}))
'
"#,
    );

    // Multi-tool namespace add-on: `math.add` and `math.mul`.
    write_executable(
        addons_dir,
        "math",
        r#"#!/bin/sh
if [ "$1" = "--describe" ]; then
  echo '{"namespace":"math","description":"Basic arithmetic namespace","tools":[{"name":"add","description":"Add a and b"},{"name":"mul","description":"Multiply a and b"}]}'
  exit 0
fi
python3 -c '
import json, sys
req = json.load(sys.stdin)
t, a = req["tool"], req["arguments"]
if t == "add": print(json.dumps({"val": a["a"] + a["b"]}))
elif t == "mul": print(json.dumps({"val": a["a"] * a["b"]}))
else:
    sys.stderr.write("unknown tool\n")
    sys.exit(1)
'
"#,
    );
}

#[tokio::test]
async fn codemode_parallel_fanout_namespaces_api_store_and_pre_bash_hook() {
    let tmp = tempdir().expect("tempdir");
    let paths = Paths::under_root(tmp.path().join("gamecode_home"));
    install_sample_addons(&paths.addons_dir);

    let hooks = HooksConfig {
        pre_bash: vec![HookEntry::Command(
            r#"p=$(cat); case "$p" in *forbidden*) echo "blocked by policy" >&2; exit 1;; esac"#
                .into(),
        )],
        ..Default::default()
    };
    let client = ScriptedClient::new(vec![Ok(ChatResponse {
        assistant: build_assistant_message("flash-answer", &[], None, None),
        tool_calls: Vec::new(),
        reply: "flash-answer".into(),
        usage: Usage::default(),
        finish_reason: Some("stop".into()),
    })]);
    let cfg = make_config(hooks);
    let registry = AddonRegistry::discover(&paths, &cfg);

    let host = CodemodeHost {
        config: cfg,
        session_id: "s1".into(),
        session_root: tmp.path().join("sess"),
        workdir: tmp.path().to_path_buf(),
        turn: 1,
        registry,
        mcp: Default::default(),
        web: gamecode_core::WebClient::new().expect("web client"),
        store: SessionStore::new(tmp.path().join("sess/.state/store")),
        client: Arc::new(client.clone()),
        sub_call_seq: Arc::new(AtomicUsize::new(0)),
    };

    // 1. Parallel fan-out of 3 x 0.25s sleeps + namespace call + sidecar ask + store + pre_bash block.
    let code = r#"
const overview = await api();
const mathSchema = await api("math");
const [a, b, c, m, s, failRes, blocked] = await Promise.allSettled([
  tools.doubler({ n: 3, sleep: "0.25" }),
  tools.doubler({ n: 4, sleep: "0.25" }),
  tools.doubler({ n: 5, sleep: "0.25" }),
  tools.math.mul({ a: 6, b: 7 }),
  tools.ask({ profile: "flash", prompt: "ping" }),
  tools.doubler({ n: 1, fail: true }),
  tools.bash({ command: "echo forbidden", description: "Try blocked command" }),
]);
store("saved_val", m.value.val);
console.log("fanout done");
return {
  addons: overview.addons.length,
  mathTools: mathSchema.tools.map(t => t.name),
  sum: a.value.doubled + b.value.doubled + c.value.doubled,
  mul: m.value.val,
  flash: s.value.reply,
  flashModel: s.value.model,
  failMsg: failRes.status === "rejected" ? failRes.reason.message : "unexpected",
  blockedMsg: blocked.status === "rejected" ? blocked.reason.message : "unexpected",
};
"#;

    let started = Instant::now();
    let res = run_codemode(
        &CodemodeArgs {
            code: code.into(),
            description: "Test parallel codemode".into(),
            timeout_ms: 15_000,
        },
        host.clone(),
        &tmp.path().join("out1.txt"),
        40_000,
        CancellationToken::new(),
    )
    .await
    .expect("codemode ok");

    assert!(res.ok, "codemode failed: {}", res.output);
    assert!(
        started.elapsed().as_secs_f64() < 0.70,
        "3x0.25s should run concurrently, took {:?}",
        started.elapsed()
    );
    assert!(res.output.contains("fanout done"));
    assert!(res.output.contains("\"sum\": 24"));
    assert!(res.output.contains("\"mul\": 42"));
    assert!(res.output.contains("\"flash\": \"flash-answer\""));
    assert!(res.output.contains("deepseek/deepseek-v4.1-flash"));
    assert!(res.output.contains("intentional addon failure"));
    assert!(res.output.contains("blocked by policy"));

    // Confirm sidecar `tools.ask` called flash without tools.
    assert_eq!(client.requests().len(), 1);
    assert!(!client.requests()[0].include_tools);
    assert_eq!(
        client.requests()[0].profile.model,
        "deepseek/deepseek-v4.1-flash"
    );

    // 2. Second codemode call reads value persisted by `store()`.
    let res2 = run_codemode(
        &CodemodeArgs {
            code: r#"return { loaded: load("saved_val") };"#.into(),
            description: "Load persisted value".into(),
            timeout_ms: 5_000,
        },
        host,
        &tmp.path().join("out2.txt"),
        40_000,
        CancellationToken::new(),
    )
    .await
    .expect("codemode 2 ok");
    assert!(res2.ok);
    assert!(res2.output.contains("\"loaded\": 42"));
}

#[tokio::test]
async fn codemode_interrupts_sync_infinite_loop_on_timeout() {
    let tmp = tempdir().expect("tempdir");
    let client = ScriptedClient::new(vec![]);
    let host = CodemodeHost {
        config: make_config(HooksConfig::default()),
        session_id: "s_loop".into(),
        session_root: tmp.path().join("sess"),
        workdir: tmp.path().to_path_buf(),
        turn: 1,
        registry: AddonRegistry::default(),
        mcp: Default::default(),
        web: gamecode_core::WebClient::new().expect("web client"),
        store: SessionStore::new(tmp.path().join("sess/.state/store")),
        client: Arc::new(client),
        sub_call_seq: Arc::new(AtomicUsize::new(0)),
    };

    let started = Instant::now();
    let res = run_codemode(
        &CodemodeArgs {
            code: "while (true) {}".into(),
            description: "Infinite loop test".into(),
            timeout_ms: 200,
        },
        host,
        &tmp.path().join("loop.txt"),
        40_000,
        CancellationToken::new(),
    )
    .await
    .expect("timeout returns CodemodeResult");

    assert!(!res.ok);
    assert!(res.timed_out);
    assert!(res.output.contains("killed after 200ms timeout"));
    assert!(started.elapsed().as_secs_f64() < 2.0);
}

#[tokio::test]
async fn agent_dispatches_codemode_end_to_end() {
    let tmp = tempdir().expect("tempdir");
    let workdir = tmp.path().join("repo");
    fs::create_dir_all(&workdir).expect("mkdir");
    let paths = Paths::under_root(tmp.path().join("gamecode_home"));
    install_sample_addons(&paths.addons_dir);

    let call = ToolCall {
        id: "cm_1".into(),
        kind: "function".into(),
        function: ToolCallFunction {
            name: "codemode".into(),
            arguments: json!({
                "code": "const r = await tools.math.add({ a: 19, b: 23 }); return r.val;",
                "description": "Compute sum via math add-on"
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
            assistant: build_assistant_message("Answer is 42", &[], None, None),
            tool_calls: Vec::new(),
            reply: "Answer is 42".into(),
            usage: Usage::default(),
            finish_reason: Some("stop".into()),
        }),
    ]);

    let (tx, _rx) = mpsc::unbounded_channel();
    let mut agent = Agent::start(
        StartOpts {
            paths,
            config: make_config(HooksConfig::default()),
            profile_name: Some("kimi".into()),
            workdir,
        },
        client.clone(),
        tx,
    )
    .expect("start");

    let out = agent
        .run_turn("add 19 and 23", CancellationToken::new())
        .await
        .expect("run");
    assert_eq!(out.reason, StopReason::Done);
    assert_eq!(out.reply, "Answer is 42");

    // Verify tool result sent back to model on turn 2 contained 42.
    let reqs = client.requests();
    let tool_msg = reqs[1]
        .messages
        .iter()
        .find(|m| m.tool_call_id.as_deref() == Some("cm_1"))
        .expect("codemode tool result");
    assert!(
        tool_msg
            .content
            .as_ref()
            .and_then(Value::as_str)
            .unwrap_or("")
            .contains("42")
    );
    // Verify <addons> names appeared in system prompt.
    assert!(reqs[0].system_prompt.contains("doubler"));
    assert!(reqs[0].system_prompt.contains("math"));
}
