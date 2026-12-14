# Phase 4 — Hybrid Inline `ratatui` HUD, Vim Scrollback, `/commands`, `/undo` & Local Router

## Intent

Complete `gc` as a daily interactive coding harness with a hybrid CLI + HUD terminal experience:
- Keep normal sessions in the **native terminal scrollback** (`ratatui` `Viewport::Inline` + `insert_before`) so output streams upward lively with native selection/mouse/tmux scrollback—no fixed-chunk TUI paging.
- Provide an on-demand **vim-style scrollback & search view** (`/` forward, `?` backward, `n`/`N`, `j`/`k`, `Ctrl-d`/`Ctrl-u`, `g`/`G`, `o` `$PAGER`, `q`/`Esc` to return) over the full rendered session transcript.
- Support Markdown `/commands` (compatible with `myspec` prompt templates via `command_dirs`), `/<skill>` invocation, `@` file mention completion, queued follow-up messages while streaming, non-invasive shadow-store `/undo`, and optional pre-session `[router]` profile selection.

## Constraints

- **`gamecode-core` stays UI-free:** `ratatui` and `crossterm` live exclusively in `crates/gamecode`.
- **Non-invasive `/undo`:** Shadow git store lives under `~/.local/share/gamecode/snapshots/<hash>.git` with global/system/repo git config & hooks disabled; never mutates the repository's `.git`.
- **Trust discipline:** Project `.gamecode/commands/` load *only* in trusted folders; user `~/.config/gamecode/commands/` and `config.command_dirs` always load.
- **Session immutability preserved:** Optional `[router]` chooses the profile *before* `Agent::start` creates and locks the session; never switches mid-session.
- **Clean terminal cleanup:** Raw mode (and alternate screen during vim view) is always restored on exit or panic.

## Structure

### Module / File Boundaries

```text
crates/gamecode-core/src/
  commands.rs        # UserCommand, discover_commands(), $ARGUMENTS template expansion
  snapshots.rs       # Shadow git Snapshots store: checkpoint(), changed_files(), undo_last()
  router.rs          # RouterConfig, pre-session select_profile() via ask_profile
  config.rs          # Paths.{commands_dir, snapshots_dir}; Config.{command_dirs, router}
crates/gamecode/src/
  tui/
    mod.rs           # Inline ratatui session loop, background turn task, Esc interrupt, message queue
    input.rs         # Multi-line InputEditor, history, `/` command & `@` file mention pickers
    render.rs        # Inline HUD widgets (activity/tail, input, picker, context meter) + Markdown line styler
    scrollback.rs    # ScrollbackBuffer + SearchState (`/`, `?`, `n`/`N`) + temporary alt-screen vim view
    slash.rs         # Built-in slash commands (/help, /undo, /diff, /search, /open, /quit) + custom /commands
  main.rs            # Launch interactive TUI when `-p` is omitted; run pre-session router when enabled
```

## Checkpoints

1. `just ci` passes completely offline (`fmt-check`, Clippy `-D warnings`, Cargo default lints denied, `cargo-deny`, full test suite, release build).
2. Offline tests verify:
   - Markdown `/commands` discovery (`~/.config/gamecode/commands/`, `config.command_dirs`, trust-gated repo `.gamecode/commands/`), frontmatter `description`, and `$ARGUMENTS` expansion.
   - Shadow-store `Snapshots`: checkpoint + modify/create/delete files + `undo_last()` restores working tree completely while leaving the repo's real `.git` untouched and skipping >1 MB / ignored files.
   - Pre-session `router::select_profile`: selects valid candidate from scripted model reply and falls back to `default_profile` on invalid reply or API error.
   - `ScrollbackBuffer` forward (`/`) and backward (`?`) search + `n`/`N` wrap-around navigation, and `InputEditor` editing/history/picker logic.
