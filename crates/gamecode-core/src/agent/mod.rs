mod compact;
mod steps;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use serde_json::{Map, Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::DEFAULT_PROMPT;
use crate::addons::AddonRegistry;
use crate::config::{Config, Paths, Profile};
use crate::context;
use crate::error::CoreError;
use crate::events::{AgentEvent, StopReason, TurnOutcome};
use crate::mcp::McpRegistry;
use crate::meter;
use crate::provider::ChatClient;
use crate::session::{self, SessionDir};
use crate::transcript::{Message, Transcript};
use crate::trust::TrustStore;
use crate::web::WebClient;

pub struct StartOpts {
    pub paths: Paths,
    pub config: Config,
    pub profile_name: Option<String>,
    pub workdir: PathBuf,
}

pub struct ResumeOpts {
    pub paths: Paths,
    pub config: Config,
    pub profile_override: Option<String>,
    pub session_prefix: Option<String>,
    pub workdir: PathBuf,
}

pub struct Agent<C: ChatClient + 'static> {
    pub(super) session: SessionDir,
    pub(super) config: Config,
    pub(super) profile: Profile,
    pub(super) system_prompt: String,
    pub(super) transcript: Transcript,
    pub(super) addons: AddonRegistry,
    pub(super) mcp: McpRegistry,
    pub(super) web: WebClient,
    pub(super) client: Arc<C>,
    pub(super) events: mpsc::UnboundedSender<AgentEvent>,
    pub(super) run_started: Instant,
    pub(super) base_elapsed_s: f64,
    pub(super) session_start_fired: bool,
}

