# Phase 1 — Headless Core MVP (`mfh -p` / `mfh -c`)

## Intent

Build the minimal, self-contained Rust foundation of `mfh`: a headless coding-agent loop driven by a ~200-word prompt, one `bash` tool, editable `transcript.json` with automatic rollback, and a per-turn resource meter—proven end-to-end against Moonshot (`kimi 3.1`) and OpenRouter (`deepseek` flash).

## Constraints

- **Single wire protocol:** OpenAI-compatible Chat Completions (`POST /chat/completions` + SSE) only; no multi-protocol abstraction or cross-API transcript conversion.
- **Session profile immutability:** A session locks `(profile, model)` at creation. Passing a conflicting `-m <other>` on `mfh -c` must fail rather than mutate the session.
- **No live API calls in tests:** All automated tests run offline against a scripted fake `ChatClient`.
- **File size discipline:** Keep individual source files focused and under ~200 lines where practical.
- **Build & CI parity:** `justfile` is the single source of truth (`just ci` = `fmt-check`, `lint`, `license-audit`, `test`, `build`); all cargo commands except `fmt`/`clean` use `--locked`; `rust-toolchain.toml` (`1.100.1`) is the sole toolchain pin; `[workspace.lints.cargo] default = "deny"` + `[lints] workspace = true` on every member; Forgejo Actions only (`.forgejo/workflows/ci-linux.yml`, no SARIF/GitHub-only steps, no MSRV since `mfh` is an application).
- **Out of scope:** Folder trust, `AGENTS.md`/`SKILL.md`, user hooks, overflow compaction (Phase 2); CLI add-ons & `codemode` (Phase 3); inline `ratatui` HUD, vim scrollback, `/commands`, `/undo` (Phase 4).

## Approach

- Split into a UI-agnostic `mfh-core` library crate and a thin `mfh` CLI binary so Phase 4's inline `ratatui` HUD consumes the same `AgentEvent` stream without changing core logic.
- Store config at `~/.config/mfh/config.toml` and runtime files under `~/.local/share/mfh/{sessions,traces}/` (overrideable via `MFH_HOME`).
- Keep `mfh -p` Unix-composable: live activity, tool descriptions, retries, and meter lines go to `stderr`; only the final assistant reply goes to `stdout`.
- Require a concise human-facing `description` on every `bash` call alongside `command` (with optional `timeout_s`).
- Support `mfh -c` resuming the most recently updated session matching exact `cwd`, `--session <id-prefix>` for explicit resume, and `mfh sessions` to list sessions.

## Structure

### Module / File Boundaries

```text
Cargo.toml                        # Workspace root (Rust 2024, [workspace.lints.cargo] default = "deny")
Cargo.lock                        # Tracked lockfile enforced via --locked
rust-toolchain.toml               # Sole toolchain pin (channel = "1.100.1", rustfmt/clippy/rust-analyzer)
deny.toml                         # Minimal permissive license allow-list audited by cargo-deny
justfile                          # fmt, fmt-check, lint, license-audit, test, build, install, clean, stats, ci
.forgejo/workflows/ci-linux.yml   # Linux PR/dispatch workflow calling `rustup show` + `just ci`
crates/
  mfh-core/
    Cargo.toml                    # [lints] workspace = true
    src/
      lib.rs                      # Public re-exports + embedded ~200-word prompt template
      error.rs                    # CoreError, ApiError (status, body, retryable classification)
      config.rs                   # TOML Config, Profile, Pricing, ShellEnvPolicy
      events.rs                   # AgentEvent, MeterSnapshot, TurnOutcome, StopReason
      transcript.rs               # Transcript { items }, Message, SHA check, edit/rollback, tool-pair repair
      session.rs                  # SessionDir layout, Meta, flock, journal.jsonl, external CallTrace, resume lookup
      provider/
        mod.rs                    # ChatClient trait (for offline fake tests) + OpenAIChatClient
        sse.rs                    # SSE line parser + delta accumulator (content, tool_calls, reasoning_details, usage)
        wire.rs                   # Request builder (reasoning echo/fill, extra_body merge) + response digest
      bash.rs                     # Process-group exec (setsid/killpg), env filter, output file + middle truncation
      meter.rs                    # Token/cost accounting + `[harness] ...` status line formatter
      agent.rs                    # ReAct loop: caps, transcript sync, retries, bash dispatch, event emission
  mfh/
    Cargo.toml                    # [lints] workspace = true, [[bin]] name = "mfh"
    src/
      main.rs                     # clap CLI (-p, -c, -m, --session, sessions), Ctrl-C -> CancellationToken, headless printer
```

### Public Interfaces

```rust
// crates/mfh-core/src/provider/mod.rs
pub trait ChatClient: Send + Sync {
    fn complete<'a>(
        &'a self,
        req: &'a ChatRequest,
        events: &'a mpsc::UnboundedSender<AgentEvent>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ChatResponse, ApiError>>;
}

// crates/mfh-core/src/agent.rs
pub struct Agent<C: ChatClient> { /* session, profile, transcript, client, events */ }

impl<C: ChatClient> Agent<C> {
    pub fn start(opts: StartOpts, client: C, events: mpsc::UnboundedSender<AgentEvent>) -> Result<Self, CoreError>;
    pub fn resume(opts: ResumeOpts, client: C, events: mpsc::UnboundedSender<AgentEvent>) -> Result<Self, CoreError>;
    pub async fn run_turn(&mut self, user_text: &str, cancel: CancellationToken) -> Result<TurnOutcome, CoreError>;
}
```

