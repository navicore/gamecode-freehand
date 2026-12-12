use std::time::Duration;

use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::agent::Agent;
use crate::bash::{self, BashArgs};
use crate::error::{ApiError, CoreError};
use crate::events::{AgentEvent, StopReason, TurnOutcome};
use crate::provider::wire::build_request_body;
use crate::provider::{ChatClient, ChatRequest, ChatResponse};
use crate::transcript::{EditCheck, Message, ToolCall};

const MAX_RETRIES: u32 = 4;

impl<C: ChatClient> Agent<C> {
    pub(super) fn check_stop_caps(
        &mut self,
        turns_executed: u32,
        cancel: &CancellationToken,
    ) -> Result<Option<TurnOutcome>, CoreError> {
        if cancel.is_cancelled() {
            return Ok(Some(self.finish(
                StopReason::Cancelled,
                "cancelled".into(),
                turns_executed,
            )?));
        }
        if let Some(max_t) = self.config.max_turns
            && turns_executed >= max_t
        {
            return Ok(Some(self.finish(
                StopReason::StoppedMaxTurns,
                format!("max_turns={max_t} reached"),
                turns_executed,
            )?));
        }
        if let Some(max_c) = self.config.max_cost_usd
            && self.session.meta.cost_usd >= max_c
        {
            return Ok(Some(self.finish(
                StopReason::StoppedMaxCost,
                format!("max_cost_usd={max_c:.2} reached"),
                turns_executed,
            )?));
        }
        Ok(None)
    }

