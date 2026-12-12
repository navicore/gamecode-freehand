# Roadmap

## Current State

Phase 1 headless MVP is complete (`crates/mfh-core` + `crates/mfh`): `just ci` passes offline and live smoke tests succeeded against Kimi Code (`k3.1-pro`, including `mfh -c` resume with prefix caching) and OpenRouter (`deepseek/deepseek-v4.1-flash`, including `usage.cost`). Ready for Phase 2.

## Open Decisions Before Phase 3

- Pick the `codemode` JS host (`rquickjs` embedded vs. external `bun`/`node` subprocess).

## Phase 1 — Headless Core MVP (`-p` mode) — *Done*

- [x] Cargo workspace (`mfh-core` library + `mfh` binary) with `rust-toolchain.toml`, `[workspace.lints.cargo] default = "deny"`, `deny.toml`, `justfile`, `.forgejo/workflows/ci-linux.yml`, and TOML profile config (`profiles.kimi`, `profiles.flash`).
- [x] `OpenAIChatClient` SSE client with stall timeout, cancellation, `reasoning_content` echo/fill, OpenRouter `reasoning_details` merging, and `usage.cost` / pricing accounting.
- [x] `bash` tool with process-group isolation (`killpg`), model-set `timeout_s`, required `description`, output file logging, middle truncation, and `ShellEnvPolicy`.
- [x] Editable `transcript.json` with SHA-256 detection, `transcript.last_good.json` rollback, unpaired tool-call repair, external call trace, and per-turn resource meter line.
- [x] Headless execution (`mfh -p "..." -m <profile>`), exact-`cwd` resume (`mfh -c`, `--session <prefix>`), and `mfh sessions`.
- [x] Manual live smoke tests against Kimi Code (`k3.1-pro`) and OpenRouter (`deepseek/deepseek-v4.1-flash`).

## Phase 2 — Trust, Context & User Hooks

Make the harness safe and ergonomic for daily repositories:

- Folder trust store gating project `AGENTS.md` hierarchy and Agent Skills (`SKILL.md`) discovery.
- Executable user hooks (`on_session_start`, `pre_bash`, `post_bash`, `post_turn`) over JSON stdin/stdout, with blocking `pre_bash` refusals.
- Overflow compaction fallback (last-resort rolling summary when a request hits context limits).

## Phase 3 — Unix CLI Add-Ons & `codemode`

Add the composable extension layer:

- CLI add-on discovery (`--describe` + JSON stdin/stdout contract) and a direct `mfh addon` test/list subcommand.
- `codemode(code)` tool exposing `api()`, parallel `tools.<addon>(args)`, and session `store`/`load`.
- First reference add-ons (e.g. sidecar/local model router or classifier, web fetch/search, optional MCP Unix-socket bridge).

## Phase 4 — Hybrid Inline `ratatui` HUD & Ergonomics

- Inline `ratatui` bottom HUD (activity/live tail, multi-line input, model/context/cost meter, `/` & `@` pickers) with completed Markdown/tool lines streaming upward into native terminal scrollback.
- On-demand vim-style scrollback & search view (`/`, `?`, `n`/`N`, `j`/`k`, `Ctrl-d`/`Ctrl-u`, `g`/`G`, `q` to return) over the rendered session transcript, plus `$PAGER` / `$EDITOR` jump for full tool output logs.
- Esc interrupt, queued follow-up messages, and Markdown `/commands`.
- Per-turn shadow-store `/undo` snapshots (non-invasive to repo `.git`).
- Pre-session local routing option (pick `kimi` vs. `flash` profile before locking the session).
- Optional ACP v1 subcommand for editor integration if desired later.
