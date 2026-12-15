use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use crate::addons::{AddonDescriptor, AddonRegistry};
use crate::ask::{self, AskRequest};
use crate::bash;
use crate::codemode::store::SessionStore;
use crate::config::Config;
use crate::edit;
use crate::hooks;
use crate::mcp::McpRegistry;
use crate::provider::ChatClient;
use crate::web::{FetchOptions, SearchOptions, WebClient};

pub const BOOTSTRAP_JS: &str = r#"
const __fmt = (v) => {
  if (typeof v === "string") return v;
  try { return JSON.stringify(v); } catch (_) { return String(v); }
};
globalThis.console = {
  log: (...args) => __gc_log(args.map(__fmt).join(" ")),
  warn: (...args) => __gc_log("[warn] " + args.map(__fmt).join(" ")),
  error: (...args) => __gc_log("[error] " + args.map(__fmt).join(" ")),
};
globalThis.store = (key, value) => {
  const res = JSON.parse(__gc_store(String(key), JSON.stringify(value === undefined ? null : value)));
  if (res.err) throw new Error(res.err);
};
globalThis.load = (key) => {
  const res = JSON.parse(__gc_load(String(key)));
  if (res.err) throw new Error(res.err);
  return res.found ? res.value : undefined;
};
globalThis.api = async (query) => {
  const raw = await __gc_api(JSON.stringify(query === undefined ? null : query));
  const res = JSON.parse(raw);
  if (res.err) throw new Error(res.err);
  return res.ok;
};
const __invoke = async (target, method, args) => {
  const payload = JSON.stringify(args === undefined ? {} : args);
  const raw = await __gc_call(target, method, payload);
  const res = JSON.parse(raw);
  if (res.err) throw new Error(res.err);
  return res.ok;
};
globalThis.tools = new Proxy({}, {
  get(_, target) {
    if (typeof target !== "string") return undefined;
    const fn = (args) => __invoke(target, "", args);
    return new Proxy(fn, {
      get(_, method) {
        if (typeof method !== "string" || method === "then") return undefined;
        return (args) => __invoke(target, method, args);
      },
    });
  },
});
"#;

#[derive(Clone)]
pub struct CodemodeHost {
    pub config: Config,
    pub session_id: String,
    pub session_root: PathBuf,
    pub workdir: PathBuf,
    pub turn: u32,
    pub registry: AddonRegistry,
    pub mcp: McpRegistry,
    pub web: WebClient,
    pub store: SessionStore,
    pub client: Arc<dyn ChatClient>,
    pub sub_call_seq: Arc<AtomicUsize>,
}

impl CodemodeHost {
    pub async fn handle_api(
        &self,
        query: Value,
        cancel: CancellationToken,
    ) -> Result<Value, String> {
        let builtins = builtin_specs();
        if query.is_null() {
            let mut addon_list = Vec::new();
            for (name, res) in self.registry.describe_all(cancel).await {
                match res {
                    Ok(AddonDescriptor::Single { description, .. }) => {
                        addon_list.push(
                            json!({ "name": name, "kind": "tool", "description": description }),
                        );
                    }
                    Ok(AddonDescriptor::Namespace {
                        description, tools, ..
                    }) => {
                        let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
                        addon_list.push(json!({
                            "namespace": name,
                            "kind": "namespace",
                            "description": description,
                            "tools": names,
                        }));
                    }
                    Err(e) => {
                        addon_list.push(json!({ "name": name, "error": e }));
                    }
                }
            }
            let mut mcp_list = Vec::new();
            for name in self.mcp.names() {
                if let Some(tools) = self.mcp.cached_tool_names(&name).await {
                    mcp_list.push(json!({ "namespace": name, "kind": "mcp", "tools": tools }));
                } else {
                    mcp_list.push(json!({
                        "namespace": name,
                        "kind": "mcp",
                        "hint": format!("call api({name:?}) to load tool schemas"),
                    }));
                }
            }
            return Ok(json!({
                "built_in": builtins,
                "addons": addon_list,
                "mcp": mcp_list,
            }));
        }

        if let Some(name) = query.as_str() {
            if let Some(b) = builtins
                .iter()
                .find(|b| b["name"] == name || b["namespace"] == name)
            {
                return Ok(b.clone());
            }
            if self.mcp.has_server(name) {
                let tools = self.mcp.list_tools(name, cancel).await?;
                return Ok(json!({
                    "namespace": name,
                    "kind": "mcp",
                    "tools": tools,
                }));
            }
            let desc = self.registry.describe(name, cancel).await?;
            return serde_json::to_value(desc).map_err(|e| e.to_string());
        }

        if let Some(needle) = query
            .get("query")
            .and_then(Value::as_str)
            .map(|s| s.to_ascii_lowercase())
        {
            let mut matches: Vec<Value> = builtins
                .into_iter()
                .filter(|b| b.to_string().to_ascii_lowercase().contains(&needle))
                .collect();
            for (_, res) in self.registry.describe_all(cancel.clone()).await {
                if let Ok(desc) = res
                    && let Ok(val) = serde_json::to_value(&desc)
                    && val.to_string().to_ascii_lowercase().contains(&needle)
                {
                    matches.push(val);
                }
            }
            for name in self.mcp.names() {
                if let Ok(tools) = self.mcp.list_tools(&name, cancel.clone()).await {
                    for tool in tools {
                        let entry = json!({
                            "namespace": name,
                            "kind": "mcp",
                            "tool": tool,
                        });
                        if entry.to_string().to_ascii_lowercase().contains(&needle) {
                            matches.push(entry);
                        }
                    }
                }
            }
            return Ok(Value::Array(matches));
        }

        Err("api() expects no args, a string name, or { query: \"...\" }".into())
    }

