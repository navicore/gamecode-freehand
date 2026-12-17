# gamecode-freehand

`gc` is a minimal coding-agent harness for frontier models, written in Rust and inspired by Microsoft's MIT-licensed FreeHand. It provides an interactive terminal UI and a headless CLI around one agent loop, an editable transcript, and three built-in tools: `bash`, `edit`, and `codemode`.

## Why

Agent behavior should come from the model and explicit user or project instructions, not a large workflow encoded in the harness. gamecode-freehand therefore keeps its system prompt descriptive, preserves the provider's native Chat Completions transcript, and pushes extensibility to Unix executables, skills, hooks, and MCP servers.

Sessions remain inspectable and editable files. The harness adds trust-gated project instructions, resumable sessions, context compaction, resource metering, snapshots, and an optional model router without prescribing how the agent should solve a task.

## Install

Install Rust with `rustup` and, optionally, [`just`](https://github.com/casey/just). The repository pins its Rust toolchain in `rust-toolchain.toml`.

```sh
git clone https://git.navicore.tech/navicore/gamecode-freehand.git
cd gamecode-freehand
just install
```

This runs `cargo install --path crates/gamecode --locked --force` and installs `gc` into `~/.cargo/bin`. Ensure that directory is on your `PATH`.

## Configure

Create `~/.config/gamecode/config.toml` with at least one model profile.

**Protocol constraint:** every profile uses **OpenAI-compatible Chat Completions**. `gc` appends `/chat/completions` to `base_url`, sends OpenAI-style messages and tool schemas, and normally consumes streaming SSE responses. Native Anthropic, Gemini, and other non-OpenAI wire protocols are not supported directly. OpenRouter works because it exposes its models through an OpenAI-compatible API. The same applies to provider proxies and local servers: they must implement this interface.

A minimal Kimi profile looks like this:

```toml
default_profile = "kimi"

[profiles.kimi]
base_url = "https://api.kimi.com/coding/v1"
api_key_env = "MOONSHOT_API_KEY"
model = "k3.1-pro"
context_window = 1048576
echo_reasoning = true
fill_empty_reasoning = true
extra_body = { reasoning_effort = "high" }
```

Provide the credential through the environment rather than storing it in the config:

```sh
export MOONSHOT_API_KEY=...
```

Add more `[profiles.<name>]` entries for OpenRouter, other hosted providers, or local OpenAI-compatible servers, then select one with `gc -m <name>`. A session locks its profile and model at creation; changing models requires a new session.

By default, configuration lives under `~/.config/gamecode` and sessions, traces, trust, and snapshots under `~/.local/share/gamecode`. `XDG_CONFIG_HOME` and `XDG_DATA_HOME` override those base directories. Set `GAMECODE_HOME` instead to place `config.toml`, `sessions/`, `traces/`, and the other state directly beneath one alternate directory.

## Configuration reference

### Top-level options

These keys belong at the root of `config.toml`, before any TOML tables unless otherwise noted.

| Key | Default | Purpose |
| --- | --- | --- |
| `default_profile` | Required | Profile name used when `-m` is absent and routing does not select another profile. It must exist under `[profiles.*]`. |
| `bash_timeout_s` | `120` | Default timeout for each `bash` or `tools.bash` call. Valid range: 1–86400 seconds; a tool call can override it. |
| `tool_output_max_chars` | `40000` | Middle-truncation limit for `bash` and `codemode` output returned to the model. Full output remains in the session's `outputs/` directory. |
| `stall_timeout_s` | `90` | Fail a provider request or streamed read when it stalls for this many seconds. Must be at least 1. |
| `max_turns` | Unset | Maximum model iterations while handling one user prompt. Unset means no turn cap. |
| `max_cost_usd` | Unset | Stop when accumulated session cost reaches this amount. Cost must come from provider usage or `[profiles.<name>.pricing]`. |
| `skill_dirs` | `[]` | Additional user directories containing `<skill>/SKILL.md` entries. `~/.config/gamecode/skills/` is always searched first; later directories override skills by name. |
| `addon_dirs` | `[]` | Additional directories containing executable CLI add-ons. `~/.config/gamecode/addons/` is always searched first; later entries override by name. |
| `command_dirs` | `[]` | Additional directories containing Markdown slash-command templates. `~/.config/gamecode/commands/` is always searched first. Leading `~/` is expanded. |
| `shell_env` | See below | Environment policy for `bash` and `tools.bash`. |
| `hooks` | Empty | User lifecycle hook arrays; see below. |
| `compaction` | See below | Proactive context compaction settings. Last-resort overflow compaction remains available even when proactive compaction is disabled. |
| `codemode` | See below | Default timeout and QuickJS resource limits. |
| `router` | Disabled | Optional pre-session profile selection. |
| `mcp_servers` | Empty | Named stdio or Streamable HTTP MCP servers. |
| `profiles` | Required | Named model endpoint profiles. At least one is required. |

### Model profiles

Each `[profiles.<name>]` table supports:

| Key | Default | Purpose |
| --- | --- | --- |
| `base_url` | Required | API base URL without `/chat/completions`; the client appends that path. |
| `api_key_env` | Required | Name of the environment variable containing the bearer token. Use `""` for a local endpoint that needs no `Authorization` header. |
| `model` | Required | Exact provider model identifier, such as an OpenRouter `<vendor>/<model>` slug. |
| `context_window` | Unset | Advertised context size used by the meter and compaction threshold calculation. It is not sent as a request parameter. |
| `echo_reasoning` | `true` | Preserve `reasoning_content` and `reasoning_details` when previous assistant messages are sent back to the provider. Set false to strip them. |
| `fill_empty_reasoning` | `false` | On assistant tool-call turns with no `reasoning_content`, supply the legacy `reasoning` value or an empty string when the provider requires the field. |
| `extra_headers` | `{}` | Additional literal HTTP headers, as a string-to-string TOML map. |
| `extra_body` | `{}` | Additional top-level request fields, including nested provider options such as reasoning controls or OpenRouter routing preferences. |
| `pricing` | Unset | Fallback USD-per-million-token pricing used when the provider does not return `usage.cost`. |

For example, an OpenRouter profile changes the endpoint and model but uses the same protocol:

```toml
[profiles.flash]
base_url = "https://openrouter.ai/api/v1"
api_key_env = "OPENROUTER_API_KEY"
model = "deepseek/deepseek-v4.1-flash"
context_window = 1048576
extra_body = { reasoning = { effort = "high" } }
```

The optional `[profiles.<name>.pricing]` table has three fields:

| Key | Default | Purpose |
| --- | --- | --- |
| `input_per_m` | Required | USD per million uncached input tokens. |
| `cached_input_per_m` | `0.0` | USD per million cached input tokens. |
| `output_per_m` | Required | USD per million output tokens. |

Provider-reported `usage.cost` takes precedence over configured pricing. Without either source, the meter reports cost as unknown and a cost cap cannot be enforced reliably.

### Shell environment

The optional `[shell_env]` table controls the environment exposed to shell tools, not the environment used by `gc` to read provider credentials.

| Key | Default | Purpose |
| --- | --- | --- |
| `inherit` | `"all"` | `"all"` inherits the process environment, `"core"` keeps only core home/path/locale/terminal variables, and `"none"` starts empty. |
| `ignore_default_excludes` | `true` | When false, apply the built-in case-insensitive exclusions `*KEY*`, `*SECRET*`, and `*TOKEN*`. The default therefore disables those built-in exclusions. |
| `exclude` | `[]` | Additional case-insensitive glob patterns to remove; `*` and `?` are supported. |
| `include_only` | `[]` | Optional case-insensitive glob allowlist applied after inheritance and exclusions. Empty means no allowlist. |
| `set` | `{}` | Literal environment variables inserted last. |

`GAMECODE_SESSION` is always set to the active session directory after this policy is applied.

```toml
[shell_env]
inherit = "core"
ignore_default_excludes = false
exclude = ["AWS_*"]
include_only = []
set = { NO_COLOR = "1" }
```

### Lifecycle hooks

Hooks are user-configured commands run through `/bin/sh -c` in the session workdir. Each event accepts an array containing command strings and/or `{ command, timeout_s }` inline tables. Every hook receives a JSON payload on stdin with at least `event`, `session`, and `cwd`.

| Key | Behavior |
| --- | --- |
| `on_session_start` | Runs before the first user turn handled by each agent instance. Observational. |
| `pre_bash` | Runs before shell execution. The first non-zero exit, timeout, or spawn failure blocks the command and returns the hook's stderr/stdout reason to the model. |
| `post_bash` | Runs after shell execution with command and result metadata. Observational. |
| `post_turn` | Runs when a turn finishes. Observational. |

The default hook timeout is 15 seconds; explicit values are clamped to 1–120 seconds. Repository files cannot configure hooks.

```toml
[hooks]
on_session_start = ["./hooks/session-start"]
pre_bash = [
  "./hooks/check-command",
  { command = "./hooks/policy-check", timeout_s = 10 },
]
post_bash = ["./hooks/audit-command"]
post_turn = ["./hooks/notify"]
```

### Compaction

| `[compaction]` key | Default | Purpose |
| --- | --- | --- |
| `enabled` | `false` | Enable proactive compaction before estimated context reaches the effective threshold. |
| `threshold_tokens` | Unset | Explicit proactive threshold. When `context_window` is also set, the effective value is capped at `context_window - reserve_tokens`; without an explicit threshold, that derived limit is used. |
| `reserve_tokens` | `16384` | Headroom subtracted from the profile's context window when deriving or capping the threshold. |
| `keep_recent_tokens` | `20000` | Approximate recent context to retain while summarizing older messages without splitting tool-call/result pairs. |

```toml
[compaction]
enabled = true
reserve_tokens = 16384
keep_recent_tokens = 20000
# threshold_tokens = 200000
```

If proactive compaction is disabled or has no derivable threshold, `gc` can still attempt one forced compaction after a provider reports context overflow.

### Codemode

| `[codemode]` key | Default | Purpose |
| --- | --- | --- |
| `timeout_ms` | `60000` | Default QuickJS execution timeout. A model tool call can override it within 100–300000 ms. |
| `memory_limit_mb` | `64` | QuickJS runtime memory limit. |
| `max_stack_kb` | `1024` | QuickJS maximum stack size. |

```toml
[codemode]
timeout_ms = 60000
memory_limit_mb = 64
max_stack_kb = 1024
```

### Pre-session router

The router makes a tool-free sidecar call using the initial prompt, then locks the selected profile for the new session. Explicit `gc -m <name>` bypasses it. Errors and unrecognized replies fall back to `default_profile`.

| `[router]` key | Default | Purpose |
| --- | --- | --- |
| `enabled` | `false` | Enable routing when starting a session without `-m`. |
| `profile` | `default_profile` | Profile used to classify the initial prompt. |
| `candidates` | All profiles | Session profiles the router may select. Unknown names are ignored. |

```toml
[router]
enabled = true
profile = "flash"
candidates = ["kimi", "flash"]
```

### MCP servers

Each `[mcp_servers.<name>]` table must set exactly one of `command` (stdio) or `url` (Streamable HTTP). MCP configuration is user-only; repositories cannot define servers.

| Key | Default | Purpose |
| --- | --- | --- |
| `command` | Unset | Executable for a stdio server. Mutually exclusive with `url`. |
| `args` | `[]` | Literal argument array for `command`. |
| `env` | `{}` | Environment variables for a stdio server. `${VAR}` references in values expand from `gc`'s environment when the server starts. |
| `url` | Unset | Streamable HTTP MCP endpoint. Mutually exclusive with `command`. |
| `headers` | `{}` | HTTP headers. `${VAR}` references in values expand at call time, allowing bearer tokens to remain outside the config. |
| `timeout_s` | `60` | MCP request timeout; must be at least 1 second. |
| `idle_s` | `300` | Idle lifetime for the CLI persistence daemon. Values below 5 seconds are effectively clamped to 5. |

```toml
[mcp_servers.local]
command = "my-mcp-server"
args = ["--stdio"]
env = { API_TOKEN = "${MY_MCP_TOKEN}" }
timeout_s = 60
idle_s = 300

[mcp_servers.remote]
url = "https://example.com/mcp"
headers = { Authorization = "Bearer ${MY_MCP_TOKEN}" }
```

## Use

```sh
gc                         # interactive TUI; start a new session
gc -p "Inspect this repo"  # headless, one prompt
gc -c                      # continue the latest session for this directory
gc sessions                # list recorded sessions
gc --help                  # all commands and options
```

Global instructions can live in `~/.config/gamecode/AGENTS.md`. Repository `AGENTS.md` files (or `CLAUDE.md` as a fallback) and project skills are loaded only after you trust the repository:

```sh
gc trust
```

Repository instructions complement global instructions; they do not replace them. Each new session renders its complete system prompt into its session directory. Resuming uses that saved prompt rather than rebuilding it from changed instruction files.

**Security:** `gc` has no built-in sandbox or interactive command approval. Tools run with your user permissions, so use a container or VM for untrusted repositories.

## Project documentation

- [Architecture](docs/ARCHITECTURE.md): components, session invariants, configuration, and security boundaries.
- [Roadmap](docs/ROADMAP.md): implemented phases and optional future work.
- [Design records](docs/design/): detailed decisions behind each implemented subsystem.

For development, run `just ci` to execute the same formatting, lint, license, test, and build checks as Forgejo Actions.

## Documentation

The rendered documentation is published at <https://docs.navicore.tech/gamecode-freehand>.

Build it locally with `just docs`, or use `just docs-serve` for live reload. The site combines the hand-maintained content in `docs/` with a generated copy of this README. Run `just gen-docs` to regenerate `docs/README.md`; never edit that generated file directly.

<!-- docs:skip-start -->
The authoritative source repository is [git.navicore.tech](https://git.navicore.tech/navicore/gamecode-freehand). A mirror is published to [GitHub](https://github.com/navicore/gamecode-freehand), but GitHub is not the authoritative repository.
<!-- docs:skip-end -->
