use serde_json::{Map, Value};
use tokio::sync::mpsc;

use crate::error::ApiError;
use crate::events::AgentEvent;
use crate::provider::wire::{ChatResponse, Usage, build_assistant_message, parse_usage};
use crate::transcript::{ToolCall, ToolCallFunction};

#[derive(Default)]
struct PartialToolCall {
    id: String,
    name: String,
    arguments: String,
}

#[derive(Default)]
pub struct SseAccumulator {
    line_buf: Vec<u8>,
    reply: String,
    reasoning: String,
    reasoning_details: Vec<Value>,
    tool_calls: Vec<PartialToolCall>,
    usage: Usage,
    finish_reason: Option<String>,
}

impl SseAccumulator {
    /// Feed a raw HTTP body chunk. Returns `Ok(true)` once `data: [DONE]` is seen.
    pub fn push_bytes(
        &mut self,
        chunk: &[u8],
        events: &mpsc::UnboundedSender<AgentEvent>,
    ) -> Result<bool, ApiError> {
        self.line_buf.extend_from_slice(chunk);
        while let Some(pos) = self.line_buf.iter().position(|&b| b == b'\n') {
            let mut raw_line: Vec<u8> = self.line_buf.drain(..=pos).collect();
            if raw_line.last() == Some(&b'\n') {
                raw_line.pop();
            }
            if raw_line.last() == Some(&b'\r') {
                raw_line.pop();
            }
            let line = String::from_utf8_lossy(&raw_line);
            if self.process_line(&line, events)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn flush_trailing(
        &mut self,
        events: &mpsc::UnboundedSender<AgentEvent>,
    ) -> Result<(), ApiError> {
        if self.line_buf.is_empty() {
            return Ok(());
        }
        let raw = std::mem::take(&mut self.line_buf);
        let line = String::from_utf8_lossy(&raw);
        let _ = self.process_line(line.trim_end_matches('\r'), events)?;
        Ok(())
    }

    pub fn finish(self) -> ChatResponse {
        let tool_calls: Vec<ToolCall> = self
            .tool_calls
            .into_iter()
            .enumerate()
            .filter(|(_, tc)| !tc.name.is_empty() || !tc.id.is_empty())
            .map(|(i, tc)| ToolCall {
                id: if tc.id.is_empty() {
                    format!("call_{i}")
                } else {
                    tc.id
                },
                kind: "function".to_string(),
                function: ToolCallFunction {
                    name: tc.name,
                    arguments: tc.arguments,
                },
            })
            .collect();

        let reasoning_content = if self.reasoning.is_empty() {
            None
        } else {
            Some(self.reasoning)
        };
        let reasoning_details = if self.reasoning_details.is_empty() {
            None
        } else {
            Some(self.reasoning_details)
        };
        let assistant = build_assistant_message(
            &self.reply,
            &tool_calls,
            reasoning_content,
            reasoning_details,
        );

        ChatResponse {
            assistant,
            tool_calls,
            reply: self.reply,
            usage: self.usage,
            finish_reason: self.finish_reason,
        }
    }

    fn process_line(
        &mut self,
        line: &str,
        events: &mpsc::UnboundedSender<AgentEvent>,
    ) -> Result<bool, ApiError> {
        let Some(rest) = line.strip_prefix("data:") else {
            return Ok(false);
        };
        let payload = rest.trim();
        if payload.is_empty() {
            return Ok(false);
        }
        if payload == "[DONE]" {
            return Ok(true);
        }
        let val: Value = serde_json::from_str(payload)
            .map_err(|e| ApiError::stream(format!("invalid SSE JSON chunk: {e}")))?;

        if let Some(err) = val.get("error").filter(|v| !v.is_null()) {
            return Err(ApiError::stream(err.to_string()));
        }
        if let Some(u) = val.get("usage").filter(|v| v.is_object()) {
            self.usage = parse_usage(u);
        }
        let Some(choice) = val
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
        else {
            return Ok(false);
        };
        if let Some(fr) = choice.get("finish_reason").and_then(Value::as_str) {
            self.finish_reason = Some(fr.to_string());
        }
        let Some(delta) = choice.get("delta").and_then(Value::as_object) else {
            return Ok(false);
        };

        if let Some(text) = delta.get("content").and_then(Value::as_str)
            && !text.is_empty()
        {
            self.reply.push_str(text);
            let _ = events.send(AgentEvent::TextDelta(text.to_string()));
        }

        if let Some(r) = delta
            .get("reasoning_content")
            .or_else(|| delta.get("reasoning"))
            .and_then(Value::as_str)
            && !r.is_empty()
        {
            self.reasoning.push_str(r);
            let _ = events.send(AgentEvent::ReasoningDelta(r.to_string()));
        }

        if let Some(details) = delta.get("reasoning_details").and_then(Value::as_array) {
            merge_indexed_details(&mut self.reasoning_details, details);
        }

        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            self.merge_tool_calls(calls);
        }

        Ok(false)
    }

    fn merge_tool_calls(&mut self, incoming: &[Value]) {
        for item in incoming {
            let idx = item
                .get("index")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(self.tool_calls.len());
            while self.tool_calls.len() <= idx {
                self.tool_calls.push(PartialToolCall::default());
            }
            let slot = &mut self.tool_calls[idx];
            if let Some(id) = item.get("id").and_then(Value::as_str)
                && !id.is_empty()
            {
                slot.id = id.to_string();
            }
            if let Some(func) = item.get("function").and_then(Value::as_object) {
                if let Some(name) = func.get("name").and_then(Value::as_str) {
                    slot.name.push_str(name);
                }
                if let Some(args) = func.get("arguments").and_then(Value::as_str) {
                    slot.arguments.push_str(args);
                }
            }
        }
    }
}

/// Merge OpenRouter-style indexed `reasoning_details` stream fragments.
fn merge_indexed_details(acc: &mut Vec<Value>, incoming: &[Value]) {
    for item in incoming {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let idx = obj.get("index").and_then(Value::as_u64).map(|n| n as usize);
        let ty = obj.get("type").and_then(Value::as_str);

        if let Some(i) = idx
            && i < acc.len()
            && acc[i].get("type").and_then(Value::as_str) == ty
            && let Some(cur) = acc[i].as_object_mut()
        {
            merge_detail_fields(cur, obj);
            continue;
        }
        acc.push(Value::Object(obj.clone()));
    }
}

fn merge_detail_fields(cur: &mut Map<String, Value>, incoming: &Map<String, Value>) {
    for (k, v) in incoming {
        if matches!(k.as_str(), "text" | "summary" | "data" | "signature")
            && let Some(s) = v.as_str()
        {
            let prev = cur.get(k).and_then(Value::as_str).unwrap_or("");
            let mut combined = String::with_capacity(prev.len() + s.len());
            combined.push_str(prev);
            combined.push_str(s);
            cur.insert(k.clone(), Value::String(combined));
        } else if !v.is_null() {
            cur.insert(k.clone(), v.clone());
        }
    }
}
