# Phase 3a — Unix CLI Add-Ons, Embedded `rquickjs` `codemode` & Sidecar `ask`

## Intent

Make `gc` a self-contained **codemode lab** without abandoning Freehand's minimal context floor:
- Keep turn-0 tool surface to exactly two tools: `bash` and `codemode` (both default-on).
- Standardize a Unix CLI-only add-on contract (`--describe` + JSON stdin/stdout, single-tool or multi-tool namespace) usable from the terminal (`gc addon`), `bash`, and `codemode`.
- Embed QuickJS-ng (`rquickjs`) for sandboxed async JS orchestration (`api()`, parallel `Promise.allSettled` over `tools.*`, `store`/`load`, `console.log`) with hard memory, stack, and interrupt-handler timeout caps.
- Add `gc ask` (and `tools.ask` inside `codemode`) for one-shot sidecar calls to any configured `config.toml` profile (e.g. `flash` or a local Ollama model) without mutating the main session.

## Constraints

- **User-only add-ons:** Add-on executables are discovered exclusively in `~/.config/gamecode/addons/` and user `config.addon_dirs`—never from a repository.
- **No ambient host access inside QuickJS:** QuickJS has no `fs`, `fetch`, or `process` globals; all host interaction goes through registered `tools.*`, `api()`, and session-scoped `store`/`load`.
- **Hook & policy parity:** `tools.bash(...)` invoked inside `codemode` runs through the exact same `pre_bash`/`post_bash` hooks, `ShellEnvPolicy`, `workdir`, and `CancellationToken` as top-level `bash`.
- **Hard sandbox bounds:** Memory limit (default 64 MB), stack limit (1 MB), and QuickJS `set_interrupt_handler` (deadline + `CancellationToken`) stop both sync `while (true) {}` loops and hanging subprocesses.
- **Out of scope for Phase 3a:** Rust MCP bridge (`gc mcp`, deferred to Phase 3b right after); inline `ratatui` HUD & `/undo` (Phase 4).

## Structure

### Module / File Boundaries

```text
crates/gamecode-core/src/
  addons/
    mod.rs           # AddonRegistry: discovers user executables, lazy --describe cache, search, dispatch
    protocol.rs      # AddonDescriptor (Single | Namespace), ToolSpec, setsid/killpg JSON stdio runner
  codemode/
    mod.rs           # CodemodeConfig, CodemodeArgs, run_codemode() with rquickjs AsyncRuntime + limits
    bridge.rs        # JS sandbox bootstrap: console.log, api(), tools.* proxies, store()/load()
    store.rs         # Session-scoped JSON key-value store under <session>/.state/store/
  ask.rs             # One-shot sidecar profile call (`ask_profile`) reusing ChatClient (no session created)
  config.rs          # Paths.addons_dir; Config.{addon_dirs, codemode}
  events.rs          # Add `tool: String` to ToolStart / ToolEnd
  provider/wire.rs   # Register `bash` (index 0) and `codemode` (index 1)
  agent/steps.rs     # Dispatch `codemode` alongside `bash`
crates/gamecode/src/
  commands.rs        # `gc addon list|describe|call`, `gc ask -m <profile> <prompt>`
  main.rs            # Wire subcommands + render tool name on stderr
```

### CLI Add-On Contract

- **Discovery:** Executable regular files (non-dotfile, mode `& 0o111 != 0`) in `~/.config/gamecode/addons/` then `config.addon_dirs` (later dirs override earlier ones by name/namespace).
- **Single-tool `--describe`:** `{ "name": "...", "description": "...", "parameters": { ... } }` → invoked with JSON `args` on stdin; stdout JSON (or plain text wrapped as string) returned.
- **Namespace `--describe`:** `{ "namespace": "...", "description": "...", "tools": [ { "name": "...", "description": "...", "parameters": { ... } } ] }` → invoked with `{"tool":"<name>","arguments":<args>}` on stdin.
- **Errors:** Non-zero exit rejects the JS Promise with stderr (or stdout) text.

### `codemode` Tool & Sandbox Surface

- **Tool schema (`codemode`):** Required `code: string` (raw async function body), `description: string`. Optional `timeout_ms: integer` (`100..=300000`, default `60000`).
- **Globals:**
  - `await api()` / `await api("name")` / `await api({ query })` — lazy discovery over built-ins (`bash`, `ask`) + CLI add-ons.
  - `tools.bash({ command, description, timeout_s? })` → `{ exit_code, timed_out, duration_s, output }`.
  - `tools.ask({ profile?, prompt, system? })` → `{ model, reply, usage }`.
  - `tools.<addon>(args)` / `tools.<ns>.<fn>(args)` → Promise resolving to parsed JSON (or string) from the CLI add-on.
  - `store(key, value)` / `load(key)` — session-scoped JSON persistence.
  - `console.log(...)` — captured and returned alongside the script's return value (logged to `outputs/tNNN_cK.txt`, middle-truncated to `tool_output_max_chars`).

## Checkpoints

1. `just ci` passes completely offline (`fmt-check`, Clippy `-D warnings`, Cargo default lints denied, `cargo-deny` with zero unmatched licenses, full test suite, release build).
2. Offline tests verify:
   - Single-tool and namespace CLI add-on discovery, `--describe` parsing, JSON stdin/stdout round-trip, non-zero exit rejection, timeout `killpg`.
   - `codemode` parallel fan-out via `Promise.allSettled` across multiple CLI add-ons completes in parallel wall time (< sum of sleeps).
   - `codemode` `api()`, `store`/`load` persistence across calls, `console.log` capture, and `tools.bash` respecting `pre_bash` blocking hooks.
   - `codemode` sync `while (true) {}` loop is aborted cleanly by QuickJS's interrupt handler on timeout/cancel; memory cap stops runaway allocation.
   - `codemode` `tools.ask` calls a secondary profile (e.g. `flash`) via `ChatClient` without modifying the main session's profile or transcript.
   - End-to-end `Agent` turn executing a `codemode` tool call and logging full output to `outputs/`.