### Data Shapes & Invariants

- **Config (`~/.config/mfh/config.toml`):**
  - `Config { default_profile, bash_timeout_s (120), tool_output_max_chars (40_000), stall_timeout_s (90), max_turns, max_cost_usd, shell_env, profiles: BTreeMap<String, Profile> }`
  - `Profile { base_url, api_key_env, model, context_window, echo_reasoning, fill_empty_reasoning, extra_headers, extra_body, pricing }`
  - `Pricing { input_per_m, cached_input_per_m, output_per_m }`
  - `ShellEnvPolicy { inherit (All | Core | None), ignore_default_excludes (true), exclude, include_only, set }`
- **Transcript (`transcript.json`):**
  - `{ "items": [ Message, ... ] }` in native OpenAI Chat Completions shape; system prompt stays in `prompt.md` and is prepended per request.
  - `Message { role, content, tool_calls, tool_call_id, reasoning_content, reasoning_details, #[serde(flatten)] extra: Map<String, Value> }`.
  - **Transitions:**
    1. `Clean`: `transcript.json` and `.state/transcript.last_good.json` match `saved_sha` / `saved_len`.
    2. Pre-call and mid-turn (after tool calls), re-hash `transcript.json`. On change: invalid JSON keeps prior items + appends `[harness]` parse-error note; valid JSON sets `items = edited + current_tail`, sets `edit_pending = true`, logs to journal + external call trace.
    3. On API accept: `edit_pending = false`, copy `transcript.json` → `.state/transcript.last_good.json`.
    4. On HTTP 400/422 while `edit_pending == true`: restore `.state/transcript.last_good.json`, clear `edit_pending`, append `[harness]` revert note, retry.
- **Session (`~/.local/share/mfh/sessions/<id>/`) & External Trace (`~/.local/share/mfh/traces/<id>/`):**
  - Session files: `prompt.md`, `transcript.json`, `meta.json`, `journal.jsonl`, `outputs/tNNN_cK.txt`, `.state/transcript.last_good.json`, `.state/session.lock` (`flock`).
  - `Meta` immutable fields: `session_id`, `profile`, `model`, `workdir`, `created_at`.
  - `Meta` mutable fields: `turn`, `bash_calls`, `input_tokens`, `cached_tokens`, `output_tokens`, `last_context_tokens`, `cost_usd`, `cost_known`, `elapsed_s`, `transcript_sha`, `transcript_edit_pending`, `status`.
- **Tool schema (`bash`):**
  - Required: `command: string`, `description: string`. Optional: `timeout_s: integer` (`1..=86400`).

## Domain Events

`AgentEvent` produced by `mfh-core` and consumed by `mfh` (stderr printer in Phase 1, `ratatui` HUD in Phase 4):

- `TurnStart { turn }` → printed as turn boundary on `stderr`; turn counter incremented in `meta.json`.
- `TextDelta(String)` / `ReasoningDelta(String)` → accumulated into assistant reply; kept off `stdout` until final reply.
- `ToolStart { call_id, description, command, output_path }` → logs description on `stderr`; `journal.jsonl` records call.
- `ToolEnd { call_id, exit_code, timed_out, duration_s, output_chars }` → logs exit status/duration on `stderr`; triggers mid-turn transcript SHA check.
- `TranscriptEdited { when, before, after }` / `TranscriptReverted { reason }` → logged to `stderr`, `journal.jsonl`, and external call trace.
- `Retry { attempt, max_retries, wait_s, reason }` → logged to `stderr` before backoff sleep.
- `Meter(MeterSnapshot)` → appended to transcript as `[harness] turn N | context X / Y tokens | total in A (cached B) out C | $D | T min elapsed` and printed to `stderr`.
- `Finished(TurnOutcome)` → writes final `meta.json` + `journal.jsonl`; CLI prints final reply to `stdout` and exits.

## Checkpoints

1. `just ci` passes cleanly offline (`fmt-check`, `clippy -D warnings`, Cargo default lints denied, `cargo deny check licenses` with zero unmatched allowances, `cargo test --locked --workspace --all-targets`, `cargo build --locked --release`):
   - SSE parser merges streamed `content`, `tool_calls`, `reasoning_content`, OpenRouter indexed `reasoning_details`, and `usage` / `usage.cost`.
   - Wire builder echoes `reasoning_content` and fills `""` on tool-call assistant turns when `fill_empty_reasoning = true`.
   - `bash` kills entire process groups on timeout/cancel, filters env per `ShellEnvPolicy`, logs full output to `outputs/`, and middle-truncates returned text.
   - Transcript edit mid-turn via `bash` is adopted with tail preserved; invalid JSON emits a harness note; 400 after an edit auto-reverts to `transcript.last_good.json` and retries.
   - `mfh -c` resumes the latest exact-`cwd` session and rejects a conflicting `-m <profile>`.
   - `flock` prevents concurrent runs against the same session directory.
2. Live smoke test (manual): `mfh -p "..."` runs against Moonshot (`kimi`) and OpenRouter (`flash`), prints tool activity + meter on `stderr`, and outputs only the final answer on `stdout`; `mfh -c -p "..."` continues cleanly.
