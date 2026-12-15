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

Create `~/.config/gamecode/config.toml` with at least one OpenAI-compatible Chat Completions profile. For example:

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

Add more `[profiles.<name>]` entries for other providers or local OpenAI-compatible servers, then select one with `gc -m <name>`. Profiles support custom headers and request bodies, reasoning round-tripping, context limits, and pricing. Optional configuration covers hooks, skills, add-on and command directories, compaction, routing, and MCP servers; see [the architecture guide](docs/ARCHITECTURE.md) for the complete surface.

By default, configuration lives under `~/.config/gamecode` and sessions, traces, trust, and snapshots under `~/.local/share/gamecode`. Set `GAMECODE_HOME` to place all of these beneath one alternate directory.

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
