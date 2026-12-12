mod env;

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::config::ShellEnvPolicy;
use crate::error::CoreError;

pub use env::{filter_env, truncate_middle};

const MAX_READ_BYTES: u64 = 4_000_000;
const HALF_READ_BYTES: usize = 2_000_000;

#[derive(Debug, Clone)]
pub struct BashArgs {
    pub command: String,
    pub description: String,
    pub timeout_s: u64,
}

#[derive(Debug, Clone)]
pub struct BashResult {
    pub output: String,
    pub exit_code: i32,
    pub timed_out: bool,
    pub duration_s: f64,
    pub output_chars: usize,
}

pub fn parse_args(raw_json: &str, default_timeout_s: u64) -> Result<BashArgs, String> {
    let val: Value = serde_json::from_str(raw_json)
        .map_err(|e| format!("bash: arguments are not valid JSON ({e})"))?;
    let obj = val
        .as_object()
        .ok_or_else(|| "bash: arguments must be a JSON object".to_string())?;

    let command = obj
        .get("command")
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "bash: missing required non-empty string 'command'".to_string())?;

    let description = obj
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "bash: missing required non-empty string 'description'".to_string())?;

    let timeout_s = match obj.get("timeout_s") {
        None | Some(Value::Null) => default_timeout_s,
        Some(v) => {
            let n = v
                .as_u64()
                .or_else(|| v.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64))
                .ok_or_else(|| {
                    format!("bash: timeout_s must be an integer number of seconds, got {v}")
                })?;
            if !(1..=86_400).contains(&n) {
                return Err(format!(
                    "bash: timeout_s must be between 1 and 86400 seconds, got {n}"
                ));
            }
            n
        }
    };

    Ok(BashArgs {
        command,
        description,
        timeout_s,
    })
}

pub async fn run_bash(
    args: &BashArgs,
    workdir: &Path,
    output_path: &Path,
    env_policy: &ShellEnvPolicy,
    session_dir: &Path,
    max_chars: usize,
    cancel: CancellationToken,
) -> Result<BashResult, CoreError> {
    fs::create_dir_all(workdir)?;
    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let prefix = format!("$ {}\n", args.command);
    let mut out_file = File::create(output_path)?;
    out_file.write_all(prefix.as_bytes())?;
    out_file.flush()?;
    let stderr_file = out_file.try_clone()?;

    let base_env: BTreeMap<String, String> = std::env::vars().collect();
    let filtered_env = filter_env(&base_env, env_policy, session_dir);

    let shell = find_shell();
    let mut cmd = Command::new(&shell);
    cmd.arg("-lc")
        .arg(&args.command)
        .current_dir(workdir)
        .stdin(Stdio::null())
        .stdout(Stdio::from(out_file))
        .stderr(Stdio::from(stderr_file))
        .env_clear()
        .envs(&filtered_env);

    // Isolate the command in its own session/process group so timeout/cancel kills descendants.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let started = Instant::now();
    let mut child = cmd.spawn()?;
    let pid = child.id();

    let mut timed_out = false;
    let exit_code: i32;
    tokio::select! {
        status = child.wait() => {
            exit_code = status?.code().unwrap_or(-1);
        }
        _ = tokio::time::sleep(Duration::from_secs(args.timeout_s)) => {
            timed_out = true;
            kill_group(pid);
            exit_code = child.wait().await.ok().and_then(|s| s.code()).unwrap_or(-9);
        }
        _ = cancel.cancelled() => {
            kill_group(pid);
            let _ = child.wait().await;
            return Err(CoreError::Cancelled);
        }
    }

    let duration_s = started.elapsed().as_secs_f64();
    let raw_text = read_output_bounded(output_path)?;
    let body = raw_text.strip_prefix(&prefix).unwrap_or(&raw_text);
    let output_chars = body.chars().count();
    let shown = truncate_middle(body, max_chars, output_path);
    let tail = if timed_out {
        format!("[killed after {}s timeout]", args.timeout_s)
    } else {
        format!("[exit {exit_code}, {duration_s:.1}s]")
    };
    let output = if shown.trim().is_empty() {
        tail
    } else {
        format!("{}\n{tail}", shown.trim_end_matches('\n'))
    };

    Ok(BashResult {
        output,
        exit_code,
        timed_out,
        duration_s,
        output_chars,
    })
}

fn read_output_bounded(path: &Path) -> Result<String, CoreError> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    if size <= MAX_READ_BYTES {
        let mut buf = Vec::with_capacity(size as usize);
        file.read_to_end(&mut buf)?;
        return Ok(String::from_utf8_lossy(&buf).into_owned());
    }
    let mut head = vec![0u8; HALF_READ_BYTES];
    file.read_exact(&mut head)?;
    file.seek(SeekFrom::End(-(HALF_READ_BYTES as i64)))?;
    let mut tail = vec![0u8; HALF_READ_BYTES];
    file.read_exact(&mut tail)?;
    let omitted = size - (HALF_READ_BYTES as u64 * 2);
    Ok(format!(
        "{}\n…[{omitted} bytes omitted here; full output: {}]…\n{}",
        String::from_utf8_lossy(&head),
        path.display(),
        String::from_utf8_lossy(&tail)
    ))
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

fn find_shell() -> String {
    for candidate in ["/bin/bash", "/usr/bin/bash", "/bin/sh"] {
        if Path::new(candidate).is_file() {
            return candidate.to_string();
        }
    }
    "bash".to_string()
}
