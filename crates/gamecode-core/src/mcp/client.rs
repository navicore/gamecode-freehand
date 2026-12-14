use std::time::Duration;

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::addons::ToolSpec;
use crate::mcp::config::McpServerSpec;
use crate::mcp::transport::{HttpTransport, StdioTransport};

const PROTOCOL_VERSION: &str = "2025-03-26";

enum Transport {
    Stdio(Box<StdioTransport>),
    Http(HttpTransport),
}

pub struct McpClient {
    transport: Transport,
    next_id: u64,
    default_timeout: Duration,
}

impl McpClient {
    pub async fn connect(spec: &McpServerSpec, cancel: CancellationToken) -> Result<Self, String> {
        let transport = if spec.is_stdio() {
            Transport::Stdio(Box::new(StdioTransport::spawn(spec)?))
        } else if spec.is_http() {
            Transport::Http(HttpTransport::new(spec)?)
        } else {
            return Err("MCP server spec must set either 'command' or 'url'".into());
        };
        let mut client = Self {
            transport,
            next_id: 0,
            default_timeout: Duration::from_secs(spec.timeout_s.max(1)),
        };
        client.initialize(cancel).await?;
        Ok(client)
    }

    pub fn is_alive(&mut self) -> bool {
        match &mut self.transport {
            Transport::Stdio(s) => s.is_alive(),
            Transport::Http(_) => true,
        }
    }

    async fn initialize(&mut self, cancel: CancellationToken) -> Result<(), String> {
        let _ = self
            .rpc(
                "initialize",
                Some(json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": { "name": "gamecode", "version": env!("CARGO_PKG_VERSION") }
                })),
                self.default_timeout,
                cancel.clone(),
            )
            .await?;

        let notif = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        });
        match &mut self.transport {
            Transport::Stdio(s) => s.send(&notif).await?,
            Transport::Http(h) => {
                // Some stateless HTTP servers return 202 or 204; ignore minor notify quirks.
                let _ = h.notify(&notif, self.default_timeout, cancel).await;
            }
        }
        Ok(())
    }

    pub async fn list_tools(&mut self, cancel: CancellationToken) -> Result<Vec<ToolSpec>, String> {
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..32 {
            let params = cursor.as_ref().map(|c| json!({ "cursor": c }));
            let result = self
                .rpc("tools/list", params, self.default_timeout, cancel.clone())
                .await?;
            if let Some(arr) = result.get("tools").and_then(Value::as_array) {
                for item in arr {
                    let Some(name) = item.get("name").and_then(Value::as_str) else {
                        continue;
                    };
                    let description = item
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let parameters = item
                        .get("inputSchema")
                        .cloned()
                        .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
                    tools.push(ToolSpec {
                        name: name.to_string(),
                        description,
                        parameters,
                    });
                }
            }
            cursor = result
                .get("nextCursor")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if cursor.is_none() {
                break;
            }
        }
        Ok(tools)
    }

    pub async fn call_tool(
        &mut self,
        tool: &str,
        arguments: Value,
        timeout: Option<Duration>,
        cancel: CancellationToken,
    ) -> Result<Value, String> {
        let t = timeout.unwrap_or(self.default_timeout);
        let result = self
            .rpc(
                "tools/call",
                Some(json!({ "name": tool, "arguments": arguments })),
                t,
                cancel,
            )
            .await?;

        let is_error = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let normalized = normalize_call_result(&result);
        if is_error {
            let msg = match normalized {
                Value::String(s) => s,
                other => other.to_string(),
            };
            return Err(msg);
        }
        Ok(normalized)
    }

    async fn rpc(
        &mut self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        let mut req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
        });
        if let Some(p) = params {
            req["params"] = p;
        }
        let resp = match &mut self.transport {
            Transport::Stdio(s) => s.request(id, &req, timeout, cancel).await?,
            Transport::Http(h) => h.request(id, &req, timeout, cancel).await?,
        };
        if let Some(err) = resp.get("error").filter(|v| !v.is_null()) {
            let msg = err
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| err.to_string());
            return Err(format!("MCP {method} error: {msg}"));
        }
        Ok(resp.get("result").cloned().unwrap_or(Value::Null))
    }
}

fn normalize_call_result(result: &Value) -> Value {
    if let Some(sc) = result.get("structuredContent").filter(|v| !v.is_null()) {
        return sc.clone();
    }
    let Some(content) = result.get("content").and_then(Value::as_array) else {
        return result.clone();
    };
    if content.is_empty() {
        return Value::Null;
    }
    let mut texts = Vec::new();
    let mut all_text = true;
    for part in content {
        if part.get("type").and_then(Value::as_str) == Some("text")
            && let Some(t) = part.get("text").and_then(Value::as_str)
        {
            texts.push(t);
        } else {
            all_text = false;
        }
    }
    if all_text {
        let joined = texts.join("\n");
        if let Ok(parsed) = serde_json::from_str::<Value>(joined.trim()) {
            return parsed;
        }
        return Value::String(joined);
    }
    result.clone()
}
