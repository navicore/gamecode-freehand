# Architecture

*Status: Pre-implementation design baseline (no source code yet).*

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

Planned module boundaries (library core decoupled from terminal UI via typed `Event` streams):

- **`core::config` & `core::profiles`** — Loads user config (`~/.config/mfh/config.toml`). Each profile declaratively configures `base_url`, `api_key_env`, `model`, `context_window`, `extra_headers`, `extra_body` (e.g. Moonshot `reasoning_effort` vs OpenRouter `reasoning.effort`), `echo_reasoning`, `fill_empty_reasoning`, and optional `pricing`.
- **`core::provider`** — Single `OpenAIChat` HTTP/SSE client with stall timeout and cancellation token. Preserves `reasoning_content` (filling `""` on tool-call assistant turns when configured for Moonshot/DeepSeek) and merges/round-trips OpenRouter's indexed `delta.reasoning_details`. Reads OpenRouter `usage.cost` when present, falling back to profile pricing.
- **`core::session` & `core::transcript`** — Owns the session directory (`transcript.json`, `meta.json`, `outputs/`, `journal.jsonl`, `.state/transcript.last_good.json`).
  - *Invariants:* `profile` + `model` are immutable once created; `transcript.last_good.json` only advances after an accepted API response; SHA-256 check runs before every model call and mid-turn (preserving current-turn tail items); full call traces live *outside* the session directory so the model does not re-read pruned context.
- **`core::agent`** — The ReAct loop: checks turn/cost caps, reloads edited transcripts, delivers queued user messages, streams model output, dispatches tool calls, appends the per-turn meter (`[harness] turn N | context X / Y tokens | total in A (cached B) out C | $D | T min elapsed`), and falls back to overflow compaction only on context-limit errors.
- **`core::bash`** — Single shell tool (`command`, `timeout_s`, human-facing `description`). Runs in its own process group (`setsid`/`killpg`), writes full output to `outputs/tNNN_cK.txt`, returns middle-truncated text + full path, and filters env vars via `shell_environment_policy`.
- **`core::addons` & `core::codemode`** — Discovers executables in user-configured add-on directories under the CLI contract:
  - `<addon> --describe` → JSON metadata/schema (invoked lazily via `api()` inside `codemode`)
  - `<addon>` → reads one JSON object on `stdin`, writes one JSON value on `stdout`; non-zero exit + `stderr` returns an error
  - `codemode(code)` runs async JS exposing `api()`, `tools.<addon>(args)`, and session-scoped `store(k, v)`/`load(k)`.
- **`core::context`** — Builds the first-message `<context>` block: environment info, user/project `AGENTS.md` hierarchy, and `SKILL.md` index (`name`, `description`, `path`). Repository instructions and skills load *only* for explicitly trusted directories.
- **`core::hooks`** — Runs user-only lifecycle executables (`on_session_start`, `pre_bash`, `post_bash`, `post_turn`) with JSON event payloads on stdin. A non-zero `pre_bash` exit blocks execution and returns its stderr/stdout to the model as the refusal reason.
- **`core::snapshots` (optional phase)** — Shadow git object store outside the repository for per-turn `/undo`, never mutating the project's `.git`.
- **`cli` / `tui` (`mfh` binary)** — Hybrid CLI + HUD interface built with `ratatui` in **inline mode** (no alternate screen during normal sessions). Completed lines/blocks stream upward into the native terminal scrollback buffer (lively scrolling + native copy/tmux scrollback), while `ratatui` renders the pinned bottom HUD (live streaming tail/activity, input editor, model/context/cost meter, `/` & `@` pickers). Pressing `/` or `?` from normal/inspect mode opens an on-demand vim-style scrollback & search view (`j`/`k`, `Ctrl-d`/`Ctrl-u`, `g`/`G`, `/`, `?`, `n`/`N`, `q` to return) over the in-memory rendered transcript without chunked-page jumps. Also supports `-c` resume, `-p` headless mode, `-m <profile>`, and Markdown `/commands`.

## Crosscutting Concepts

- **Concurrency & cancellation:** `tokio` runtime with a shared `CancellationToken` wired into both the SSE stream (immediate abort on Esc/Ctrl-C) and child process groups (`SIGKILL` to `-pgid`).
- **Trust & security boundaries:** Hooks, profiles, and add-on directories come exclusively from user config—never from a repository. Repository `AGENTS.md`, `SKILL.md`, and project `/commands` require prior folder trust.
- **Error handling:** Tool failures, blocked `pre_bash` hooks, and malformed transcript edits are surfaced back to the model as tool outputs or `[harness]` notes rather than crashing the session. Network/5xx errors retry with bounded backoff; 400/422 after a transcript edit triggers automatic rollback to `last_good`.
- **Observability:** Append-only `journal.jsonl` inside the session dir for replay/UI, and separate external call traces for raw HTTP request/response debugging.
- **Local / sidecar routing:** Out-of-band model calls (e.g. a local classifier or OpenRouter DeepSeek Flash) are invoked as CLI add-ons or pre-session profile selectors, keeping the main session's transcript and provider state untouched.
- **Build & CI (`just` + Forgejo Actions):** `justfile` is the single source of truth for local dev and CI (`.forgejo/workflows/ci-linux.yml` on `git.navicore.tech`, Linux PRs to `main` + `workflow_dispatch`). `just ci` chains `fmt-check`, `lint` (`cargo clippy --locked --workspace --all-targets -- -D warnings`), `license-audit` (`cargo deny check licenses` against minimal `deny.toml`), `test` (`cargo test --locked --workspace --all-targets`), and `build` (`cargo build --locked --release`). Cargo's own default lints (including `unused_dependencies`) are denied via `[workspace.lints.cargo] default = "deny"` in the root manifest and `[lints] workspace = true` in every member. `rust-toolchain.toml` is the sole development toolchain pin (consumed via `rustup show` in CI, never duplicated in YAML); `just install`, `just clean`, and `just stats` provide standard dev ergonomics.

## Open Decisions

One implementation choice remains open before scaffolding:
1. **`codemode` JS host:** Embedded QuickJS-ng (`rquickjs`, single zero-dependency binary) vs. external `bun`/`node` NDJSON subprocess (pure-Rust build, faster compiles).
