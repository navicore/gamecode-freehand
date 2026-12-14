use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::mcp::client::McpClient;
use crate::mcp::config::McpServerSpec;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum DaemonRequest {
    Tools,
    Call { tool: String, arguments: Value },
    Stop,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DaemonResponse {
    pub ok: Option<Value>,
    pub err: Option<String>,
}

/// Serve a persistent stdio MCP server over a Unix domain socket until idle or stopped.
pub async fn serve_daemon(sock_path: &Path, spec: McpServerSpec) -> Result<(), String> {
    if let Some(parent) = sock_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    if sock_path.exists() {
        // Check if another live daemon already owns this socket.
        if UnixStream::connect(sock_path).await.is_ok() {
            return Ok(());
        }
        let _ = fs::remove_file(sock_path);
    }

    let listener = UnixListener::bind(sock_path)
        .map_err(|e| format!("failed to bind {}: {e}", sock_path.display()))?;

    let client = McpClient::connect(&spec, CancellationToken::new()).await?;
    let shared = Arc::new(Mutex::new(client));
    let idle = Duration::from_secs(spec.idle_s.max(5));

    loop {
        let accepted = tokio::select! {
            res = listener.accept() => res,
            _ = tokio::time::sleep(idle) => break,
        };
        let Ok((stream, _)) = accepted else { break };
        let stop = handle_conn(stream, &shared).await;
        if stop {
            break;
        }
        if !shared.lock().await.is_alive() {
            break;
        }
    }

    let _ = fs::remove_file(sock_path);
    Ok(())
}

async fn handle_conn(mut stream: UnixStream, client: &Arc<Mutex<McpClient>>) -> bool {
    let (read_half, mut write_half) = stream.split();
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
        return false;
    }
    let req: DaemonRequest = match serde_json::from_str(line.trim()) {
        Ok(r) => r,
        Err(e) => {
            let _ = write_resp(
                &mut write_half,
                DaemonResponse {
                    ok: None,
                    err: Some(format!("invalid daemon request: {e}")),
                },
            )
            .await;
            return false;
        }
    };

    let mut stop = false;
    let resp = match req {
        DaemonRequest::Stop => {
            stop = true;
            DaemonResponse {
                ok: Some(json!({ "stopped": true })),
                err: None,
            }
        }
        DaemonRequest::Tools => {
            let mut guard = client.lock().await;
            match guard.list_tools(CancellationToken::new()).await {
                Ok(tools) => DaemonResponse {
                    ok: serde_json::to_value(tools).ok(),
                    err: None,
                },
                Err(e) => DaemonResponse {
                    ok: None,
                    err: Some(e),
                },
            }
        }
        DaemonRequest::Call { tool, arguments } => {
            let mut guard = client.lock().await;
            match guard
                .call_tool(&tool, arguments, None, CancellationToken::new())
                .await
            {
                Ok(val) => DaemonResponse {
                    ok: Some(val),
                    err: None,
                },
                Err(e) => DaemonResponse {
                    ok: None,
                    err: Some(e),
                },
            }
        }
    };
    let _ = write_resp(&mut write_half, resp).await;
    stop
}

async fn write_resp(
    w: &mut tokio::net::unix::WriteHalf<'_>,
    resp: DaemonResponse,
) -> Result<(), String> {
    let mut s = serde_json::to_string(&resp).map_err(|e| e.to_string())?;
    s.push('\n');
    w.write_all(s.as_bytes()).await.map_err(|e| e.to_string())?;
    w.flush().await.map_err(|e| e.to_string())
}

pub async fn send_daemon_request(
    sock_path: &Path,
    req: &DaemonRequest,
    timeout: Duration,
) -> Result<Value, String> {
    let mut stream = tokio::time::timeout(timeout, UnixStream::connect(sock_path))
        .await
        .map_err(|_| "MCP daemon connect timed out".to_string())?
        .map_err(|e| format!("MCP daemon connect failed: {e}"))?;

    let mut line = serde_json::to_string(req).map_err(|e| e.to_string())?;
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .await
        .map_err(|e| format!("MCP daemon write failed: {e}"))?;
    stream
        .flush()
        .await
        .map_err(|e| format!("MCP daemon flush failed: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut reply = String::new();
    tokio::time::timeout(timeout, reader.read_line(&mut reply))
        .await
        .map_err(|_| format!("MCP daemon timed out after {}s", timeout.as_secs()))?
        .map_err(|e| format!("MCP daemon read failed: {e}"))?;

    let resp: DaemonResponse = serde_json::from_str(reply.trim())
        .map_err(|e| format!("MCP daemon invalid response: {e}"))?;
    if let Some(err) = resp.err {
        return Err(err);
    }
    Ok(resp.ok.unwrap_or(Value::Null))
}

/// Spawn a detached `gc mcp _daemon <name>` process and wait briefly for its socket to appear.
pub async fn ensure_daemon_running(
    exe: &Path,
    server_name: &str,
    sock_path: &Path,
) -> Result<(), String> {
    if UnixStream::connect(sock_path).await.is_ok() {
        return Ok(());
    }
    let mut cmd = tokio::process::Command::new(exe);
    cmd.args(["mcp", "_daemon", server_name])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let _child = cmd
        .spawn()
        .map_err(|e| format!("failed to start MCP daemon: {e}"))?;

    for _ in 0..50 {
        if UnixStream::connect(sock_path).await.is_ok() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(format!(
        "MCP daemon for '{server_name}' did not open {}",
        sock_path.display()
    ))
}
