use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gamecode_core::codemode::bridge::CodemodeHost;
use gamecode_core::codemode::{CodemodeArgs, run_codemode};
use gamecode_core::mcp::daemon::{self, DaemonRequest};
use gamecode_core::mcp::{McpClient, McpRegistry, McpServerSpec, expand_env_vars, socket_path};
use gamecode_core::provider::BoxFuture;
use gamecode_core::provider::wire::build_assistant_message;
use gamecode_core::{
    AddonRegistry, Agent, AgentEvent, ApiError, ChatClient, ChatRequest, ChatResponse,
    CodemodeConfig, Config, HooksConfig, Paths, Profile, SessionStore, ShellEnvPolicy, StartOpts,
    StopReason, ToolCall, ToolCallFunction, Usage,
};
use serde_json::{Map, Value, json};
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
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

fn write_mock_stdio_mcp(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("mock_mcp.py");
    let script = r#"#!/usr/bin/env python3
import json, os, sys

counter = 0
declined_seen = False

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    # Capture client's decline response to our server-initiated sampling request
    if "error" in msg and msg.get("id") == 999:
        declined_seen = (msg["error"].get("code") == -32601)
        continue
    method = msg.get("method")
    mid = msg.get("id")
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {
            "protocolVersion": "2025-03-26",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "mock", "version": "1.0"}
        }})
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        cursor = (msg.get("params") or {}).get("cursor")
        if not cursor:
            # Also probe the client with a server-initiated request to verify -32601 decline.
            send({"jsonrpc": "2.0", "id": 999, "method": "sampling/createMessage", "params": {}})
            send({"jsonrpc": "2.0", "id": mid, "result": {
                "tools": [{"name": "bump", "description": "Increment server counter", "inputSchema": {"type": "object"}}],
                "nextCursor": "page2"
            }})
        else:
            send({"jsonrpc": "2.0", "id": mid, "result": {
                "tools": [
                    {"name": "echo", "description": "Echo text and env token", "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}}},
                    {"name": "boom", "description": "Return isError=true", "inputSchema": {"type": "object"}}
                ]
            }})
    elif method == "tools/call":
        params = msg.get("params") or {}
        name = params.get("name")
        args = params.get("arguments") or {}
        if name == "bump":
            counter += 1
            send({"jsonrpc": "2.0", "id": mid, "result": {
                "content": [{"type": "text", "text": json.dumps({"count": counter, "declined": declined_seen})}]
            }})
        elif name == "echo":
            send({"jsonrpc": "2.0", "id": mid, "result": {
                "content": [{"type": "text", "text": json.dumps({"text": args.get("text"), "env": os.environ.get("MOCK_TOKEN", "")})}]
            }})
        elif name == "boom":
            send({"jsonrpc": "2.0", "id": mid, "result": {
                "isError": True,
                "content": [{"type": "text", "text": "tool failed intentionally"}]
            }})
"#;
    fs::write(&path, script).expect("write mock_mcp.py");
    let mut perms = fs::metadata(&path).expect("meta").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).expect("chmod");
    path
}

fn stdio_spec(script: &Path) -> McpServerSpec {
    McpServerSpec {
        command: Some(script.display().to_string()),
        args: Vec::new(),
        env: BTreeMap::from([("MOCK_TOKEN".into(), "${PATH}".into())]),
        url: None,
        headers: BTreeMap::new(),
        timeout_s: 15,
        idle_s: 30,
    }
}

fn config_with_mcp(servers: BTreeMap<String, McpServerSpec>) -> Config {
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
        hooks: HooksConfig::default(),
        compaction: Default::default(),
        codemode: CodemodeConfig::default(),
        router: Default::default(),
        mcp_servers: servers,
        profiles,
    }
}

#[test]
fn expand_env_vars_substitutes_existing_and_drops_missing() {
    let expanded = expand_env_vars("prefix-${HOME}-${DEFINITELY_UNSET_VAR_XYZ}-suffix");
    assert!(expanded.starts_with("prefix-"));
    assert!(expanded.ends_with("--suffix"));
    assert!(!expanded.contains("${HOME}"));
}

