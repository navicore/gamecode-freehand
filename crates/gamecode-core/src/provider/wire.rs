use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::config::Profile;
use crate::error::ApiError;
use crate::transcript::{Message, ToolCall, ToolCallFunction};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub cached_tokens: u64,
    pub completion_tokens: u64,
    pub cost_usd: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub system_prompt: String,
    pub messages: Vec<Message>,
    pub profile: Profile,
    pub include_tools: bool,
}

#[derive(Debug, Clone)]
pub struct ChatResponse {
    pub assistant: Message,
    pub tool_calls: Vec<ToolCall>,
    pub reply: String,
    pub usage: Usage,
    pub finish_reason: Option<String>,
}

pub fn tool_specs() -> Value {
    json!([
        {
            "type": "function",
            "function": {
                "name": "bash",
                "description": "Run a bash command (bash -lc) in the session workdir. Returns combined stdout+stderr and the exit code; the process group is killed after timeout_s seconds. For a job that should keep running, start it detached and log to a file: nohup CMD > LOG 2>&1 & then read LOG later.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "command": { "type": "string" },
                        "description": {
                            "type": "string",
                            "description": "Required: a clear, concise description of what this command does in active voice (5-10 words for simple commands; add context for pipes or complex flags). Do not echo the raw command text or flags."
                        },
                        "timeout_s": {
                            "type": "integer",
                            "description": "Seconds before the command is killed"
                        }
                    },
                    "required": ["command", "description"],
                    "additionalProperties": false
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "edit",
                "description": "Preview and apply exact-text replacements in a file. oldText must match exactly and occur once in the original file. Returns a line-numbered diff; missing files, duplicate matches, overlaps, and no-change replacements fail explicitly.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "File path relative to the session workdir (or absolute)." },
                        "oldText": { "type": "string", "description": "Exact text to replace, for a single edit." },
                        "newText": { "type": "string", "description": "Replacement text, for a single edit." },
                        "edits": {
                            "type": "array",
                            "description": "Multiple disjoint replacements to apply in one call (alternative to oldText/newText).",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "oldText": { "type": "string" },
                                    "newText": { "type": "string" }
                                },
                                "required": ["oldText", "newText"],
                                "additionalProperties": false
                            }
                        }
                    },
                    "required": ["path"],
                    "additionalProperties": false
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "codemode",
                "description": "Run an async ES2023 JavaScript body in an embedded QuickJS sandbox (no Node/fs/fetch globals). Use `await api()`, `await api(\"name\")`, or `await api({ query })` to inspect built-ins (`tools.bash`, `tools.edit`, `tools.ask`) and installed CLI add-ons (`tools.<name>(args)` or `tools.<ns>.<fn>(args)`). Batch concurrent calls with `Promise.allSettled`, filter/join results in JS so only what you `return` or `console.log()` enters context, and persist JSON across calls with `store(key, value)` / `load(key)`.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "code": {
                            "type": "string",
                            "description": "Raw async JavaScript function body (no markdown fence)."
                        },
                        "description": {
                            "type": "string",
                            "description": "Required: concise active-voice summary of what this script does."
                        },
                        "timeout_ms": {
                            "type": "integer",
                            "description": "Timeout in milliseconds (100-300000)."
                        }
                    },
                    "required": ["code", "description"],
                    "additionalProperties": false
                }
            }
        }
    ])
}