    pub(super) async fn call_model(
        &mut self,
        cancel: CancellationToken,
    ) -> Result<ChatResponse, ApiError> {
        let req = ChatRequest {
            system_prompt: self.system_prompt.clone(),
            messages: self.transcript.items.clone(),
            profile: self.profile.clone(),
        };
        let seq = self.session.next_trace_seq();
        let _ = self
            .session
            .write_trace(&format!("req_{seq:03}.json"), &build_request_body(&req));

        let mut attempt = 0u32;
        loop {
            match self
                .client
                .complete(&req, &self.events, cancel.clone())
                .await
            {
                Ok(resp) => {
                    let _ = self.session.write_trace(
                        &format!("resp_{seq:03}.json"),
                        &json!({
                            "assistant": resp.assistant,
                            "usage": resp.usage,
                            "finish_reason": resp.finish_reason,
                        }),
                    );
                    return Ok(resp);
                }
                Err(err) => {
                    let _ = self.session.write_trace(
                        &format!("err_{seq:03}_a{attempt}.json"),
                        &json!({ "status": err.status, "kind": format!("{:?}", err.kind), "body": err.body }),
                    );
                    if !err.is_retryable() || attempt >= MAX_RETRIES || cancel.is_cancelled() {
                        return Err(err);
                    }
                    attempt += 1;
                    let wait_s = err
                        .retry_after_s
                        .unwrap_or_else(|| (1u64 << (attempt - 1)).min(16) as f64);
                    let _ = self.events.send(AgentEvent::Retry {
                        attempt,
                        max_retries: MAX_RETRIES,
                        wait_s,
                        reason: err.to_string(),
                    });
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_secs_f64(wait_s)) => {}
                        _ = cancel.cancelled() => return Err(ApiError::cancelled()),
                    }
                }
            }
        }
    }

    pub(super) fn handle_api_error(
        &mut self,
        err: ApiError,
        turns_executed: u32,
    ) -> Result<Option<TurnOutcome>, CoreError> {
        if err.is_cancelled() {
            return Ok(Some(self.finish(
                StopReason::Cancelled,
                "cancelled".into(),
                turns_executed,
            )?));
        }
        if err.is_context_overflow() {
            return Ok(Some(self.finish(
                StopReason::ContextFull,
                format!("context window exceeded: {}", clip(&err.body, 500)),
                turns_executed,
            )?));
        }
        if self.transcript.edit_pending
            && err.rejects_transcript_edit()
            && self.transcript.revert_to_last_good()?
        {
            let reason = format!("HTTP {}: {}", err.status, clip(&err.body, 500));
            self.transcript.items.push(Message::user(format!(
                "[harness] the API rejected your edited transcript ({reason}); \
                 the last accepted transcript was restored."
            )));
            self.transcript.save(true)?;
            self.sync_meta()?;
            self.journal("transcript_revert", json!({ "reason": reason }))?;
            let _ = self.events.send(AgentEvent::TranscriptReverted { reason });
            return Ok(None);
        }
        if err.is_unpaired_tool_call() && self.transcript.repair_unpaired_tool_calls() > 0 {
            self.transcript.save(false)?;
            self.sync_meta()?;
            return Ok(None);
        }
        Ok(Some(self.finish(
            StopReason::Error,
            err.to_string(),
            turns_executed,
        )?))
    }

    pub(super) async fn run_tool_calls(
        &mut self,
        calls: &[ToolCall],
        turns_executed: u32,
        cancel: CancellationToken,
    ) -> Result<Option<TurnOutcome>, CoreError> {
        for (idx, call) in calls.iter().enumerate() {
            if cancel.is_cancelled() {
                return Ok(Some(self.finish(
                    StopReason::Cancelled,
                    "cancelled".into(),
                    turns_executed,
                )?));
            }
            let output = match self.dispatch_tool(call, idx + 1, cancel.clone()).await {
                Ok(out) => out,
                Err(CoreError::Cancelled) => {
                    return Ok(Some(self.finish(
                        StopReason::Cancelled,
                        "cancelled".into(),
                        turns_executed,
                    )?));
                }
                Err(e) => return Err(e),
            };
            self.transcript
                .items
                .push(Message::tool_result(&call.id, output));
        }
        Ok(None)
    }

    async fn dispatch_tool(
        &mut self,
        call: &ToolCall,
        call_idx: usize,
        cancel: CancellationToken,
    ) -> Result<String, CoreError> {
        if call.function.name != "bash" {
            return Ok(format!("unknown tool '{}'", call.function.name));
        }
        let args: BashArgs =
            match bash::parse_args(&call.function.arguments, self.config.bash_timeout_s) {
                Ok(a) => a,
                Err(msg) => return Ok(msg),
            };
        let output_path = self.session.output_path(self.session.meta.turn, call_idx);
        let _ = self.events.send(AgentEvent::ToolStart {
            call_id: call.id.clone(),
            description: args.description.clone(),
            command: args.command.clone(),
            output_path: output_path.clone(),
        });
        self.journal(
            "tool_call",
            json!({
                "tool": "bash",
                "description": args.description,
                "command": args.command,
                "timeout_s": args.timeout_s,
            }),
        )?;

        let res = bash::run_bash(
            &args,
            &self.session.meta.workdir,
            &output_path,
            &self.config.shell_env,
            &self.session.root,
            self.config.tool_output_max_chars,
            cancel,
        )
        .await?;

        self.session.meta.bash_calls += 1;
        let _ = self.events.send(AgentEvent::ToolEnd {
            call_id: call.id.clone(),
            exit_code: res.exit_code,
            timed_out: res.timed_out,
            duration_s: res.duration_s,
            output_chars: res.output_chars,
        });
        self.journal(
            "tool_result",
            json!({
                "tool": "bash",
                "exit_code": res.exit_code,
                "timed_out": res.timed_out,
                "duration_s": (res.duration_s * 10.0).round() / 10.0,
                "chars": res.output_chars,
                "output": output_path.display().to_string(),
            }),
        )?;
        Ok(res.output)
    }

    pub(super) fn sync_transcript(&mut self, when: &str) -> Result<(), CoreError> {
        let Some(check) = self.transcript.reload_if_edited(when)? else {
            return Ok(());
        };
        match check {
            EditCheck::ParseError(err) => {
                self.transcript.items.push(Message::user(format!(
                    "[harness] transcript.json was edited but could not be loaded ({err}); \
                     the previous transcript is used."
                )));
            }
            EditCheck::Adopted {
                when,
                old_items,
                new_items,
                before,
                after,
                tail_len,
            } => {
                let seq = self.session.next_trace_seq();
                let _ = self.session.write_trace(
                    &format!("edit_{seq:03}.json"),
                    &json!({ "when": when, "before": old_items, "after": new_items }),
                );
                let tail_note = if tail_len > 0 {
                    format!("; the {tail_len} items of the current turn were appended after them")
                } else {
                    String::new()
                };
                self.transcript.items.push(Message::user(format!(
                    "[harness] loaded your edited transcript.json ({before} -> {after} items{tail_note})."
                )));
                self.journal(
                    "transcript_edit",
                    json!({ "when": when, "before": before, "after": after, "tail": tail_len }),
                )?;
                let _ = self.events.send(AgentEvent::TranscriptEdited {
                    when,
                    before,
                    after,
                });
            }
        }
        Ok(())
    }

    pub(super) fn finish(
        &mut self,
        reason: StopReason,
        reply: String,
        turns_executed: u32,
    ) -> Result<TurnOutcome, CoreError> {
        self.session.meta.status = format!("{reason:?}").to_ascii_lowercase();
        self.sync_meta()?;
        self.journal(
            "finish",
            json!({ "reason": reason, "turns": turns_executed, "reply": clip(&reply, 2000) }),
        )?;
        let outcome = TurnOutcome {
            session_id: self.session.meta.session_id.clone(),
            reason,
            reply,
            turns_executed,
        };
        let _ = self.events.send(AgentEvent::Finished(outcome.clone()));
        Ok(outcome)
    }
}

fn clip(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push('…');
    }
    out
}