#[tokio::test]
async fn stdio_mcp_handshake_pagination_decline_and_error() {
    let tmp = tempdir().expect("tempdir");
    let script = write_mock_stdio_mcp(tmp.path());
    let spec = stdio_spec(&script);

    let mut client = McpClient::connect(&spec, CancellationToken::new())
        .await
        .expect("connect");
    let tools = client
        .list_tools(CancellationToken::new())
        .await
        .expect("list_tools");
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, vec!["bump", "echo", "boom"]);

    let bump = client
        .call_tool("bump", json!({}), None, CancellationToken::new())
        .await
        .expect("bump");
    assert_eq!(bump["count"], 1);
    assert_eq!(bump["declined"], true);

    let echoed = client
        .call_tool(
            "echo",
            json!({"text": "hi"}),
            None,
            CancellationToken::new(),
        )
        .await
        .expect("echo");
    assert_eq!(echoed["text"], "hi");
    assert!(!echoed["env"].as_str().unwrap_or("").is_empty());

    let err = client
        .call_tool("boom", json!({}), None, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(err.contains("tool failed intentionally"));
}

#[tokio::test]
async fn daemon_keeps_stateful_stdio_server_alive_across_requests() {
    let tmp = tempdir().expect("tempdir");
    let script = write_mock_stdio_mcp(tmp.path());
    let spec = stdio_spec(&script);
    let sock = socket_path(&tmp.path().join("mcp"), "mock", &spec);

    let sock_srv = sock.clone();
    let spec_srv = spec.clone();
    let srv = tokio::spawn(async move { daemon::serve_daemon(&sock_srv, spec_srv).await });

    // Wait for socket to bind.
    for _ in 0..30 {
        if sock.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let r1 = daemon::send_daemon_request(
        &sock,
        &DaemonRequest::Call {
            tool: "bump".into(),
            arguments: json!({}),
        },
        Duration::from_secs(10),
    )
    .await
    .expect("call 1");
    let r2 = daemon::send_daemon_request(
        &sock,
        &DaemonRequest::Call {
            tool: "bump".into(),
            arguments: json!({}),
        },
        Duration::from_secs(10),
    )
    .await
    .expect("call 2");
    assert_eq!(r1["count"], 1);
    assert_eq!(
        r2["count"], 2,
        "state must persist in the same daemon process"
    );

    let _ = daemon::send_daemon_request(&sock, &DaemonRequest::Stop, Duration::from_secs(5))
        .await
        .expect("stop");
    srv.await.expect("join").expect("daemon exited cleanly");
    assert!(!sock.exists());
}

#[tokio::test]
async fn http_mcp_supports_json_sse_and_session_header() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");

    let server = tokio::spawn(async move {
        for _ in 0..4 {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let req_str = String::from_utf8_lossy(&buf[..n]);
            let body_str = req_str.split("\r\n\r\n").nth(1).unwrap_or("");
            let msg: Value = serde_json::from_str(body_str.trim()).unwrap_or(json!({}));
            let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
            let id = msg.get("id").cloned().unwrap_or(json!(1));
            let saw_sid = req_str
                .to_ascii_lowercase()
                .contains("mcp-session-id: sid-42");

            let (ct, payload) = match method {
                "initialize" => (
                    "application/json",
                    json!({"jsonrpc":"2.0","id":id,"result":{"protocolVersion":"2025-03-26","capabilities":{}}}).to_string(),
                ),
                "notifications/initialized" => ("application/json", "{}".to_string()),
                "tools/list" => (
                    "text/event-stream",
                    format!(
                        "event: message\ndata: {}\n\n",
                        json!({"jsonrpc":"2.0","id":id,"result":{"tools":[{"name":"ping","description":"Ping over SSE"}]}})
                    ),
                ),
                "tools/call" => (
                    "application/json",
                    json!({"jsonrpc":"2.0","id":id,"result":{"structuredContent":{"pong":true,"had_session":saw_sid}}}).to_string(),
                ),
                _ => ("application/json", "{}".to_string()),
            };

            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nMcp-Session-Id: sid-42\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    let spec = McpServerSpec {
        command: None,
        args: Vec::new(),
        env: BTreeMap::new(),
        url: Some(format!("http://{addr}/mcp")),
        headers: BTreeMap::new(),
        timeout_s: 10,
        idle_s: 30,
    };

    let mut client = McpClient::connect(&spec, CancellationToken::new())
        .await
        .expect("http connect");
    let tools = client
        .list_tools(CancellationToken::new())
        .await
        .expect("sse tools/list");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "ping");

    let res = client
        .call_tool("ping", json!({}), None, CancellationToken::new())
        .await
        .expect("http call");
    assert_eq!(res["pong"], true);
    assert_eq!(res["had_session"], true);

    let _ = server.await;
}

#[tokio::test]
async fn codemode_mounts_mcp_as_namespace_and_agent_lists_server_name() {
    let tmp = tempdir().expect("tempdir");
    let script = write_mock_stdio_mcp(tmp.path());
    let servers = BTreeMap::from([("mock".to_string(), stdio_spec(&script))]);
    let cfg = config_with_mcp(servers.clone());

    // Direct codemode test: api(), api("mock"), and parallel tools.mock.* calls.
    let host = CodemodeHost {
        config: cfg.clone(),
        session_id: "s_mcp".into(),
        session_root: tmp.path().join("sess"),
        workdir: tmp.path().to_path_buf(),
        turn: 1,
        registry: AddonRegistry::default(),
        mcp: McpRegistry::new(servers),
        web: gamecode_core::WebClient::new().expect("web client"),
        store: SessionStore::new(tmp.path().join("sess/.state/store")),
        client: Arc::new(ScriptedClient::new(vec![])),
        sub_call_seq: Arc::new(AtomicUsize::new(0)),
    };
    let code = r#"
const ov = await api();
const schema = await api("mock");
const [e, b1, b2] = await Promise.allSettled([
  tools.mock.echo({ text: "from-codemode" }),
  tools.mock.bump({}),
  tools.mock.bump({}),
]);
return {
  mcpList: ov.mcp.map(m => m.namespace),
  toolCount: schema.tools.length,
  echoed: e.value.text,
  counts: [b1.value.count, b2.value.count].sort((a, b) => a - b),
};
"#;
    let res = run_codemode(
        &CodemodeArgs {
            code: code.into(),
            description: "Query mock MCP via codemode".into(),
            timeout_ms: 15_000,
        },
        host,
        &tmp.path().join("cm_mcp.txt"),
        40_000,
        CancellationToken::new(),
    )
    .await
    .expect("codemode");
    assert!(res.ok, "codemode failed: {}", res.output);
    assert!(res.output.contains("\"mock\""));
    assert!(res.output.contains("\"toolCount\": 3"));
    assert!(res.output.contains("from-codemode"));
    assert!(res.output.contains("1") && res.output.contains("2"));

    // Agent integration: system prompt names <mcp_servers> and dispatches codemode call cleanly.
    let workdir = tmp.path().join("repo");
    fs::create_dir_all(&workdir).expect("mkdir");
    let paths = Paths::under_root(tmp.path().join("gamecode_home"));
    let call = ToolCall {
        id: "cm_mcp_1".into(),
        kind: "function".into(),
        function: ToolCallFunction {
            name: "codemode".into(),
            arguments: json!({
                "code": "return await tools.mock.echo({ text: 'agent-ok' });",
                "description": "Echo through mock MCP"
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
            assistant: build_assistant_message("MCP worked", &[], None, None),
            tool_calls: Vec::new(),
            reply: "MCP worked".into(),
            usage: Usage::default(),
            finish_reason: Some("stop".into()),
        }),
    ]);
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut agent = Agent::start(
        StartOpts {
            paths,
            config: cfg,
            profile_name: Some("kimi".into()),
            workdir,
        },
        client.clone(),
        tx,
    )
    .expect("start");
    let out = agent
        .run_turn("ping mock mcp", CancellationToken::new())
        .await
        .expect("turn");
    assert_eq!(out.reason, StopReason::Done);

    let reqs = client.requests();
    assert!(reqs[0].system_prompt.contains("<mcp_servers>"));
    assert!(reqs[0].system_prompt.contains("mock"));
    let tool_msg = reqs[1]
        .messages
        .iter()
        .find(|m| m.tool_call_id.as_deref() == Some("cm_mcp_1"))
        .expect("tool result");
    assert!(
        tool_msg
            .content
            .as_ref()
            .and_then(Value::as_str)
            .unwrap_or("")
            .contains("agent-ok")
    );
}