pub fn build_request_body(req: &ChatRequest) -> Value {
    let mut messages = Vec::with_capacity(req.messages.len() + 1);
    messages.push(json!({
        "role": "system",
        "content": req.system_prompt,
    }));

    for item in &req.messages {
        let mut msg = item.clone();
        if msg.role == "assistant" {
            if !req.profile.echo_reasoning {
                msg.reasoning_content = None;
                msg.reasoning_details = None;
                msg.extra.remove("reasoning");
            } else if req.profile.fill_empty_reasoning
                && msg.tool_calls.as_ref().is_some_and(|c| !c.is_empty())
                && msg.reasoning_content.is_none()
            {
                let fallback = msg
                    .extra
                    .get("reasoning")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                msg.reasoning_content = Some(fallback);
            }
        }
        if let Ok(v) = serde_json::to_value(&msg) {
            messages.push(v);
        }
    }

    let mut body = Map::new();
    body.insert("model".into(), Value::String(req.profile.model.clone()));
    body.insert("messages".into(), Value::Array(messages));
    if req.include_tools {
        body.insert("tools".into(), tool_specs());
    }
    body.insert("stream".into(), Value::Bool(true));
    body.insert("stream_options".into(), json!({ "include_usage": true }));

    for (k, v) in &req.profile.extra_body {
        body.insert(k.clone(), v.clone());
    }
    Value::Object(body)
}

pub fn parse_usage(val: &Value) -> Usage {
    let prompt = val
        .get("prompt_tokens")
        .or_else(|| val.get("input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let completion = val
        .get("completion_tokens")
        .or_else(|| val.get("output_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cached = val
        .get("prompt_tokens_details")
        .and_then(|d| d.get("cached_tokens"))
        .or_else(|| val.get("cached_tokens"))
        .or_else(|| val.get("cache_read_input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cost_usd = val.get("cost").and_then(Value::as_f64);

    Usage {
        prompt_tokens: prompt,
        cached_tokens: cached,
        completion_tokens: completion,
        cost_usd,
    }
}

pub fn parse_json_response(data: &Value) -> Result<ChatResponse, ApiError> {
    if let Some(err) = data.get("error").filter(|v| !v.is_null()) {
        return Err(ApiError::stream(err.to_string()));
    }
    let choice = data
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .ok_or_else(|| ApiError::stream("response missing choices[0]"))?;

    let msg_val = choice
        .get("message")
        .ok_or_else(|| ApiError::stream("choice missing message"))?;

    let reply = msg_val
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let reasoning_content = msg_val
        .get("reasoning_content")
        .or_else(|| msg_val.get("reasoning"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let reasoning_details = msg_val
        .get("reasoning_details")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .cloned();

    let tool_calls = parse_tool_calls(msg_val.get("tool_calls"));
    let finish_reason = choice
        .get("finish_reason")
        .and_then(Value::as_str)
        .map(str::to_string);
    let usage = data.get("usage").map(parse_usage).unwrap_or_default();

    let assistant =
        build_assistant_message(&reply, &tool_calls, reasoning_content, reasoning_details);
    Ok(ChatResponse {
        assistant,
        tool_calls,
        reply,
        usage,
        finish_reason,
    })
}

pub fn build_assistant_message(
    reply: &str,
    tool_calls: &[ToolCall],
    reasoning_content: Option<String>,
    reasoning_details: Option<Vec<Value>>,
) -> Message {
    let content = if reply.is_empty() && !tool_calls.is_empty() {
        None
    } else {
        Some(Value::String(reply.to_string()))
    };
    Message {
        role: "assistant".to_string(),
        content,
        tool_calls: if tool_calls.is_empty() {
            None
        } else {
            Some(tool_calls.to_vec())
        },
        tool_call_id: None,
        reasoning_content,
        reasoning_details,
        extra: Map::new(),
    }
}

fn parse_tool_calls(val: Option<&Value>) -> Vec<ToolCall> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .enumerate()
        .filter_map(|(i, tc)| {
            let func = tc.get("function")?;
            let name = func.get("name").and_then(Value::as_str)?.to_string();
            let arguments = func
                .get("arguments")
                .and_then(Value::as_str)
                .unwrap_or("{}")
                .to_string();
            let id = tc
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("call_{i}"));
            Some(ToolCall {
                id,
                kind: "function".to_string(),
                function: ToolCallFunction { name, arguments },
            })
        })
        .collect()
}
