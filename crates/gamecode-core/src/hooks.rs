use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::process::Command;

const DEFAULT_TIMEOUT_S: f64 = 15.0;
const MAX_TIMEOUT_S: f64 = 120.0;
const MAX_REASON_BYTES: u64 = 64 * 1024;
const MAX_REASON_CHARS: usize = 1_000;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HooksConfig {
    #[serde(default)]
    pub on_session_start: Vec<HookEntry>,
    #[serde(default)]
    pub pre_bash: Vec<HookEntry>,
    #[serde(default)]
    pub post_bash: Vec<HookEntry>,
    #[serde(default)]
    pub post_turn: Vec<HookEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum HookEntry {
    Command(String),
    Detailed {
        command: String,
        #[serde(default = "default_timeout_s")]
        timeout_s: f64,
    },
}

#[derive(Debug, Clone)]
pub struct HookSpec {
    pub command: String,
    pub timeout_s: f64,
}

impl HooksConfig {
    pub fn specs_for(&self, event: &str) -> Vec<HookSpec> {
        let entries = match event {
            "on_session_start" => &self.on_session_start,
            "pre_bash" => &self.pre_bash,
            "post_bash" => &self.post_bash,
            "post_turn" => &self.post_turn,
            _ => return Vec::new(),
        };
        entries
            .iter()
            .filter_map(|e| {
                let (cmd, raw_t) = match e {
                    HookEntry::Command(s) => (s.trim(), DEFAULT_TIMEOUT_S),
                    HookEntry::Detailed { command, timeout_s } => (command.trim(), *timeout_s),
                };
                if cmd.is_empty() {
                    return None;
                }
                let timeout_s = if raw_t.is_finite() {
                    raw_t.clamp(1.0, MAX_TIMEOUT_S)
                } else {
                    DEFAULT_TIMEOUT_S
                };
                Some(HookSpec {
                    command: cmd.to_string(),
                    timeout_s,
                })
            })
            .collect()
    }
}

/// Run all user-configured hooks for `event`.
/// When `blocking` is true (used by `pre_bash`), the first non-zero exit, timeout, or spawn
/// failure returns `Some(reason)` so the caller refuses the command.
pub async fn run_event(
    hooks: &HooksConfig,
    event: &str,
    mut payload: Map<String, Value>,
    cwd: &Path,
    blocking: bool,
) -> Option<String> {
    let specs = hooks.specs_for(event);
    if specs.is_empty() {
        return None;
    }
    payload.insert("event".into(), Value::String(event.to_string()));
    let mut body = serde_json::to_vec(&Value::Object(payload)).ok()?;
    body.push(b'\n');

    for spec in specs {
        if let Some(reason) = run_one(&spec, &body, cwd, blocking).await
            && blocking
        {
            return Some(reason);
        }
    }
    None
}

async fn run_one(spec: &HookSpec, body: &[u8], cwd: &Path, blocking: bool) -> Option<String> {
    // Use anonymous temp files instead of pipes so background children spawned by a hook
    // keep running without holding a pipe open until the hook timeout expires.
    let mut stdin_f = match tempfile::tempfile() {
        Ok(f) => f,
        Err(e) => return blocking.then(|| format!("hook temp stdin failed ({e})")),
    };
    if let Err(e) = stdin_f
        .write_all(body)
        .and_then(|_| stdin_f.seek(SeekFrom::Start(0)))
    {
        return blocking.then(|| format!("hook stdin write failed ({e})"));
    }
    let mut stdout_f = match tempfile::tempfile() {
        Ok(f) => f,
        Err(e) => return blocking.then(|| format!("hook temp stdout failed ({e})")),
    };
    let mut stderr_f = match tempfile::tempfile() {
        Ok(f) => f,
        Err(e) => return blocking.then(|| format!("hook temp stderr failed ({e})")),
    };
    let stdout_child = match stdout_f.try_clone() {
        Ok(f) => f,
        Err(e) => return blocking.then(|| format!("hook stdout clone failed ({e})")),
    };
    let stderr_child = match stderr_f.try_clone() {
        Ok(f) => f,
        Err(e) => return blocking.then(|| format!("hook stderr clone failed ({e})")),
    };

    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c")
        .arg(&spec.command)
        .stdin(Stdio::from(stdin_f))
        .stdout(Stdio::from(stdout_child))
        .stderr(Stdio::from(stderr_child));
    if cwd.is_dir() {
        cmd.current_dir(cwd);
    }
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return blocking.then(|| format!("hook could not run ({e})")),
    };
    let pid = child.id();
    let timeout = Duration::from_secs_f64(spec.timeout_s);

    let status = match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(st)) => st,
        Ok(Err(e)) => return blocking.then(|| format!("hook wait failed ({e})")),
        Err(_) => {
            if let Some(p) = pid
                && let Ok(pgid) = i32::try_from(p)
            {
                unsafe {
                    libc::killpg(pgid, libc::SIGKILL);
                }
            }
            let _ = child.wait().await;
            return blocking.then(|| format!("hook timed out after {}s", spec.timeout_s));
        }
    };

    if blocking && !status.success() {
        let reason = read_reason(&mut stderr_f, &mut stdout_f);
        if !reason.is_empty() {
            return Some(reason);
        }
        return Some(format!(
            "hook exited with status {}",
            status.code().unwrap_or(-1)
        ));
    }
    None
}

fn read_reason(stderr: &mut std::fs::File, stdout: &mut std::fs::File) -> String {
    for stream in [stderr, stdout] {
        if stream.seek(SeekFrom::Start(0)).is_err() {
            continue;
        }
        let mut buf = Vec::new();
        if stream.take(MAX_REASON_BYTES).read_to_end(&mut buf).is_ok() {
            let text = String::from_utf8_lossy(&buf).trim().to_string();
            if !text.is_empty() {
                return text.chars().take(MAX_REASON_CHARS).collect();
            }
        }
    }
    String::new()
}

fn default_timeout_s() -> f64 {
    DEFAULT_TIMEOUT_S
}
