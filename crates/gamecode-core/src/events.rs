use std::path::PathBuf;

use gamecode_edit::DisplayDiff;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeterSnapshot {
    pub turn: u32,
    pub last_context_tokens: u64,
    pub context_window: Option<u64>,
    pub input_tokens: u64,
    pub cached_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,
    pub cost_known: bool,
    pub elapsed_s: f64,
    pub status_line: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    Done,
    StoppedMaxTurns,
    StoppedMaxCost,
    ContextFull,
    Cancelled,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnOutcome {
    pub session_id: String,
    pub reason: StopReason,
    pub reply: String,
    pub turns_executed: u32,
}

#[derive(Debug, Clone)]
pub enum AgentEvent {
    TurnStart {
        turn: u32,
    },
    TextDelta(String),
    ReasoningDelta(String),
    ToolStart {
        call_id: String,
        tool: String,
        description: String,
        command: String,
        output_path: PathBuf,
    },
    ToolEnd {
        call_id: String,
        tool: String,
        exit_code: i32,
        timed_out: bool,
        duration_s: f64,
        output_chars: usize,
    },
    HookBlocked {
        command: String,
        reason: String,
    },
    Compacted {
        messages_before: usize,
        messages_after: usize,
        forced: bool,
    },
    TranscriptEdited {
        when: String,
        before: usize,
        after: usize,
    },
    TranscriptReverted {
        reason: String,
    },
    EditPreview {
        call_id: String,
        path: String,
        diff: Option<DisplayDiff>,
        error: Option<String>,
    },
    EditResult {
        call_id: String,
        path: String,
        diff: Option<DisplayDiff>,
        error: Option<String>,
    },
    Retry {
        attempt: u32,
        max_retries: u32,
        wait_s: f64,
        reason: String,
    },
    Meter(MeterSnapshot),
    Finished(TurnOutcome),
}