impl<C: ChatClient + 'static> Agent<C> {
    pub fn start(
        opts: StartOpts,
        client: C,
        events: mpsc::UnboundedSender<AgentEvent>,
    ) -> Result<Self, CoreError> {
        let (profile_name, profile_ref) = opts.config.profile(opts.profile_name.as_deref())?;
        let profile = profile_ref.clone();
        let trust = TrustStore::load(&opts.paths.trust_file)?;
        let trusted = trust.is_trusted(&opts.workdir);
        let ctx_block =
            context::build_context_block(&opts.paths, &opts.config, &opts.workdir, trusted);
        let prompt_template = format!("{DEFAULT_PROMPT}\n{ctx_block}");
        let addons = AddonRegistry::discover(&opts.paths, &opts.config);
        let mcp = McpRegistry::new(opts.config.mcp_servers.clone());
        let web = WebClient::new().map_err(|e| CoreError::Config(e.to_string()))?;
        let session = SessionDir::create(
            &opts.paths.sessions_dir,
            &opts.paths.traces_dir,
            &profile_name,
            &profile.model,
            &opts.workdir,
            &prompt_template,
        )?;
        let system_prompt = session.read_prompt()?;
        let mut transcript = Transcript::new(session.transcript_path(), session.last_good_path());
        transcript.save(true)?;
        let mut agent = Self {
            session,
            config: opts.config,
            profile,
            system_prompt,
            transcript,
            addons,
            mcp,
            web,
            client: Arc::new(client),
            events,
            run_started: Instant::now(),
            base_elapsed_s: 0.0,
            session_start_fired: false,
        };
        agent.sync_meta()?;
        Ok(agent)
    }

    pub fn resume(
        opts: ResumeOpts,
        client: C,
        events: mpsc::UnboundedSender<AgentEvent>,
    ) -> Result<Self, CoreError> {
        let id = match opts.session_prefix.as_deref() {
            Some(prefix) => session::find_by_prefix(&opts.paths.sessions_dir, prefix)?,
            None => session::find_latest_for_cwd(&opts.paths.sessions_dir, &opts.workdir)?,
        };
        let session = SessionDir::open(&opts.paths.sessions_dir, &opts.paths.traces_dir, &id)?;
        if let Some(requested) = opts.profile_override.as_deref()
            && requested != session.meta.profile
        {
            return Err(CoreError::ProfileMismatch(
                session.meta.session_id.clone(),
                session.meta.profile.clone(),
                session.meta.model.clone(),
                requested.to_string(),
            ));
        }
        let (_, profile_ref) = opts.config.profile(Some(&session.meta.profile))?;
        let mut profile = profile_ref.clone();
        profile.model = session.meta.model.clone();
        let system_prompt = session.read_prompt()?;
        let addons = AddonRegistry::discover(&opts.paths, &opts.config);
        let mcp = McpRegistry::new(opts.config.mcp_servers.clone());
        let web = WebClient::new().map_err(|e| CoreError::Config(e.to_string()))?;
        let transcript = Transcript::load_existing(
            session.transcript_path(),
            session.last_good_path(),
            session.meta.transcript_sha.clone(),
            session.meta.transcript_edit_pending,
        )?;
        let base_elapsed_s = session.meta.elapsed_s;
        Ok(Self {
            session,
            config: opts.config,
            profile,
            system_prompt,
            transcript,
            addons,
            mcp,
            web,
            client: Arc::new(client),
            events,
            run_started: Instant::now(),
            base_elapsed_s,
            session_start_fired: false,
        })
    }

    pub fn session_id(&self) -> &str {
        &self.session.meta.session_id
    }

    pub fn session_root(&self) -> &Path {
        &self.session.root
    }

    pub fn trace_dir(&self) -> &Path {
        &self.session.trace_dir
    }

    pub fn meta(&self) -> &crate::session::Meta {
        &self.session.meta
    }

    pub fn context_window(&self) -> Option<u64> {
        self.profile.context_window
    }

    pub fn transcript_items(&self) -> &[Message] {
        &self.transcript.items
    }

    pub async fn run_turn(
        &mut self,
        user_text: &str,
        cancel: CancellationToken,
    ) -> Result<TurnOutcome, CoreError> {
        if !self.session_start_fired {
            self.session_start_fired = true;
            let _ = self.fire_hook("on_session_start", json!({}), false).await;
        }
        self.sync_transcript("between turns")?;
        if !user_text.trim().is_empty() {
            self.transcript.items.push(Message::user(user_text));
            self.journal("user", json!({ "text": user_text }))?;
        }
        self.transcript.save(true)?;
        self.sync_meta()?;

        let mut turns_executed = 0u32;
        let mut overflow_compacted = false;
        loop {
            if let Some(outcome) = self.check_stop_caps(turns_executed, &cancel).await? {
                return Ok(outcome);
            }
            self.sync_transcript("before call")?;
            if !overflow_compacted {
                match self.maybe_compact_proactive(cancel.clone()).await {
                    Ok(()) => {}
                    Err(CoreError::Cancelled) => {
                        return self
                            .finish(StopReason::Cancelled, "cancelled".into(), turns_executed)
                            .await;
                    }
                    Err(e) => return Err(e),
                }
            }
            self.session.meta.turn += 1;
            turns_executed += 1;
            let _ = self.events.send(AgentEvent::TurnStart {
                turn: self.session.meta.turn,
            });

            let resp = match self.call_model(cancel.clone()).await {
                Ok(r) => r,
                Err(err) => {
                    if err.is_context_overflow() && !overflow_compacted {
                        match self.compact_context(true, cancel.clone()).await {
                            Ok(true) => {
                                overflow_compacted = true;
                                continue;
                            }
                            Ok(false) => {}
                            Err(CoreError::Cancelled) => {
                                return self
                                    .finish(
                                        StopReason::Cancelled,
                                        "cancelled".into(),
                                        turns_executed,
                                    )
                                    .await;
                            }
                            Err(e) => return Err(e),
                        }
                    }
                    if let Some(outcome) = self.handle_api_error(err, turns_executed).await? {
                        return Ok(outcome);
                    }
                    continue;
                }
            };

            self.transcript.edit_pending = false;
            overflow_compacted = false;
            meter::record_usage(&mut self.session.meta, &resp.usage, self.profile.pricing);
            self.transcript.items.push(resp.assistant.clone());
            if !resp.reply.is_empty() {
                self.journal("assistant", json!({ "text": resp.reply }))?;
            }

            if let Some(outcome) = self
                .run_tool_calls(&resp.tool_calls, turns_executed, cancel.clone())
                .await?
            {
                return Ok(outcome);
            }

            self.sync_transcript("mid-turn")?;
            let snap = meter::snapshot(
                &self.session.meta,
                self.profile.context_window,
                self.elapsed_s(),
            );
            self.transcript
                .items
                .push(Message::user(snap.status_line.clone()));
            let _ = self.events.send(AgentEvent::Meter(snap));

            self.transcript.save(true)?;
            self.sync_meta()?;

            if resp.tool_calls.is_empty() && resp.finish_reason.as_deref() != Some("length") {
                return self
                    .finish(StopReason::Done, resp.reply, turns_executed)
                    .await;
            }
        }
    }

    pub(super) fn elapsed_s(&self) -> f64 {
        self.base_elapsed_s + self.run_started.elapsed().as_secs_f64()
    }

    pub(super) fn sync_meta(&mut self) -> Result<(), CoreError> {
        self.session.meta.elapsed_s = (self.elapsed_s() * 10.0).round() / 10.0;
        self.session.meta.transcript_sha = self.transcript.saved_sha.clone();
        self.session.meta.transcript_edit_pending = self.transcript.edit_pending;
        self.session.save_meta()
    }

    pub(super) fn journal(&self, kind: &str, value: Value) -> Result<(), CoreError> {
        let map = value.as_object().cloned().unwrap_or_else(Map::new);
        self.session.append_journal(kind, map)
    }
}
