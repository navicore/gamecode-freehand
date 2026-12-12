pub mod bridge;
pub mod store;

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rquickjs::prelude::Async;
use rquickjs::{AsyncContext, AsyncRuntime, CatchResultExt, Function, Promise};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::runtime::Handle;
use tokio_util::sync::CancellationToken;

use crate::bash::truncate_middle;
use crate::codemode::bridge::{BOOTSTRAP_JS, CodemodeHost};
use crate::error::CoreError;

pub use store::SessionStore;

const MIN_TIMEOUT_MS: u64 = 100;
const MAX_TIMEOUT_MS: u64 = 300_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodemodeConfig {
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_memory_limit_mb")]
    pub memory_limit_mb: usize,
    #[serde(default = "default_max_stack_kb")]
    pub max_stack_kb: usize,
}

impl Default for CodemodeConfig {
    fn default() -> Self {
        Self {
            timeout_ms: default_timeout_ms(),
            memory_limit_mb: default_memory_limit_mb(),
            max_stack_kb: default_max_stack_kb(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct CodemodeArgs {
    pub code: String,
    pub description: String,
    pub timeout_ms: u64,
}

#[derive(Debug, Clone)]
pub struct CodemodeResult {
    pub output: String,
    pub ok: bool,
    pub timed_out: bool,
    pub duration_s: f64,
    pub output_chars: usize,
}

pub fn parse_args(raw_json: &str, default_timeout_ms: u64) -> Result<CodemodeArgs, String> {
    let val: Value = serde_json::from_str(raw_json)
        .map_err(|e| format!("codemode: arguments are not valid JSON ({e})"))?;
    let obj = val
        .as_object()
        .ok_or_else(|| "codemode: arguments must be a JSON object".to_string())?;

    let code = obj
        .get("code")
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "codemode: missing required non-empty string 'code'".to_string())?;

    let description = obj
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "codemode: missing required non-empty string 'description'".to_string())?;

    let timeout_ms = match obj.get("timeout_ms") {
        None | Some(Value::Null) => default_timeout_ms,
        Some(v) => {
            let n = v
                .as_u64()
                .ok_or_else(|| format!("codemode: timeout_ms must be an integer, got {v}"))?;
            if !(MIN_TIMEOUT_MS..=MAX_TIMEOUT_MS).contains(&n) {
                return Err(format!(
                    "codemode: timeout_ms must be between {MIN_TIMEOUT_MS} and {MAX_TIMEOUT_MS}, got {n}"
                ));
            }
            n
        }
    };

    Ok(CodemodeArgs {
        code,
        description,
        timeout_ms,
    })
}

pub async fn run_codemode(
    args: &CodemodeArgs,
    host: CodemodeHost,
    output_path: &Path,
    max_chars: usize,
    cancel: CancellationToken,
) -> Result<CodemodeResult, CoreError> {
    let started = Instant::now();
    let timeout = Duration::from_millis(args.timeout_ms);
    let exec_cancel = cancel.child_token();
    let timed_out_flag = Arc::new(AtomicBool::new(false));

    let watchdog_cancel = exec_cancel.clone();
    let watchdog_flag = timed_out_flag.clone();
    let watchdog = tokio::spawn(async move {
        tokio::time::sleep(timeout).await;
        watchdog_flag.store(true, Ordering::SeqCst);
        watchdog_cancel.cancel();
    });

    let logs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let logs_ref = logs.clone();
    let code = args.code.clone();
    let cfg = host.config.codemode.clone();
    let handle = Handle::current();
    let cancel_for_js = exec_cancel.clone();
    let timeout_flag_for_js = timed_out_flag.clone();

    let eval_res = tokio::task::spawn_blocking(move || {
        handle.block_on(execute_js(
            code,
            host,
            cfg,
            timeout,
            logs_ref,
            cancel_for_js,
            timeout_flag_for_js,
        ))
    })
    .await
    .map_err(|e| CoreError::Config(format!("codemode worker panicked: {e}")))?;

    watchdog.abort();

    if cancel.is_cancelled() {
        return Err(CoreError::Cancelled);
    }

    let duration_s = started.elapsed().as_secs_f64();
    let timed_out = timed_out_flag.load(Ordering::SeqCst);
    let captured_logs = logs.lock().map(|l| l.clone()).unwrap_or_default();

    let (ok, body) = match eval_res {
        Ok(returned) if !timed_out => (true, format_body(&captured_logs, &returned)),
        Ok(_) => (false, format_body(&captured_logs, "")),
        Err(err) => {
            let mut text = format_body(&captured_logs, "");
            if !timed_out {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(&format!("Error: {err}"));
            }
            (false, text)
        }
    };

    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(output_path, &body)?;
    let output_chars = body.chars().count();
    let shown = truncate_middle(&body, max_chars, output_path);
    let tail = if timed_out {
        format!("[killed after {}ms timeout]", args.timeout_ms)
    } else if ok {
        format!("[ok, {duration_s:.2}s]")
    } else {
        format!("[error, {duration_s:.2}s]")
    };
    let output = if shown.trim().is_empty() {
        tail
    } else {
        format!("{}\n{tail}", shown.trim_end_matches('\n'))
    };

    Ok(CodemodeResult {
        output,
        ok,
        timed_out,
        duration_s,
        output_chars,
    })
}

async fn execute_js(
    code: String,
    host: CodemodeHost,
    cfg: CodemodeConfig,
    timeout: Duration,
    logs: Arc<Mutex<Vec<String>>>,
    cancel: CancellationToken,
    timed_out_flag: Arc<AtomicBool>,
) -> Result<String, String> {
    let runtime = AsyncRuntime::new().map_err(|e| format!("quickjs init failed: {e}"))?;
    runtime
        .set_memory_limit(cfg.memory_limit_mb.saturating_mul(1024 * 1024))
        .await;
    runtime
        .set_max_stack_size(cfg.max_stack_kb.saturating_mul(1024))
        .await;

    let deadline = Instant::now() + timeout;
    let int_cancel = cancel.clone();
    runtime
        .set_interrupt_handler(Some(Box::new(move || {
            if int_cancel.is_cancelled() {
                return true;
            }
            if Instant::now() >= deadline {
                timed_out_flag.store(true, Ordering::SeqCst);
                return true;
            }
            false
        })))
        .await;

    let ctx = AsyncContext::full(&runtime)
        .await
        .map_err(|e| format!("quickjs context failed: {e}"))?;

    let wrapped = format!(
        "(async () => {{\n  const __res = await (async () => {{\n{code}\n  }})();\n  \
         if (__res === undefined) return \"\";\n  \
         return typeof __res === \"string\" ? __res : JSON.stringify(__res, null, 2);\n}})()"
    );

    let outcome = ctx
        .async_with(async |ctx| {
            let g = ctx.globals();

            let log_sink = logs.clone();
            g.set(
                "__gc_log",
                Function::new(ctx.clone(), move |line: String| {
                    if let Ok(mut buf) = log_sink.lock() {
                        buf.push(line);
                    }
                }),
            )
            .map_err(|e| e.to_string())?;

            let store_set = host.store.clone();
            g.set(
                "__gc_store",
                Function::new(ctx.clone(), move |key: String, raw: String| -> String {
                    match serde_json::from_str::<Value>(&raw)
                        .map_err(|e| e.to_string())
                        .and_then(|v| store_set.set(&key, &v))
                    {
                        Ok(()) => json!({ "ok": true }).to_string(),
                        Err(e) => json!({ "err": e }).to_string(),
                    }
                }),
            )
            .map_err(|e| e.to_string())?;

            let store_get = host.store.clone();
            g.set(
                "__gc_load",
                Function::new(ctx.clone(), move |key: String| -> String {
                    match store_get.get(&key) {
                        Ok(Some(v)) => json!({ "found": true, "value": v }).to_string(),
                        Ok(None) => json!({ "found": false }).to_string(),
                        Err(e) => json!({ "err": e }).to_string(),
                    }
                }),
            )
            .map_err(|e| e.to_string())?;

            let host_api = host.clone();
            let cancel_api = cancel.clone();
            g.set(
                "__gc_api",
                Function::new(
                    ctx.clone(),
                    Async(move |query_raw: String| {
                        let h = host_api.clone();
                        let c = cancel_api.clone();
                        async move {
                            let task = tokio::spawn(async move {
                                let q = serde_json::from_str::<Value>(&query_raw)
                                    .unwrap_or(Value::Null);
                                match h.handle_api(q, c).await {
                                    Ok(v) => json!({ "ok": v }).to_string(),
                                    Err(e) => json!({ "err": e }).to_string(),
                                }
                            });
                            Ok::<String, rquickjs::Error>(
                                task.await.unwrap_or_else(|e| {
                                    json!({ "err": e.to_string() }).to_string()
                                }),
                            )
                        }
                    }),
                ),
            )
            .map_err(|e| e.to_string())?;

            let host_call = host.clone();
            let cancel_call = cancel.clone();
            g.set(
                "__gc_call",
                Function::new(
                    ctx.clone(),
                    Async(move |target: String, method: String, args_raw: String| {
                        let h = host_call.clone();
                        let c = cancel_call.clone();
                        async move {
                            let task = tokio::spawn(async move {
                                let args =
                                    serde_json::from_str::<Value>(&args_raw).unwrap_or(json!({}));
                                match h.handle_call(&target, &method, args, timeout, c).await {
                                    Ok(v) => json!({ "ok": v }).to_string(),
                                    Err(e) => json!({ "err": e }).to_string(),
                                }
                            });
                            Ok::<String, rquickjs::Error>(
                                task.await.unwrap_or_else(|e| {
                                    json!({ "err": e.to_string() }).to_string()
                                }),
                            )
                        }
                    }),
                ),
            )
            .map_err(|e| e.to_string())?;

            ctx.eval::<(), _>(BOOTSTRAP_JS)
                .catch(&ctx)
                .map_err(|e| format!("sandbox bootstrap failed: {e}"))?;

            let promise: Promise = ctx.eval(wrapped).catch(&ctx).map_err(|e| e.to_string())?;

            promise
                .into_future::<String>()
                .await
                .catch(&ctx)
                .map_err(|e| e.to_string())
        })
        .await;

    runtime.set_interrupt_handler(None).await;
    match outcome {
        Ok(res) => res,
        Err(job_err) => Err(format!("async job failed: {job_err}")),
    }
}

fn format_body(logs: &[String], returned: &str) -> String {
    match (logs.is_empty(), returned.is_empty()) {
        (true, true) => String::new(),
        (false, true) => logs.join("\n"),
        (true, false) => returned.to_string(),
        (false, false) => format!("{}\n--- return ---\n{returned}", logs.join("\n")),
    }
}

fn default_timeout_ms() -> u64 {
    60_000
}

fn default_memory_limit_mb() -> usize {
    64
}

fn default_max_stack_kb() -> usize {
    1024
}
