# Architecture

*Status: Phase 1 headless MVP implemented (`crates/mfh-core` + `crates/mfh`). Phases 2–4 remain planned.*

## Context & Scope

`mfh` (*my free hand*) is a solo-maintained, Rust coding-agent harness inspired by MIT-licensed [microsoft/FreeHand](https://github.com/microsoft/FreeHand). It gives frontier models (closed or open-weight) a minimal model-facing surface and pushes extensibility to standard Unix executables outside the core loop.

**Inside the system:**
- The ReAct agent loop, session state, editable transcript, and resource meter
- One OpenAI-compatible Chat Completions SSE client driven by declarative profiles
- Two model-facing tools: `bash` and `codemode`
- CLI add-on discovery/dispatch, user lifecycle hooks, `AGENTS.md`/skill loading, and terminal UI / headless CLI

**Outside the system:**
- Model APIs: Moonshot direct (`kimi 3.1` default), OpenRouter (`deepseek` flash and other frontier models), and optional local OpenAI-compatible servers (`llama.cpp`, Ollama, vLLM)
- Add-on executables (any language, e.g. Rust, shell, Python, MCP bridges, local model routers)
- OS/container isolation — `mfh` has no built-in sandbox or interactive approval prompts; commands run with the invoking user's permissions, and untrusted repos belong in a container/VM

## Solution Strategy

- **Language:** Rust, targeting a lean single-binary core with clean async cancellation and process-group control (`tokio`, `reqwest`, `serde_json`).
- **Frontier-models only:** Keeps the system prompt descriptive (~200 words) with no prescriptive workflows, plan modes, todo tools, or sub-agent tools.
- **One wire protocol, fixed per session:** Every supported endpoint (Moonshot direct, OpenRouter, local servers) speaks OpenAI Chat Completions (`/chat/completions` + SSE). A session commits to one `(profile, model)` pair at start and never switches mid-session—eliminating cross-API transcript converters and reasoning-block migrations.
- **Model-managed context:** `transcript.json` is written after every turn in the session's native Chat Completions shape. If modified (by the model via `bash` or by the user), the harness adopts the edit and rolls back to `transcript.last_good.json` if the API rejects it. A last-resort overflow compaction fallback prevents hard context-window crashes.
- **Unix CLI-only add-ons + `codemode`:** All extensions are standalone executables speaking a tiny JSON-over-stdio contract. They work directly from a shell or `bash`, and `codemode` auto-exposes them as `await tools.<name>(args)` for parallel fan-out, in-turn filtering, and sidecar/local model routing without bloating turn-0 context.
- **External hooks, no embedded plugin runtime:** Policy enforcement, logging, and notifications use user-configured executables over JSON stdin/stdout rather than an in-process extension SDK.

## Building Blocks

Workspace crates (`mfh-core` library decoupled from `mfh` binary via `AgentEvent` streams):

- **`mfh_core::config`** *(implemented)* — Resolves XDG paths (`~/.config/mfh/config.toml`, `~/.local/share/mfh/{sessions,traces}`, overrideable via `MFH_HOME`) and loads declarative profiles (`base_url`, `api_key_env`, `model`, `context_window`, `extra_headers`, `extra_body`, `echo_reasoning`, `fill_empty_reasoning`, `pricing`, `shell_env`).
- **`mfh_core::provider`** *(implemented)* — `ChatClient` trait + `OpenAIChatClient` HTTP/SSE client (`provider/mod.rs`, `provider/sse.rs`, `provider/wire.rs`) with stall timeout and `CancellationToken`. Preserves `reasoning_content` (filling `""` on tool-call turns when configured), merges/round-trips OpenRouter's indexed `delta.reasoning_details`, and reads OpenRouter `usage.cost` when present.
- **`mfh_core::session` & `mfh_core::transcript`** *(implemented)* — Owns the session directory (`prompt.md`, `transcript.json`, `meta.json`, `outputs/`, `journal.jsonl`, `.state/transcript.last_good.json`, `.state/session.lock` via `flock`) and external call traces (`traces/<id>/`).
  - *Invariants:* `profile` + `model` are immutable once created; `transcript.last_good.json` only advances after an accepted API response; SHA-256 check runs before every model call and mid-turn (preserving current-turn tail items); full call traces live *outside* the session directory so the model does not re-read pruned context.
- **`mfh_core::agent` & `mfh_core::meter`** *(implemented)* — The ReAct loop (`agent/mod.rs`, `agent/steps.rs`): checks turn/cost caps, reloads edited transcripts, retries transient API errors, auto-reverts rejected edits to `last_good`, repairs unpaired tool calls, dispatches `bash`, and appends the per-turn meter (`[harness] turn N | context X / Y tokens | total in A (cached B) out C | $D | T min elapsed`).
- **`mfh_core::bash`** *(implemented)* — Single shell tool (`command`, required human-facing `description`, optional `timeout_s`). Runs in its own process group (`setsid`/`killpg`), writes full output to `outputs/tNNN_cK.txt`, returns UTF-8-safe middle-truncated text + full path, and filters env vars via `ShellEnvPolicy`.
- **`mfh` binary (`crates/mfh/src/main.rs`)** *(Phase 1 headless implemented; Phase 4 HUD planned)* — Currently supports `mfh -p <prompt>`, `mfh -c` (exact-`cwd` resume), `--session <prefix>`, `-m <profile>`, and `mfh sessions`, streaming activity/meter to `stderr` and only the final reply to `stdout`. Phase 4 adds the hybrid inline `ratatui` bottom HUD + vim-style `/` & `?` scrollback search view.
- **`mfh_core::context`, `hooks`, `addons`, `codemode`, `snapshots`** *(planned, Phases 2–4)* — Folder trust gating `AGENTS.md`/`SKILL.md`, external JSON-over-stdio hooks (`pre_bash` blocking), CLI add-on contract (`--describe` + JSON stdin/stdout) + JS `codemode`, overflow compaction fallback, and non-invasive shadow-store `/undo`.

## Crosscutting Concepts

- **Concurrency & cancellation:** `tokio` runtime with a shared `CancellationToken` wired into both the SSE stream (immediate abort on Esc/Ctrl-C) and child process groups (`SIGKILL` to `-pgid`).
- **Trust & security boundaries:** Hooks, profiles, and add-on directories come exclusively from user config—never from a repository. Repository `AGENTS.md`, `SKILL.md`, and project `/commands` require prior folder trust.
- **Error handling:** Tool failures, blocked `pre_bash` hooks, and malformed transcript edits are surfaced back to the model as tool outputs or `[harness]` notes rather than crashing the session. Network/5xx errors retry with bounded backoff; 400/422 after a transcript edit triggers automatic rollback to `last_good`.
- **Observability:** Append-only `journal.jsonl` inside the session dir for replay/UI, and separate external call traces for raw HTTP request/response debugging.
- **Local / sidecar routing:** Out-of-band model calls (e.g. a local classifier or OpenRouter DeepSeek Flash) are invoked as CLI add-ons or pre-session profile selectors, keeping the main session's transcript and provider state untouched.
- **Build & CI (`just` + Forgejo Actions):** `justfile` is the single source of truth for local dev and CI (`.forgejo/workflows/ci-linux.yml` on `git.navicore.tech`, Linux PRs to `main` + `workflow_dispatch`). `just ci` chains `fmt-check`, `lint` (`cargo clippy --locked --workspace --all-targets -- -D warnings`), `license-audit` (`cargo deny check licenses` against minimal `deny.toml`), `test` (`cargo test --locked --workspace --all-targets`), and `build` (`cargo build --locked --release`). Cargo's own default lints (including `unused_dependencies`) are denied via `[workspace.lints.cargo] default = "deny"` in the root manifest and `[lints] workspace = true` in every member. `rust-toolchain.toml` is the sole development toolchain pin (consumed via `rustup show` in CI, never duplicated in YAML); `just install`, `just clean`, and `just stats` provide standard dev ergonomics.

## Open Decisions

One implementation choice remains open before Phase 3:
1. **`codemode` JS host:** Embedded QuickJS-ng (`rquickjs`, single zero-dependency binary) vs. external `bun`/`node` NDJSON subprocess (pure-Rust build, faster compiles).
