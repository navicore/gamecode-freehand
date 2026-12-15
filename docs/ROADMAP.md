# Roadmap

## Current State

Phases 1 through 4 are complete (`crates/gamecode-core` + `crates/gamecode` + `crates/gamecode-edit`, binary `gc`): headless & interactive split-pane `ratatui` UI (velocity-accelerated trackpad transcript scrolling + pinned `vim-line` modal input + in-place `/` & `?` search), Markdown `/commands` & `@` file mentions, non-invasive shadow-store `/undo` & `/diff`, optional pre-session `[router]`, folder trust + `AGENTS.md`/`SKILL.md`, executable user hooks, overflow compaction, Unix CLI add-ons (`gc addon`), default-on embedded `rquickjs` `codemode`, pure-Rust MCP bridge (`gc mcp`), native web search/fetch (`gc web`, `tools.web.*`), and native exact-text edit previews (`edit`, `tools.edit`) all passing `just ci` (57 offline tests). Optional future work: ACP v1 editor bridge.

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

## Phase 3b — Rust MCP Bridge — *Done*

- [x] Pure-Rust MCP client (`gc mcp list|tools|call|stop`, stdio + Streamable HTTP JSON-RPC 2.0 + lazy Unix-socket daemon for stateful stdio servers, `${ENV_VAR}` expansion, `-32601` server-request decline), configured strictly in user `config.toml`.
- [x] Auto-mounted configured MCP servers as `codemode` namespaces (`await api("<server>")` + `await tools.<server>.<tool>(args)`) with 1-line `<mcp_servers>` discovery and zero turn-0 schema bloat.

## Phase 4 — Split-Pane `ratatui` UI, `vim-line` Input & Ergonomics — *Done*

- [x] Pi-style split-pane `ratatui` layout: scrollable message history pane on top (auto-follow + velocity-accelerated two-finger trackpad / wheel & `PgUp`/`PgDn` scrolling without disturbing half-entered input) above a stationary bottom input + HUD footer.
- [x] `vim-line` modal input editor (`[INSERT]` / `[NORMAL]` / `[VISUAL]`, history store, `Shift+Enter` newline with Kitty CSI-u probe + tmux `modifyOtherKeys` `\x1b[>4;2m` fallback, `/` & `@` pickers).
- [x] In-place `/` & `?` transcript search (`Ctrl-F` or Normal-mode `/`, `?`, `n`/`N`, `Ctrl-L` clear) plus `/open` `$PAGER` jump.
- [x] Esc interrupt, queued follow-up messages while streaming, and Markdown `/commands` (`~/.config/gamecode/commands/`, `config.command_dirs`, trust-gated repo `.gamecode/commands/`) + `/<skill>` invocation.
- [x] Per-turn shadow-store `/undo` & `/diff` snapshots under `~/.local/share/gamecode/snapshots/` (non-invasive to repo `.git`).
- [x] Pre-session local routing option (`[router]` in `config.toml` selecting candidate profile before locking the session).

## Future / Optional

- ACP v1 subcommand (`gc acp`) for editor integration if desired later.
- Native `write` tool with Pi-style syntax-highlighted 10-line content preview if needed.
- Additional web providers (`news`, GDELT, HN) and persistent provider pacing/budgets if needed.
- Environment/credential hardening beyond the current `SERPER_API_KEY`-only-at-call-time behavior.
