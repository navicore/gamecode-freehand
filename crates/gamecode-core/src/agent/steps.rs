use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::agent::Agent;
use crate::bash::{self, BashArgs};
use crate::codemode::bridge::CodemodeHost;
use crate::codemode::{self, SessionStore};
use crate::edit;
use crate::error::{ApiError, CoreError};
use crate::events::{AgentEvent, StopReason, TurnOutcome};
use crate::provider::wire::build_request_body;
use crate::provider::{ChatClient, ChatRequest, ChatResponse};
use crate::transcript::{EditCheck, Message, ToolCall};

const MAX_RETRIES: u32 = 4;

impl<C: ChatClient + 'static> Agent<C> {
    pub(super) async fn check_stop_caps(
        &mut self,
        turns_executed: u32,
        cancel: &CancellationToken,
    ) -> Result<Option<TurnOutcome>, CoreError> {
        if cancel.is_cancelled() {
            return Ok(Some(
                self.finish(StopReason::Cancelled, "cancelled".into(), turns_executed)
                    .await?,
            ));
        }
        if let Some(max_t) = self.config.max_turns
            && turns_executed >= max_t
        {
            return Ok(Some(
                self.finish(
                    StopReason::StoppedMaxTurns,
                    format!("max_turns={max_t} reached"),
                    turns_executed,
                )
                .await?,
            ));
        }
        if let Some(max_c) = self.config.max_cost_usd
            && self.session.meta.cost_usd >= max_c
        {
            return Ok(Some(
                self.finish(
                    StopReason::StoppedMaxCost,
                    format!("max_cost_usd={max_c:.2} reached"),
                    turns_executed,
                )
                .await?,
            ));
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
            include_tools: true,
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

    pub(super) async fn handle_api_error(
        &mut self,
        err: ApiError,
        turns_executed: u32,
    ) -> Result<Option<TurnOutcome>, CoreError> {
        if err.is_cancelled() {
            return Ok(Some(
                self.finish(StopReason::Cancelled, "cancelled".into(), turns_executed)
                    .await?,
            ));
        }
        if err.is_context_overflow() {
            return Ok(Some(
                self.finish(
                    StopReason::ContextFull,
                    format!("context window exceeded: {}", clip(&err.body, 500)),
                    turns_executed,
                )
                .await?,
            ));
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
        Ok(Some(
            self.finish(StopReason::Error, err.to_string(), turns_executed)
                .await?,
        ))
    }

    pub(super) async fn run_tool_calls(
        &mut self,
        calls: &[ToolCall],
        turns_executed: u32,
        cancel: CancellationToken,
    ) -> Result<Option<TurnOutcome>, CoreError> {
        for (idx, call) in calls.iter().enumerate() {
            if cancel.is_cancelled() {
                return Ok(Some(
                    self.finish(StopReason::Cancelled, "cancelled".into(), turns_executed)
                        .await?,
                ));
            }
            let output = match self.dispatch_tool(call, idx + 1, cancel.clone()).await {
                Ok(out) => out,
                Err(CoreError::Cancelled) => {
                    return Ok(Some(
                        self.finish(StopReason::Cancelled, "cancelled".into(), turns_executed)
                            .await?,
                    ));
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
        match call.function.name.as_str() {
            "bash" => self.dispatch_bash(call, call_idx, cancel).await,
            "codemode" => self.dispatch_codemode(call, call_idx, cancel).await,
            "edit" => self.dispatch_edit(call, call_idx, cancel).await,
            other => Ok(format!("unknown tool '{other}'")),
        }
    }

    async fn dispatch_bash(
        &mut self,
        call: &ToolCall,
        call_idx: usize,
        cancel: CancellationToken,
    ) -> Result<String, CoreError> {
        let args: BashArgs =
            match bash::parse_args(&call.function.arguments, self.config.bash_timeout_s) {
                Ok(a) => a,
                Err(msg) => return Ok(msg),
            };
        if let Some(reason) = self
            .fire_hook("pre_bash", json!({ "command": args.command }), true)
            .await
        {
            self.journal(
                "hook_blocked",
                json!({ "command": args.command, "reason": reason }),
            )?;
            let _ = self.events.send(AgentEvent::HookBlocked {
                command: args.command.clone(),
                reason: reason.clone(),
            });
            return Ok(format!("bash: blocked by hook: {reason}"));
        }
        let output_path = self.session.output_path(self.session.meta.turn, call_idx);
        let _ = self.events.send(AgentEvent::ToolStart {
            call_id: call.id.clone(),
            tool: "bash".to_string(),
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
        let _ = self
            .fire_hook(
                "post_bash",
                json!({
                    "command": args.command,
                    "exit_code": res.exit_code,
                    "timed_out": res.timed_out,
                    "duration_s": (res.duration_s * 1000.0).round() / 1000.0,
                }),
                false,
            )
            .await;
        let _ = self.events.send(AgentEvent::ToolEnd {
            call_id: call.id.clone(),
            tool: "bash".to_string(),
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

    async fn dispatch_codemode(
        &mut self,
        call: &ToolCall,
        call_idx: usize,
        cancel: CancellationToken,
    ) -> Result<String, CoreError> {
        let args =
            match codemode::parse_args(&call.function.arguments, self.config.codemode.timeout_ms) {
                Ok(a) => a,
                Err(msg) => return Ok(msg),
            };
        let output_path = self.session.output_path(self.session.meta.turn, call_idx);
        let _ = self.events.send(AgentEvent::ToolStart {
            call_id: call.id.clone(),
            tool: "codemode".to_string(),
            description: args.description.clone(),
            command: args.code.clone(),
            output_path: output_path.clone(),
        });
        self.journal(
            "tool_call",
            json!({
                "tool": "codemode",
                "description": args.description,
                "timeout_ms": args.timeout_ms,
                "code_chars": args.code.chars().count(),
            }),
        )?;

        let host = CodemodeHost {
            config: self.config.clone(),
            session_id: self.session.meta.session_id.clone(),
            session_root: self.session.root.clone(),
            workdir: self.session.meta.workdir.clone(),
            turn: self.session.meta.turn,
            registry: self.addons.clone(),
            mcp: self.mcp.clone(),
            web: self.web.clone(),
            store: SessionStore::new(self.session.root.join(".state").join("store")),
            client: self.client.clone(),
            sub_call_seq: Arc::new(AtomicUsize::new(0)),
        };

        let res = codemode::run_codemode(
            &args,
            host,
            &output_path,
            self.config.tool_output_max_chars,
            cancel,
        )
        .await?;

        let exit_code = if res.ok { 0 } else { 1 };
        let _ = self.events.send(AgentEvent::ToolEnd {
            call_id: call.id.clone(),
            tool: "codemode".to_string(),
            exit_code,
            timed_out: res.timed_out,
            duration_s: res.duration_s,
            output_chars: res.output_chars,
        });
        self.journal(
            "tool_result",
            json!({
                "tool": "codemode",
                "ok": res.ok,
                "timed_out": res.timed_out,
                "duration_s": (res.duration_s * 100.0).round() / 100.0,
                "chars": res.output_chars,
                "output": output_path.display().to_string(),
            }),
        )?;
        Ok(res.output)
    }

    async fn dispatch_edit(
        &mut self,
        call: &ToolCall,
        _call_idx: usize,
        cancel: CancellationToken,
    ) -> Result<String, CoreError> {
        if cancel.is_cancelled() {
            return Err(CoreError::Cancelled);
        }
        let args = match edit::parse_args(&call.function.arguments) {
            Ok(args) => args,
            Err(message) => return Ok(message),
        };
        let output_path = self.session.meta.workdir.join(&args.path);
        let _ = self.events.send(AgentEvent::ToolStart {
            call_id: call.id.clone(),
            tool: "edit".to_string(),
            description: format!("edit {}", args.path),
            command: args.path.clone(),
            output_path,
        });
        self.journal(
            "tool_call",
            json!({ "tool": "edit", "path": args.path, "edits": args.edits.len() }),
        )?;

        let preview = edit::preview(&self.session.meta.workdir, &args);
        let preview_diff = preview.diff.clone();
        let preview_error = preview.error.clone();
        let _ = self.events.send(AgentEvent::EditPreview {
            call_id: call.id.clone(),
            path: args.path.clone(),
            diff: preview_diff.clone(),
            error: preview_error.clone(),
        });

        if let Some(error) = preview_error {
            let _ = self.events.send(AgentEvent::EditResult {
                call_id: call.id.clone(),
                path: args.path.clone(),
                diff: preview_diff,
                error: Some(error.clone()),
            });
            self.journal("tool_error", json!({ "tool": "edit", "error": error }))?;
            return Ok(error);
        }

        match edit::execute(preview) {
            Ok(diff) => {
                let _ = self.events.send(AgentEvent::EditResult {
                    call_id: call.id.clone(),
                    path: args.path.clone(),
                    diff: Some(diff),
                    error: None,
                });
                self.journal(
                    "tool_result",
                    json!({ "tool": "edit", "path": args.path, "ok": true }),
                )?;
                Ok(format!(
                    "Successfully replaced {} block(s) in {}.",
                    args.edits.len(),
                    args.path
                ))
            }
            Err(error) => {
                let _ = self.events.send(AgentEvent::EditResult {
                    call_id: call.id.clone(),
                    path: args.path.clone(),
                    diff: preview_diff,
                    error: Some(error.clone()),
                });
                self.journal("tool_error", json!({ "tool": "edit", "error": error }))?;
                Ok(error)
            }
        }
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

    pub(super) async fn finish(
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
        let _ = self
            .fire_hook(
                "post_turn",
                json!({
                    "reason": reason,
                    "turns": turns_executed,
                    "cost_usd": self.session.meta.cost_usd,
                    "reply_preview": clip(&reply, 500),
                }),
                false,
            )
            .await;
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
