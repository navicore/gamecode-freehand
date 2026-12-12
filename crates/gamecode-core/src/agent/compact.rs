use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use crate::agent::Agent;
use crate::compaction;
use crate::error::CoreError;
use crate::events::AgentEvent;
use crate::hooks;
use crate::meter;
use crate::provider::ChatClient;

impl<C: ChatClient + 'static> Agent<C> {
    pub(super) async fn maybe_compact_proactive(
        &mut self,
        cancel: CancellationToken,
    ) -> Result<(), CoreError> {
        if !self.config.compaction.enabled {
            return Ok(());
        }
        let Some(threshold) = self
            .config
            .compaction
            .effective_threshold(self.profile.context_window)
        else {
            return Ok(());
        };
        let current = self.estimated_context_tokens();
        if current < threshold {
            return Ok(());
        }
        let _ = self.compact_context(false, cancel).await?;
        Ok(())
    }

    /// Summarize older transcript items into a single `<summary>` checkpoint while preserving
    /// recent items and assistant/tool-call boundaries. Returns `Ok(true)` if compaction ran.
    pub(super) async fn compact_context(
        &mut self,
        forced: bool,
        cancel: CancellationToken,
    ) -> Result<bool, CoreError> {
        let Some(plan) = compaction::prepare_plan(
            &self.transcript.items,
            self.config.compaction.keep_recent_tokens,
        ) else {
            return Ok(false);
        };

        let req = compaction::build_summary_request(&plan, &self.profile);
        let resp = match self.client.complete(&req, &self.events, cancel).await {
            Ok(r) => r,
            Err(err) if err.is_cancelled() => return Err(CoreError::Cancelled),
            Err(_) => return Ok(false),
        };
        if resp.reply.trim().is_empty() {
            return Ok(false);
        }

        meter::record_usage(&mut self.session.meta, &resp.usage, self.profile.pricing);

        let before = self.transcript.items.len();
        let archive_path = self
            .session
            .root
            .join(".state")
            .join(format!("compacted_t{:03}.json", self.session.meta.turn));
        compaction::archive_transcript(&archive_path, &self.transcript.items)?;

        let summary_msg = compaction::wrap_summary_message(&resp.reply);
        let mut rebuilt = Vec::with_capacity(1 + self.transcript.items.len() - plan.cut_index);
        rebuilt.push(summary_msg);
        rebuilt.extend(self.transcript.items.drain(plan.cut_index..));
        let after = rebuilt.len();
        self.transcript.items = rebuilt;
        self.transcript.edit_pending = false;
        self.transcript.save(true)?;
        self.sync_meta()?;

        self.journal(
            "compaction",
            json!({
                "forced": forced,
                "messages_before": before,
                "messages_after": after,
                "archive": archive_path.display().to_string(),
            }),
        )?;
        let _ = self.events.send(AgentEvent::Compacted {
            messages_before: before,
            messages_after: after,
            forced,
        });
        Ok(true)
    }

    pub(super) fn estimated_context_tokens(&self) -> u64 {
        let est = compaction::estimate_total_tokens(&self.system_prompt, &self.transcript.items);
        self.session.meta.last_context_tokens.max(est)
    }

    pub(super) async fn fire_hook(
        &self,
        event: &str,
        extra: Value,
        blocking: bool,
    ) -> Option<String> {
        let mut payload = Map::new();
        payload.insert(
            "session".into(),
            Value::String(self.session.meta.session_id.clone()),
        );
        payload.insert(
            "cwd".into(),
            Value::String(self.session.meta.workdir.display().to_string()),
        );
        if let Some(obj) = extra.as_object() {
            for (k, v) in obj {
                payload.insert(k.clone(), v.clone());
            }
        }
        hooks::run_event(
            &self.config.hooks,
            event,
            payload,
            &self.session.meta.workdir,
            blocking,
        )
        .await
    }
}
