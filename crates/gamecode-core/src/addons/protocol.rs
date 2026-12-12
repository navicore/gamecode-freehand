use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

const MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolSpec {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_params")]
    pub parameters: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum AddonDescriptor {
    Namespace {
        namespace: String,
        #[serde(default)]
        description: String,
        tools: Vec<ToolSpec>,
    },
    Single {
        name: String,
        #[serde(default)]
        description: String,
        #[serde(default = "default_params")]
        parameters: Value,
    },
}

impl AddonDescriptor {
    pub fn primary_name(&self) -> &str {
        match self {
            Self::Namespace { namespace, .. } => namespace,
            Self::Single { name, .. } => name,
        }
    }

    pub fn description(&self) -> &str {
        match self {
            Self::Namespace { description, .. } | Self::Single { description, .. } => description,
        }
    }

    pub fn is_namespace(&self) -> bool {
        matches!(self, Self::Namespace { .. })
    }
}

pub async fn describe_executable(
    exe: &Path,
    timeout: Duration,
    cancel: CancellationToken,
) -> Result<AddonDescriptor, String> {
    let raw = run_process(exe, &["--describe"], None, None, timeout, cancel).await?;
    serde_json::from_str::<AddonDescriptor>(raw.trim()).map_err(|e| {
        format!(
            "addon {} --describe returned invalid JSON: {e}",
            exe.display()
        )
    })
}

pub async fn invoke_executable(
    exe: &Path,
    tool: Option<&str>,
    args: Value,
    workdir: &Path,
    timeout: Duration,
    cancel: CancellationToken,
) -> Result<Value, String> {
    let payload = match tool {
        Some(name) => json!({ "tool": name, "arguments": args }),
        None => args,
    };
    let mut stdin_bytes = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
    stdin_bytes.push(b'\n');

    let stdout = run_process(exe, &[], Some(&stdin_bytes), Some(workdir), timeout, cancel).await?;
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Ok(Value::Null);
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(v) => Ok(v),
        Err(_) => Ok(Value::String(trimmed.to_string())),
    }
}

async fn run_process(
    exe: &Path,
    args: &[&str],
    stdin_data: Option<&[u8]>,
    workdir: Option<&Path>,
    timeout: Duration,
    cancel: CancellationToken,
) -> Result<String, String> {
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .stdin(if stdin_data.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = workdir
        && dir.is_dir()
    {
        cmd.current_dir(dir);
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
        .map_err(|e| format!("failed to spawn {}: {e}", exe.display()))?;
    let pid = child.id();

    if let Some(bytes) = stdin_data
        && let Some(mut stdin) = child.stdin.take()
    {
        let _ = stdin.write_all(bytes).await;
        let _ = stdin.shutdown().await;
    }

    let wait_fut = child.wait_with_output();
    let output = tokio::select! {
        res = wait_fut => res.map_err(|e| format!("addon {} failed: {e}", exe.display()))?,
        _ = tokio::time::sleep(timeout) => {
            kill_group(pid);
            return Err(format!("addon {} timed out after {}s", exe.display(), timeout.as_secs()));
        }
        _ = cancel.cancelled() => {
            kill_group(pid);
            return Err("cancelled".to_string());
        }
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            format!("exited with status {}", output.status.code().unwrap_or(-1))
        };
        return Err(detail);
    }

    let slice = &output.stdout[..output.stdout.len().min(MAX_OUTPUT_BYTES)];
    Ok(String::from_utf8_lossy(slice).into_owned())
}

fn kill_group(pid: Option<u32>) {
    if let Some(p) = pid
        && let Ok(pgid) = i32::try_from(p)
    {
        unsafe {
            libc::killpg(pgid, libc::SIGKILL);
        }
    }
}

fn default_params() -> Value {
    json!({ "type": "object", "properties": {} })
}