    pub async fn handle_call(
        &self,
        target: &str,
        method: &str,
        args: Value,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<Value, String> {
        match (target, method) {
            ("bash", "") => self.call_bash(args, cancel).await,
            ("ask", "") => self.call_ask(args, cancel).await,
            ("edit", "") => self.call_edit(args, cancel).await,
            ("web", "search") => self.call_web_search(args, cancel).await,
            ("web", "fetch") => self.call_web_fetch(args, cancel).await,
            ("web", "") => Err(
                "web is a namespace; call tools.web.search(args) or tools.web.fetch(args)".into(),
            ),
            _ => {
                if self.mcp.has_server(target) {
                    if method.is_empty() {
                        return Err(format!(
                            "MCP server '{target}' is a namespace; call tools.{target}.<tool>(args)"
                        ));
                    }
                    return self
                        .mcp
                        .call_tool(target, method, args, Some(timeout), cancel)
                        .await;
                }
                let method_opt = (!method.is_empty()).then_some(method);
                self.registry
                    .call(target, method_opt, args, &self.workdir, timeout, cancel)
                    .await
            }
        }
    }

    async fn call_bash(&self, args: Value, cancel: CancellationToken) -> Result<Value, String> {
        let parsed = bash::parse_args(&args.to_string(), self.config.bash_timeout_s)?;
        if let Some(reason) = self
            .fire_hook("pre_bash", json!({ "command": parsed.command }), true)
            .await
        {
            return Err(format!("bash: blocked by hook: {reason}"));
        }
        let seq = self.sub_call_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let out_path = self
            .session_root
            .join("outputs")
            .join(format!("t{:03}_cm{seq}.txt", self.turn));

        let res = bash::run_bash(
            &parsed,
            &self.workdir,
            &out_path,
            &self.config.shell_env,
            &self.session_root,
            self.config.tool_output_max_chars,
            cancel,
        )
        .await
        .map_err(|e| e.to_string())?;

        let _ = self
            .fire_hook(
                "post_bash",
                json!({
                    "command": parsed.command,
                    "exit_code": res.exit_code,
                    "timed_out": res.timed_out,
                    "duration_s": (res.duration_s * 1000.0).round() / 1000.0,
                }),
                false,
            )
            .await;

        Ok(json!({
            "exit_code": res.exit_code,
            "timed_out": res.timed_out,
            "duration_s": (res.duration_s * 100.0).round() / 100.0,
            "output": res.output,
        }))
    }

    async fn call_ask(&self, args: Value, cancel: CancellationToken) -> Result<Value, String> {
        let req: AskRequest =
            serde_json::from_value(args).map_err(|e| format!("ask: invalid arguments ({e})"))?;
        let resp = ask::ask_profile(&self.config, &*self.client, req, cancel)
            .await
            .map_err(|e| e.to_string())?;
        serde_json::to_value(resp).map_err(|e| e.to_string())
    }

    async fn call_edit(&self, args: Value, cancel: CancellationToken) -> Result<Value, String> {
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        let parsed = edit::parse_args(&args.to_string())?;
        let preview = edit::preview(&self.workdir, &parsed);
        if let Some(error) = &preview.error {
            return Err(error.clone());
        }
        let diff = edit::execute(preview).map_err(|e| e.to_string())?;
        Ok(json!({
            "text": format!("Successfully replaced {} block(s) in {}.", parsed.edits.len(), parsed.path),
            "diff": diff,
        }))
    }

    async fn call_web_search(
        &self,
        args: Value,
        cancel: CancellationToken,
    ) -> Result<Value, String> {
        let options: SearchOptions = serde_json::from_value(args)
            .map_err(|e| format!("web.search: invalid arguments ({e})"))?;
        let response = self
            .web
            .search(options, cancel)
            .await
            .map_err(|e| e.to_string())?;
        serde_json::to_value(response).map_err(|e| e.to_string())
    }

    async fn call_web_fetch(
        &self,
        args: Value,
        cancel: CancellationToken,
    ) -> Result<Value, String> {
        let options: FetchOptions = serde_json::from_value(args)
            .map_err(|e| format!("web.fetch: invalid arguments ({e})"))?;
        let response = self
            .web
            .fetch(options, cancel)
            .await
            .map_err(|e| e.to_string())?;
        serde_json::to_value(response).map_err(|e| e.to_string())
    }

    async fn fire_hook(&self, event: &str, extra: Value, blocking: bool) -> Option<String> {
        let mut payload = Map::new();
        payload.insert("session".into(), Value::String(self.session_id.clone()));
        payload.insert(
            "cwd".into(),
            Value::String(self.workdir.display().to_string()),
        );
        if let Some(obj) = extra.as_object() {
            for (k, v) in obj {
                payload.insert(k.clone(), v.clone());
            }
        }
        hooks::run_event(&self.config.hooks, event, payload, &self.workdir, blocking).await
    }
}

fn builtin_specs() -> Vec<Value> {
    vec![
        json!({
            "name": "bash",
            "description": "Run a shell command in the session workdir (subject to hooks & shell_env)",
            "parameters": {
                "type": "object",
                "properties": {
                    "command": { "type": "string" },
                    "description": { "type": "string" },
                    "timeout_s": { "type": "integer" }
                },
                "required": ["command", "description"]
            }
        }),
        json!({
            "name": "ask",
            "description": "Run a one-shot tool-free query against any configured profile (e.g. 'flash' or local model)",
            "parameters": {
                "type": "object",
                "properties": {
                    "profile": { "type": "string" },
                    "prompt": { "type": "string" },
                    "system": { "type": "string" }
                },
                "required": ["prompt"]
            }
        }),
        json!({
            "name": "edit",
            "description": "Preview and apply exact-text replacements in a file. oldText must match exactly once.",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "oldText": { "type": "string" },
                    "newText": { "type": "string" },
                    "edits": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "oldText": { "type": "string" },
                                "newText": { "type": "string" }
                            },
                            "required": ["oldText", "newText"]
                        }
                    }
                },
                "required": ["path"]
            }
        }),
        json!({
            "namespace": "web",
            "kind": "builtin",
            "description": "Web search (Serper with DDG fallback) and readable URL fetch",
            "tools": [
                {
                    "name": "search",
                    "description": "Search the web. Uses SERPER_API_KEY when available, with DDG fallback for auto.",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "query": { "type": "string" },
                            "max_results": { "type": "integer", "default": 8, "maximum": 20 },
                            "source": { "type": "string", "enum": ["auto", "google", "ddg"], "default": "auto" },
                            "site": { "type": "string" },
                            "freshness": { "type": "string", "enum": ["day", "week", "month", "year"] }
                        },
                        "required": ["query"]
                    }
                },
                {
                    "name": "fetch",
                    "description": "Fetch a URL as readable plain text. Auto proxies bot challenges once via r.jina.ai.",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "url": { "type": "string" },
                            "max_chars": { "type": "integer", "default": 12000 },
                            "proxy": { "type": "string", "enum": ["auto", "never", "always"], "default": "auto" }
                        },
                        "required": ["url"]
                    }
                }
            ]
        }),
    ]
}
