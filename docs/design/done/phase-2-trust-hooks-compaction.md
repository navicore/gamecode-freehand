# Phase 2 — Trust, Context, User Hooks & Overflow Compaction

## Intent

Make `mfh` safe and practical in daily repositories without bloating its model-facing surface:
- Gate repository instructions (`AGENTS.md`/`CLAUDE.md`) and project skills (`SKILL.md`) behind explicit folder trust.
- Support user-only executable lifecycle hooks (`on_session_start`, `pre_bash`, `post_bash`, `post_turn`) over JSON stdin/stdout for deterministic guardrails and notifications.
- Add a last-resort overflow compaction fallback (and optional proactive compaction) so long sessions recover from context-window limits without crashing.

## Constraints

- **User-only security configuration:** `hooks`, `compaction`, `skill_dirs`, and `trust.json` are loaded exclusively from user config/data paths—never from a repository.
- **No git subprocesses for trust/context:** `git_root(cwd)` walks filesystem ancestors for `.git` rather than invoking `git`, so inspecting an untrusted folder executes nothing from `.git/config`.
- **No pipe-EOF hangs in hooks:** Hook stdin/stdout/stderr use anonymous temp files (`tempfile::tempfile()`) so background processes started by a hook do not stall turn execution.
- **Tool-pair safety in compaction:** Compaction cut points must never split an assistant `tool_calls` message from its paired `tool` results, and summary requests must omit tool definitions (`include_tools = false`).
- **Backwards-compatible `config.toml`:** All new `Config` fields default cleanly (`hooks` empty, `compaction.enabled = false`, `skill_dirs` empty).

## Structure

### Module / File Boundaries

```text
crates/mfh-core/src/
  trust.rs         # TrustStore (~/.local/share/mfh/trust.json), git_root(), project_key()
  context.rs       # <context> builder: <environment>, user/project AGENTS.md, SKILL.md discovery
  hooks.rs         # HooksConfig, HookSpec (str | table), temp-file JSON-over-stdio runner + killpg timeout
  compaction.rs    # CompactionConfig, token estimator, valid cut finder, summary request & archive
  config.rs        # Paths.{config_dir, trust_file}; Config.{skill_dirs, hooks, compaction}
  events.rs        # AgentEvent::{HookBlocked, Compacted}
  provider/wire.rs # ChatRequest.include_tools: bool
  agent/{mod,steps}.rs # First-message context injection, hook wiring, overflow/proactive compaction
crates/mfh/src/
  main.rs          # CLI dispatch + HookBlocked/Compacted stderr rendering
  commands.rs      # `mfh sessions`, `mfh trust [add|remove|list]`, `mfh skills`
```

### Data Shapes & Invariants

- **`trust.json`:** `{ "trusted": { "<canonical_project_key>": true } }` stored at `Paths::trust_file`. `project_key(cwd)` is `git_root(cwd)` if present, else canonical `cwd`.
- **Context block (appended once to the session's `prompt.md` / `system_prompt` at session creation so it stays prefix-cached and survives transcript pruning and overflow compaction):**
  - Always includes `<environment>` and (when present) `~/.config/mfh/AGENTS.md` + skills from `~/.config/mfh/skills` and `config.skill_dirs`.
  - Only when `trust.is_trusted(cwd)`: walks `git_root..=cwd` loading `AGENTS.md` (or `CLAUDE.md` if absent in that dir, capped at 40,000 chars/file) and `<base>/{.agents,.mfh}/skills/*/SKILL.md`.
  - Frontmatter `disable-model-invocation: true|yes|1` hides a skill from the model; later dirs override earlier ones by skill `name`.
- **`[hooks]` in `config.toml`:** `on_session_start`, `pre_bash`, `post_bash`, `post_turn` (each accepts string or `{ command, timeout_s }`, default 15s, max 120s).
  - Non-zero exit / timeout / error in `pre_bash` returns `"bash: blocked by hook: <stderr-or-stdout>"` to the model and skips execution. Other hooks are observational.
- **`[compaction]` in `config.toml`:** `{ enabled: false, threshold_tokens: Option<u64>, reserve_tokens: 16384, keep_recent_tokens: 20000 }`.
  - Archives pre-compaction transcript to `.state/compacted_tNNN.json`, replaces `items[..cut]` with a single `<summary>...</summary>` user message, preserves `items[cut..]`, and guards against repeated overflow loops per turn.

## Domain Events

- `AgentEvent::HookBlocked { command, reason }` → logged to `stderr` and `journal.jsonl`; bash command is not executed.
- `AgentEvent::Compacted { messages_before, messages_after, forced }` → logged to `stderr` and `journal.jsonl`; transcript saved as new baseline.

## Checkpoints

1. `just ci` passes offline (`fmt-check`, Clippy `-D warnings`, Cargo default lints denied, `cargo-deny`, full test suite, release build).
2. Offline tests verify:
   - Trust store persistence, ancestor `.git` detection, untrusted repo exclusion vs trusted repo inclusion, `AGENTS.md` > `CLAUDE.md` precedence, skill override & `disable-model-invocation`.
   - `pre_bash` blocking & refusal reason propagation, observational hooks JSON payloads, background-process non-blocking, hook timeout kill.
   - Compaction cut-point tool-pair safety, forced overflow recovery & retry (without tools), archive creation, double-overflow graceful `ContextFull`, and incremental summary update.
