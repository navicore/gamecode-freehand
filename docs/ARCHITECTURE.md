# Architecture

*Status: Phases 1–4 implemented (`crates/gamecode-core` + `crates/gamecode`, binary `gc`).*

## Context & Scope

`gamecode-freehand` (binary `gc`) is a solo-maintained, Rust coding-agent harness inspired by MIT-licensed [microsoft/FreeHand](https://github.com/microsoft/FreeHand). It gives frontier models (closed or open-weight) a minimal model-facing surface and pushes extensibility to standard Unix executables outside the core loop.

**Inside the system:**
- The ReAct agent loop, session state, editable transcript, and resource meter
- One OpenAI-compatible Chat Completions SSE client driven by declarative profiles
- Two model-facing tools: `bash` and `codemode`
- CLI add-on discovery/dispatch, user lifecycle hooks, `AGENTS.md`/skill loading, and terminal UI / headless CLI

**Outside the system:**
- Model APIs: Moonshot direct (`kimi 3.1` default), OpenRouter (`deepseek` flash and other frontier models), and optional local OpenAI-compatible servers (`llama.cpp`, Ollama, vLLM)
- Add-on executables (any language, e.g. Rust, shell, Python, MCP bridges, local model routers)
- OS/container isolation — `gc` has no built-in sandbox or interactive approval prompts; commands run with the invoking user's permissions, and untrusted repos belong in a container/VM

## Solution Strategy

- **Language:** Rust, targeting a lean single-binary core with clean async cancellation and process-group control (`tokio`, `reqwest`, `serde_json`).
- **Frontier-models only:** Keeps the system prompt descriptive (~200 words) with no prescriptive workflows, plan modes, todo tools, or sub-agent tools.
- **One wire protocol, fixed per session:** Every supported endpoint (Moonshot direct, OpenRouter, local servers) speaks OpenAI Chat Completions (`/chat/completions` + SSE). A session commits to one `(profile, model)` pair at start and never switches mid-session—eliminating cross-API transcript converters and reasoning-block migrations.
- **Model-managed context:** `transcript.json` is written after every turn in the session's native Chat Completions shape. If modified (by the model via `bash` or by the user), the harness adopts the edit and rolls back to `transcript.last_good.json` if the API rejects it. A last-resort overflow compaction fallback prevents hard context-window crashes.
- **Unix CLI-only add-ons + `codemode`:** All extensions are standalone executables speaking a tiny JSON-over-stdio contract. They work directly from a shell or `bash`, and `codemode` auto-exposes them as `await tools.<name>(args)` for parallel fan-out, in-turn filtering, and sidecar/local model routing without bloating turn-0 context.
- **External hooks, no embedded plugin runtime:** Policy enforcement, logging, and notifications use user-configured executables over JSON stdin/stdout rather than an in-process extension SDK.

## Building Blocks

Workspace crates (`gamecode-core` library decoupled from `gamecode` binary `gc` via `AgentEvent` streams):

- **`gamecode_core::config`** *(implemented)* — Resolves XDG paths (`~/.config/gamecode/{config.toml,addons/,commands/}`, `~/.local/share/gamecode/{sessions,traces,trust.json,mcp/,snapshots/}`, overrideable via `GAMECODE_HOME`) and loads declarative profiles (`base_url`, `api_key_env`, `model`, `context_window`, `extra_headers`, `extra_body`, `echo_reasoning`, `fill_empty_reasoning`, `pricing`, `shell_env`), `skill_dirs`, `addon_dirs`, `command_dirs`, `[hooks]`, `[compaction]`, `[codemode]`, `[router]`, and `[mcp_servers]`.
- **`gamecode_core::provider`** *(implemented)* — `ChatClient` trait + `OpenAIChatClient` HTTP/SSE client (`provider/mod.rs`, `provider/sse.rs`, `provider/wire.rs`) with stall timeout and `CancellationToken`. Preserves `reasoning_content` (filling `""` on tool-call turns when configured), merges/round-trips OpenRouter's indexed `delta.reasoning_details`, reads OpenRouter `usage.cost` when present, and toggles tool specs (`include_tools`) for tool-free compaction calls.
- **`gamecode_core::session` & `gamecode_core::transcript`** *(implemented)* — Owns the session directory (`prompt.md`, `transcript.json`, `meta.json`, `outputs/`, `journal.jsonl`, `.state/transcript.last_good.json`, `.state/session.lock` via `flock` with explicit `LOCK_UN` on drop) and external call traces (`traces/<id>/`).
  - *Invariants:* `profile` + `model` are immutable once created; `transcript.last_good.json` only advances after an accepted API response; SHA-256 check runs before every model call and mid-turn (preserving current-turn tail items); full call traces live *outside* the session directory so the model does not re-read pruned context.
- **`gamecode_core::trust` & `gamecode_core::context`** *(implemented)* — Persists folder trust keyed by filesystem-walked `git_root(cwd)` (zero git subprocesses) in `trust.json`. Builds `<context>` (`<environment>`, user `~/.config/gamecode/AGENTS.md`, configured `skill_dirs`, plus—only when trusted—repo `AGENTS.md`/`CLAUDE.md` hierarchy and `.agents`/`.gamecode` `SKILL.md` skills) and appends it to `prompt.md` at session creation so it remains prefix-cached and survives transcript pruning and compaction.
- **`gamecode_core::hooks`** *(implemented)* — Runs user-only lifecycle executables (`on_session_start`, `pre_bash`, `post_bash`, `post_turn`) with JSON payloads over anonymous temp files (preventing pipe-EOF hangs from background children) and process-group `killpg` timeouts. Non-zero exit/timeout in `pre_bash` blocks command execution and returns stderr/stdout to the model.
- **`gamecode_core::compaction`** *(implemented)* — Optional proactive compaction (`enabled = false` by default) plus automatic last-resort overflow compaction fallback. Preserves assistant/`tool_calls` pairs, archives pre-compaction history to `.state/compacted_tNNN.json`, and calls the session model without tools to produce a `<summary>` checkpoint.
- **`gamecode_core::agent` & `gamecode_core::meter`** *(implemented)* — The ReAct loop (`agent/{mod,steps,compact}.rs`): checks turn/cost caps, reloads edited transcripts, fires lifecycle hooks, retries transient API errors, auto-reverts rejected edits to `last_good`, repairs unpaired tool calls, recovers from context overflows via compaction, dispatches `bash`, and appends the per-turn meter (`[harness] turn N | context X / Y tokens | total in A (cached B) out C | $D | T min elapsed`).
- **`gamecode_core::bash`** *(implemented)* — Single shell tool (`command`, required human-facing `description`, optional `timeout_s`). Runs in its own process group (`setsid`/`killpg`), writes full output to `outputs/tNNN_cK.txt`, returns UTF-8-safe middle-truncated text + full path, and filters env vars via `ShellEnvPolicy` (injecting `GAMECODE_SESSION`).
- **`gamecode_core::addons`, `codemode`, & `ask`** *(implemented)* — Discovers user executables in `~/.config/gamecode/addons/` + `config.addon_dirs` supporting both single-tool and multi-tool namespace `--describe` + JSON stdin/stdout contracts (`setsid`/`killpg`). Embedded `rquickjs` (`AsyncRuntime`, 64 MB memory cap, 1 MB stack, `set_interrupt_handler` timeout/cancel) runs `codemode` (always registered alongside `bash`) exposing `api()`, `console.log()`, session `store`/`load` under `.state/store/`, and concurrent `Promise.allSettled` dispatch across `tools.bash` (with full hook/env parity), `tools.ask` (one-shot sidecar profile query via `ask::ask_profile`), and CLI add-ons.
- **`gamecode_core::mcp`** *(implemented)* — Pure-Rust MCP bridge (`mcp/{mod,config,transport,client,daemon}.rs`) configured strictly in user `[mcp_servers.*]`, supporting stdio (process-group isolated, declines server requests with `-32601`) and Streamable HTTP (`application/json` + SSE + `Mcp-Session-Id`) with `${ENV_VAR}` expansion. Auto-mounted as lazy `codemode` namespaces (`await api("<server>")`, `await tools.<server>.<tool>(args)`) with 1-line `<mcp_servers>` discovery in `prompt.md`, plus a lazy Unix-socket daemon keeping stateful stdio servers warm across `gc mcp` CLI invocations.
- **`gamecode_core::commands`, `snapshots`, & `router`** *(implemented)* — Discovers Markdown `/commands` (`~/.config/gamecode/commands/`, `config.command_dirs` such as `myspec/commands`, and trust-gated repo `.gamecode/commands/`) with `$ARGUMENTS` expansion; maintains per-turn non-invasive shadow git snapshots under `~/.local/share/gamecode/snapshots/` (zero mutations to repo `.git`, skips >1 MB and build/cache dirs) powering `/undo` and `/diff`; optional pre-session `[router]` selects a candidate profile before locking a new session.
- **`gc` binary (`crates/gamecode/src/{main,commands,mcp_cmd,tui/*}.rs`)** *(implemented)* — Headless mode (`gc -p`, `gc -c`, `gc sessions|trust|skills|addon|ask|mcp`) plus interactive Pi-style split-pane `ratatui` UI (`gc` / `gc -c` without `-p`): top scrollable transcript pane with velocity-accelerated two-finger trackpad / wheel scrolling and auto-follow, pinned above a stationary `vim-line` modal input editor (`[INSERT]`/`[NORMAL]`/`[VISUAL]`, `Shift+Enter` newline via Kitty CSI-u probe + tmux `modifyOtherKeys` fallback, `/` & `@` pickers, queued follow-ups, `Esc` interrupt), in-place `/` & `?` search (`Ctrl-F` or Normal-mode `/` `?` `n` `N`), and context/cost meter footer.

## Crosscutting Concepts

- **Concurrency & cancellation:** `tokio` runtime with a shared `CancellationToken` wired into both the SSE stream (immediate abort on Esc/Ctrl-C) and child process groups (`SIGKILL` to `-pgid`).
- **Trust & security boundaries:** Hooks, profiles, and add-on directories come exclusively from user config—never from a repository. Repository `AGENTS.md`, `SKILL.md`, and project `/commands` require prior folder trust.
- **Error handling:** Tool failures, blocked `pre_bash` hooks, and malformed transcript edits are surfaced back to the model as tool outputs or `[harness]` notes rather than crashing the session. Network/5xx errors retry with bounded backoff; 400/422 after a transcript edit triggers automatic rollback to `last_good`.
- **Observability:** Append-only `journal.jsonl` inside the session dir for replay/UI, and separate external call traces for raw HTTP request/response debugging.
- **Local / sidecar routing:** Out-of-band model calls (e.g. a local classifier or OpenRouter DeepSeek Flash) are invoked as CLI add-ons or pre-session profile selectors, keeping the main session's transcript and provider state untouched.
- **Build & CI (`just` + Forgejo Actions):** `justfile` is the single source of truth for local dev and CI (`.forgejo/workflows/ci-linux.yml` on `git.navicore.tech`, Linux PRs to `main` + `workflow_dispatch`). `just ci` chains `fmt-check`, `lint` (`cargo clippy --locked --workspace --all-targets -- -D warnings`), `license-audit` (`cargo deny check licenses` against minimal `deny.toml`), `test` (`cargo test --locked --workspace --all-targets`), and `build` (`cargo build --locked --release`). Cargo's own default lints (including `unused_dependencies`) are denied via `[workspace.lints.cargo] default = "deny"` in the root manifest and `[lints] workspace = true` in every member. `rust-toolchain.toml` is the sole development toolchain pin (consumed via `rustup show` in CI, never duplicated in YAML); `just install`, `just clean`, and `just stats` provide standard dev ergonomics.

## Open Decisions

None currently open (`codemode` JS host locked to embedded `rquickjs`; interactive UI locked to split-pane `ratatui` scrollable transcript + `vim-line` modal input).
