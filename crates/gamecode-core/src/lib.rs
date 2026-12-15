pub mod addons;
pub mod agent;
pub mod ask;
pub mod bash;
pub mod codemode;
pub mod commands;
pub mod compaction;
pub mod config;
pub mod context;
pub mod edit;
pub mod error;
pub mod events;
pub mod hooks;
pub mod mcp;
pub mod meter;
pub mod provider;
pub mod router;
pub mod session;
pub mod snapshots;
pub mod transcript;
pub mod trust;
pub mod web;

pub use addons::{AddonDescriptor, AddonEntry, AddonRegistry, ToolSpec};
pub use agent::{Agent, ResumeOpts, StartOpts};
pub use ask::{AskRequest, AskResponse};
pub use codemode::{CodemodeConfig, SessionStore};
pub use commands::UserCommand;
pub use compaction::CompactionConfig;
pub use config::{Config, InheritMode, Paths, Pricing, Profile, ShellEnvPolicy};
pub use context::SkillInfo;
pub use error::{ApiError, ApiErrorKind, CoreError};
pub use events::{AgentEvent, MeterSnapshot, StopReason, TurnOutcome};
pub use hooks::{HookEntry, HookSpec, HooksConfig};
pub use mcp::{McpClient, McpRegistry, McpServerSpec};
pub use provider::{ChatClient, ChatRequest, ChatResponse, OpenAIChatClient, Usage};
pub use router::RouterConfig;
pub use session::{Meta, SessionDir, SessionSummary};
pub use snapshots::{SnapshotEntry, Snapshots};
pub use transcript::{Message, ToolCall, ToolCallFunction, Transcript};
pub use trust::TrustStore;
pub use web::{
    FetchOptions, FetchResponse, SearchOptions, SearchResponse, SearchResult, WebClient,
};

/// Descriptive runtime system prompt inspired by Microsoft FreeHand.
/// `{transcript_path}` is substituted with the session's `transcript.json` path.
pub const DEFAULT_PROMPT: &str = "\
You are a coding agent. You run inside a minimal framework: one loop that sends this conversation \
to you, executes the tools you call, and appends their results. Nothing else is decided for you. \
How you approach the task, how you use your context, and so on are all yours to manage. We do not \
restrict how you complete the task; your goal is to complete it as efficiently and accurately as \
possible, giving it your best effort.

Tools: bash, edit, codemode. Use edit for targeted file replacements when you want an exact-match diff preview. \
Use codemode to batch concurrent calls, filter large outputs before they enter context, persist scratch state with store/load, or call installed CLI add-ons and sidecar model profiles (call `await api()` inside codemode to inspect available tools).

Your editable context is stored in {transcript_path}. The framework writes it after every turn. \
You can edit it to remove, shorten or reorganize anything; if the file changes, your version is \
what gets sent next. Good context management should reduce overhead and remove irrelevant \
information from the context so you can stay more focused and do better work.

After each turn the framework appends one line with the turn number, the current context size, \
tokens and cost so far, and elapsed time. When the task is done, reply without calling a tool: \
that reply ends the task, so say what was produced and where.
";
