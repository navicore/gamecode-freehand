# Roadmap

## Current State

Phases 1, 2, and 3a are complete (`crates/gamecode-core` + `crates/gamecode`, binary `gc`): headless loop, Kimi Code & OpenRouter verified live, folder trust + `AGENTS.md`/`SKILL.md` context loading, executable user hooks, overflow compaction, Unix CLI add-on protocol (`gc addon`), embedded `rquickjs` `codemode` (always-on, concurrent `Promise.allSettled`, `api()`, `store`/`load`, `tools.bash`, `tools.ask`), and `gc ask` all passing `just ci` (24 offline tests). Next up: Phase 3b (Rust MCP bridge) or Phase 4 (inline `ratatui` HUD).

## Phase 1 — Headless Core MVP (`-p` mode) — *Done*

- [x] Cargo workspace (`gamecode-core` library + `gamecode` binary `gc`) with `rust-toolchain.toml`, `[workspace.lints.cargo] default = "deny"`, `deny.toml`, `justfile`, `.forgejo/workflows/ci-linux.yml`, and TOML profile config (`profiles.kimi`, `profiles.flash`).
- [x] `OpenAIChatClient` SSE client with stall timeout, cancellation, `reasoning_content` echo/fill, OpenRouter `reasoning_details` merging, and `usage.cost` / pricing accounting.
- [x] `bash` tool with process-group isolation (`killpg`), model-set `timeout_s`, required `description`, output file logging, middle truncation, and `ShellEnvPolicy`.
- [x] Editable `transcript.json` with SHA-256 detection, `transcript.last_good.json` rollback, unpaired tool-call repair, external call trace, and per-turn resource meter line.
- [x] Headless execution (`gc -p "..." -m <profile>`), exact-`cwd` resume (`gc -c`, `--session <prefix>`), and `gc sessions`.
- [x] Manual live smoke tests against Kimi Code (`k3.1-pro`) and OpenRouter (`deepseek/deepseek-v4.1-flash`).

## Phase 2 — Trust, Context & User Hooks — *Done*

- [x] Folder trust store (`trust.json`, `gc trust [add|remove|list]`) gating project `AGENTS.md`/`CLAUDE.md` hierarchy and Agent Skills (`SKILL.md`, `gc skills`) discovery without running git subprocesses.
- [x] Executable user hooks (`on_session_start`, `pre_bash`, `post_bash`, `post_turn`) over JSON stdin/stdout via anonymous temp files + `killpg` timeout, with blocking `pre_bash` refusals.
- [x] Last-resort overflow compaction fallback (and opt-in proactive compaction) with tool-pair-safe cut points, `.state/compacted_tNNN.json` archive, and tool-free summary calls.

## Phase 3a — Unix CLI Add-Ons, Embedded `rquickjs` `codemode` & Sidecar `ask` — *Done*

- [x] CLI add-on discovery (`~/.config/gamecode/addons/` + `config.addon_dirs`, `--describe` + JSON stdin/stdout for single-tool and namespace forms) and `gc addon list|describe|call`.
- [x] Default-on embedded `rquickjs` `codemode(code, description, timeout_ms?)` tool exposing `api()`, concurrent `tools.bash`, `tools.ask`, `tools.<addon>` / `tools.<ns>.<fn>`, `console.log()`, and session `store`/`load` with memory, stack, and interrupt-handler timeout/cancel limits.
- [x] One-shot sidecar model query (`gc ask -m <profile>` and `tools.ask` in `codemode`) reusing `config.toml` profiles without mutating the main session.

## Phase 3b — Rust MCP Bridge

- Pure-Rust MCP client (`gc mcp`, stdio + HTTP JSON-RPC 2.0 + lazy Unix-socket daemon for stateful servers), configured strictly in user `config.toml`.
- Auto-mount configured MCP servers as `codemode` namespaces (`await api("<server>")` + `await tools.<server>.<tool>(args)`) with zero turn-0 schema bloat.

## Phase 4 — Hybrid Inline `ratatui` HUD & Ergonomics

- Inline `ratatui` bottom HUD (activity/live tail, multi-line input, model/context/cost meter, `/` & `@` pickers) with completed Markdown/tool lines streaming upward into native terminal scrollback.
- On-demand vim-style scrollback & search view (`/`, `?`, `n`/`N`, `j`/`k`, `Ctrl-d`/`Ctrl-u`, `g`/`G`, `q` to return) over the rendered session transcript, plus `$PAGER` / `$EDITOR` jump for full tool output logs.
- Esc interrupt, queued follow-up messages, and Markdown `/commands`.
- Per-turn shadow-store `/undo` snapshots (non-invasive to repo `.git`).
- Pre-session local routing option (pick `kimi` vs. `flash` profile before locking the session).
- Optional ACP v1 subcommand for editor integration if desired later.
