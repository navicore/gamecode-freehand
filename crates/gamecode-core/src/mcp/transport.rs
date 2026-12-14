use std::collections::VecDeque;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio_util::sync::CancellationToken;

use crate::mcp::config::{McpServerSpec, expand_env_vars};

const MAX_STDERR_LINES: usize = 32;

pub struct StdioTransport {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
}

impl StdioTransport {
    pub fn spawn(spec: &McpServerSpec) -> Result<Self, String> {
        let program = spec
            .command
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "stdio MCP server missing 'command'".to_string())?;

        let mut cmd = Command::new(program);
        cmd.args(&spec.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        for (k, v) in &spec.env {
            cmd.env(k, expand_env_vars(v));
        }

        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn MCP server '{program}': {e}"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "MCP child missing stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "MCP child missing stdout".to_string())?;

        let stderr_tail = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_STDERR_LINES)));
        if let Some(stderr) = child.stderr.take() {
            let sink = stderr_tail.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr);
                let mut line = String::new();
                while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                    if let Ok(mut buf) = sink.lock() {
                        if buf.len() >= MAX_STDERR_LINES {
                            buf.pop_front();
                        }
                        buf.push_back(line.trim_end().to_string());
                    }
                    line.clear();
                }
            });
        }

        Ok(Self {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            stderr_tail,
        })
    }

    pub fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub async fn send(&mut self, msg: &Value) -> Result<(), String> {
        let mut line = serde_json::to_string(msg).map_err(|e| e.to_string())?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| format!("MCP stdin write failed: {e}{}", self.stderr_hint()))?;
        self.stdin
            .flush()
            .await
            .map_err(|e| format!("MCP stdin flush failed: {e}{}", self.stderr_hint()))
    }

    pub async fn request(
        &mut self,
        id: u64,
        msg: &Value,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<Value, String> {
        self.send(msg).await?;
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let mut line = String::new();
            let read_res = tokio::select! {
                res = self.stdout.read_line(&mut line) => res.map_err(|e| e.to_string())?,
                _ = tokio::time::sleep_until(deadline) => {
                    return Err(format!("MCP request timed out after {}s{}", timeout.as_secs(), self.stderr_hint()));
                }
                _ = cancel.cancelled() => return Err("cancelled".to_string()),
            };
            if read_res == 0 {
                return Err(format!(
                    "MCP server closed stdout unexpectedly{}",
                    self.stderr_hint()
                ));
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            // Decline server-initiated requests (sampling, roots, elicitation) safely.
            if val.get("method").is_some() && val.get("id").is_some() {
                let decline = json!({
                    "jsonrpc": "2.0",
                    "id": val["id"],
                    "error": { "code": -32601, "message": "client does not support server requests" }
                });
                let _ = self.send(&decline).await;
                continue;
            }
            if val.get("id").and_then(Value::as_u64) == Some(id) {
                return Ok(val);
            }
        }
    }

    fn stderr_hint(&self) -> String {
        let Ok(buf) = self.stderr_tail.lock() else {
            return String::new();
        };
        if buf.is_empty() {
            return String::new();
        }
        let joined: Vec<&str> = buf.iter().map(String::as_str).collect();
        format!(" (stderr: {})", joined.join(" | "))
    }
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        if let Some(pid) = self.child.id()
            && let Ok(pgid) = i32::try_from(pid)
        {
            unsafe {
                libc::killpg(pgid, libc::SIGKILL);
            }
        }
    }
}

pub struct HttpTransport {
    http: reqwest::Client,
    url: String,
    headers: HeaderMap,
    session_id: Option<String>,
}

impl HttpTransport {
    pub fn new(spec: &McpServerSpec) -> Result<Self, String> {
        let url = spec
            .url
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "HTTP MCP server missing 'url'".to_string())?
            .to_string();
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        for (k, v) in &spec.headers {
            let name = HeaderName::from_bytes(k.as_bytes())
                .map_err(|e| format!("invalid MCP header name '{k}': {e}"))?;
            let expanded = expand_env_vars(v);
            let val = HeaderValue::from_str(&expanded)
                .map_err(|e| format!("invalid MCP header value for '{k}': {e}"))?;
            headers.insert(name, val);
        }
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| format!("failed to create HTTP client: {e}"))?;
        Ok(Self {
            http,
            url,
            headers,
            session_id: None,
        })
    }

    pub async fn notify(
        &mut self,
        msg: &Value,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<(), String> {
        let _ = self.post(msg, timeout, cancel).await?;
        Ok(())
    }

    pub async fn request(
        &mut self,
        id: u64,
        msg: &Value,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<Value, String> {
        let (content_type, body) = self.post(msg, timeout, cancel).await?;
        if content_type.contains("text/event-stream") {
            extract_sse_response(&body, id)
        } else {
            serde_json::from_str::<Value>(body.trim())
                .map_err(|e| format!("MCP HTTP returned invalid JSON: {e}"))
        }
    }

    async fn post(
        &mut self,
        msg: &Value,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<(String, String), String> {
        let mut headers = self.headers.clone();
        if let Some(ref sid) = self.session_id
            && let Ok(val) = HeaderValue::from_str(sid)
        {
            headers.insert(HeaderName::from_static("mcp-session-id"), val);
        }
        let fut = self.http.post(&self.url).headers(headers).json(msg).send();
        let resp = tokio::select! {
            res = fut => res.map_err(|e| format!("MCP HTTP request failed: {e}"))?,
            _ = tokio::time::sleep(timeout) => {
                return Err(format!("MCP HTTP timed out after {}s", timeout.as_secs()));
            }
            _ = cancel.cancelled() => return Err("cancelled".to_string()),
        };

        if let Some(sid) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .filter(|s| !s.is_empty())
        {
            self.session_id = Some(sid.to_string());
        }
        let status = resp.status();
        let ct = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let body = tokio::select! {
            res = resp.text() => res.map_err(|e| format!("MCP HTTP read failed: {e}"))?,
            _ = tokio::time::sleep(timeout) => {
                return Err(format!("MCP HTTP body timed out after {}s", timeout.as_secs()));
            }
            _ = cancel.cancelled() => return Err("cancelled".to_string()),
        };
        if !status.is_success() {
            return Err(format!("MCP HTTP {}: {}", status.as_u16(), body.trim()));
        }
        Ok((ct, body))
    }
}

fn extract_sse_response(body: &str, id: u64) -> Result<Value, String> {
    let mut last_valid: Option<Value> = None;
    for line in body.lines() {
        let Some(rest) = line.strip_prefix("data:") else {
            continue;
        };
        let payload = rest.trim();
        if payload.is_empty() || payload == "[DONE]" {
            continue;
        }
        if let Ok(val) = serde_json::from_str::<Value>(payload) {
            if val.get("id").and_then(Value::as_u64) == Some(id) {
                return Ok(val);
            }
            if val.get("result").is_some() || val.get("error").is_some() {
                last_valid = Some(val);
            }
        }
    }
    last_valid.ok_or_else(|| "MCP SSE stream contained no JSON-RPC response".to_string())
}
