pub mod edit_render;
pub mod input;
pub mod input_wrap;
pub mod mouse_select;
pub mod render;
pub mod scrollback;
pub mod slash;

use std::collections::VecDeque;
use std::io::{self, Write};
use std::path::PathBuf;
use std::time::Duration;

use crossterm::cursor::SetCursorStyle;
use crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, KeyboardEnhancementFlags, MouseEventKind, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
    supports_keyboard_enhancement,
};
use gamecode_core::{
    Agent, AgentEvent, Config, CoreError, OpenAIChatClient, Paths, ResumeOpts, Snapshots,
    StartOpts, StopReason, TurnOutcome, router,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::tui::input::{EditorOutcome, InputEditor, scan_project_files};
use crate::tui::mouse_select::clipboard_osc52;
use crate::tui::render::{FrameView, MarkdownStreamer, render_screen};
use crate::tui::scrollback::{
    CUSTOM_MESSAGE_BG, SearchDir, TOOL_ERROR_BG, TOOL_PENDING_BG, TOOL_SUCCESS_BG, TranscriptPane,
    USER_MESSAGE_BG, disable_wheel_capture, enable_wheel_capture,
};
use crate::tui::slash::{SlashAction, SlashContext};

pub struct InteractiveOpts {
    pub paths: Paths,
    pub config: Config,
    pub profile: Option<String>,
    pub resume: bool,
    pub session_prefix: Option<String>,
    pub workdir: PathBuf,
}

struct TerminalGuard {
    kitty_pushed: bool,
    modify_other_keys: bool,
}

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(
            stdout,
            EnterAlternateScreen,
            EnableBracketedPaste,
            SetCursorStyle::BlinkingBar
        )?;
        // Only button/wheel reporting + SGR coordinates. Crossterm's broad
        // EnableMouseCapture also enables drag and all-motion reporting
        // (1002/1003), which needlessly floods tmux during pointer movement.
        enable_wheel_capture(&mut stdout)?;
        // Probe Kitty CSI-u support (DA1 sentinel). Direct Ghostty/Kitty/WezTerm answer yes;
        // tmux answers no and instead requires xterm modifyOtherKeys level 2 (`\x1b[>4;2m`),
        // after which tmux (`extended-keys on`, `csi-u`) emits `\x1b[13;2u` for Shift+Enter.
        let kitty = supports_keyboard_enhancement().unwrap_or(false);
        let (kitty_pushed, modify_other_keys) = if kitty {
            let _ = execute!(
                stdout,
                PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
            );
            (true, false)
        } else {
            let _ = stdout.write_all(b"\x1b[>4;2m");
            let _ = stdout.flush();
            (false, true)
        };
        Ok(Self {
            kitty_pushed,
            modify_other_keys,
        })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let mut stdout = io::stdout();
        if self.kitty_pushed {
            let _ = execute!(stdout, PopKeyboardEnhancementFlags);
        }
        if self.modify_other_keys {
            let _ = stdout.write_all(b"\x1b[>4;0m");
            let _ = stdout.flush();
        }
        let _ = disable_wheel_capture(&mut stdout);
        let _ = execute!(
            stdout,
            DisableBracketedPaste,
            LeaveAlternateScreen,
            SetCursorStyle::DefaultUserShape
        );
        let _ = disable_raw_mode();
    }
}

struct HudState {
    profile: String,
    model: String,
    context_window: Option<u64>,
    context_tokens: u64,
    cost_usd: f64,
    cost_known: bool,
    activity: String,
    last_output_path: Option<PathBuf>,
    md: MarkdownStreamer,
    pane: TranscriptPane,
}

type TurnReturn = (Agent<OpenAIChatClient>, Result<TurnOutcome, CoreError>);
type RoutingReturn = Result<Agent<OpenAIChatClient>, CoreError>;

pub async fn run_interactive(opts: InteractiveOpts) -> Result<(), CoreError> {
    let client = OpenAIChatClient::new(opts.config.stall_timeout_s)?;
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<AgentEvent>();

    let slash_ctx = SlashContext::load(
        opts.paths.clone(),
        opts.config.clone(),
        opts.workdir.clone(),
    );
    let slash_catalog = slash_ctx.picker_items();
    let project_files = scan_project_files(&opts.workdir, 2_000);

    let mut agent_slot: Option<Agent<OpenAIChatClient>> =
        if opts.resume || opts.session_prefix.is_some() {
            Some(Agent::resume(
                ResumeOpts {
                    paths: opts.paths.clone(),
                    config: opts.config.clone(),
                    profile_override: opts.profile.clone(),
                    session_prefix: opts.session_prefix.clone(),
                    workdir: opts.workdir.clone(),
                },
                client.clone(),
                ev_tx.clone(),
            )?)
        } else if opts.profile.is_some() || !opts.config.router.enabled {
            Some(Agent::start(
                StartOpts {
                    paths: opts.paths.clone(),
                    config: opts.config.clone(),
                    profile_name: opts.profile.clone(),
                    workdir: opts.workdir.clone(),
                },
                client.clone(),
                ev_tx.clone(),
            )?)
        } else {
            None
        };

    let mut snapshots = agent_slot
        .as_ref()
        .map(|a| Snapshots::new(&opts.paths.snapshots_dir, a.session_root(), &opts.workdir));

    let _guard = TerminalGuard::enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let mut editor = InputEditor::default();
    let mut queued: VecDeque<String> = VecDeque::new();
    let mut active_turn: Option<(oneshot::Receiver<TurnReturn>, CancellationToken)> = None;
    let mut routing_task: Option<oneshot::Receiver<RoutingReturn>> = None;
    let mut routing_prompt: Option<String> = None;

    let mut state = HudState {
        profile: agent_slot
            .as_ref()
            .map(|a| a.meta().profile.clone())
            .unwrap_or_else(|| "router".to_string()),
        model: agent_slot
            .as_ref()
            .map(|a| a.meta().model.clone())
            .unwrap_or_else(|| "auto".to_string()),
        context_window: agent_slot.as_ref().and_then(Agent::context_window),
        context_tokens: agent_slot
            .as_ref()
            .map(|a| a.meta().last_context_tokens)
            .unwrap_or(0),
        cost_usd: agent_slot
            .as_ref()
            .map(|a| a.meta().cost_usd)
            .unwrap_or(0.0),
        cost_known: agent_slot
            .as_ref()
            .map(|a| a.meta().cost_known)
            .unwrap_or(false),
        activity: String::new(),
        last_output_path: None,
        md: MarkdownStreamer::default(),
        pane: TranscriptPane::default(),
    };
    let mut tick = 0usize;
    let mut last_view_h = 20usize;

    if let Some(ref a) = agent_slot {
        for msg in a.transcript_items() {
            if let Some(text) = msg.content.as_ref().and_then(|v| v.as_str())
                && !text.starts_with("[harness]")
            {
                if msg.role == "user" {
                    push_user_prompt(&mut state.pane, text);
                } else {
                    for line in text.lines() {
                        let styled = state.md.style_line(line);
                        state.pane.push(styled);
                    }
                    state.md.reset();
                }
            }
        }
    }

    loop {
        tick = tick.wrapping_add(1);

        while let Ok(ev) = ev_rx.try_recv() {
            handle_agent_event(ev, &mut state);
        }

        // Router completion starts the real model turn without ever blocking
        // input or hiding the first prompt behind the routing delay.
        if let Some(ref mut rx) = routing_task
            && let Ok(result) = rx.try_recv()
        {
            routing_task = None;
            match result {
                Ok(agent) => {
                    state.profile = agent.meta().profile.clone();
                    state.model = agent.meta().model.clone();
                    state.context_window = agent.context_window();
                    snapshots = Some(Snapshots::new(
                        &opts.paths.snapshots_dir,
                        agent.session_root(),
                        &opts.workdir,
                    ));
                    agent_slot = Some(agent);
                    if let Some(prompt) = routing_prompt.take() {
                        let (done_rx, cancel) = spawn_model_turn(
                            agent_slot.take().expect("routed agent"),
                            prompt,
                            snapshots.as_ref(),
                        );
                        active_turn = Some((done_rx, cancel));
                        state.activity = "thinking…".to_string();
                    }
                }
                Err(err) => {
                    routing_prompt = None;
                    state.activity = "error".to_string();
                    state.pane.push(Line::from(Span::styled(
                        format!("Error: routing failed: {err}"),
                        Style::default().fg(Color::Rgb(0xea, 0x7f, 0x81)),
                    )));
                }
            }
        }

        if let Some((ref mut rx, _)) = active_turn
            && let Ok((returned_agent, res)) = rx.try_recv()
        {
            active_turn = None;
            agent_slot = Some(returned_agent);
            if let Some(tail) = state.md.flush() {
                state.pane.push(tail);
            }
            state.md.reset();
            match res {
                Ok(outcome) if outcome.reason == StopReason::Done => {
                    state.activity.clear();
                    state.pane.push(Line::from(""));
                }
                Ok(outcome) if outcome.reason == StopReason::Cancelled => {
                    state.activity = "interrupted".to_string();
                    state.pane.push(Line::from(Span::styled(
                        "Operation aborted",
                        Style::default().fg(Color::Rgb(0xea, 0x7f, 0x81)),
                    )));
                }
                Ok(outcome) => {
                    state.activity = format!("{:?}", outcome.reason);
                    state.pane.push(Line::from(Span::styled(
                        format!("Error: {}", outcome.reply),
                        Style::default().fg(Color::Rgb(0xea, 0x7f, 0x81)),
                    )));
                }
                Err(err) => {
                    state.activity = "error".to_string();
                    state.pane.push(Line::from(Span::styled(
                        format!("Error: {err}"),
                        Style::default().fg(Color::Rgb(0xea, 0x7f, 0x81)),
                    )));
                }
            }
        }

        if active_turn.is_none()
            && routing_task.is_none()
            && let Some(next_prompt) = queued.pop_front()
        {
            // Show the user's input immediately, even before a profile is chosen.
            push_user_prompt(&mut state.pane, &next_prompt);
            state.pane.scroll_to_bottom();

            if agent_slot.is_none() {
                let (done_tx, done_rx) = oneshot::channel();
                let config = opts.config.clone();
                let paths = opts.paths.clone();
                let workdir = opts.workdir.clone();
                let route_client = client.clone();
                let route_events = ev_tx.clone();
                let prompt = next_prompt.clone();
                tokio::spawn(async move {
                    let picked = router::select_profile(
                        &config,
                        &route_client,
                        &prompt,
                        CancellationToken::new(),
                    )
                    .await;
                    let result = Agent::start(
                        StartOpts {
                            paths,
                            config,
                            profile_name: Some(picked),
                            workdir,
                        },
                        route_client,
                        route_events,
                    );
                    let _ = done_tx.send(result);
                });
                routing_task = Some(done_rx);
                routing_prompt = Some(next_prompt);
                state.activity = "routing…".to_string();
            } else {
                let (done_rx, cancel) = spawn_model_turn(
                    agent_slot.take().expect("session agent"),
                    next_prompt,
                    snapshots.as_ref(),
                );
                active_turn = Some((done_rx, cancel));
                state.activity = "thinking…".to_string();
            }
        }

        let picker = editor.active_picker(&slash_catalog, &project_files);
        let view = FrameView {
            profile: &state.profile,
            model: &state.model,
            busy: active_turn.is_some() || routing_task.is_some(),
            tick,
            activity: &state.activity,
            streaming_tail: state.md.current_tail(),
            queued_count: queued.len(),
            context_tokens: state.context_tokens,
            context_window: state.context_window,
            cost_usd: state.cost_usd,
            cost_known: state.cost_known,
            editor: &editor,
            picker: picker.as_ref(),
        };
        terminal.draw(|f| {
            last_view_h = render_screen(f, &mut state.pane, &view);
        })?;
        // Pi's modal cue is primarily the cursor itself: a vertical bar in
        // insert/search input and a blinking block in Vim normal mode.
        let cursor_style = if state.pane.search_prompt.is_some() || editor.is_insert_mode() {
            SetCursorStyle::BlinkingBar
        } else {
            SetCursorStyle::BlinkingBlock
        };
        execute!(terminal.backend_mut(), cursor_style)?;

        if !event::poll(Duration::from_millis(30))? {
            continue;
        }

        // Batch-drain all pending mouse & key events before redrawing for silky trackpad scrolling.
        let mut quit = false;
        loop {
            match event::read()? {
                Event::Mouse(m) => {
                    let row = state.pane.top_row(last_view_h) + m.row as usize;
                    let col = m.column as usize;
                    match m.kind {
                        MouseEventKind::ScrollUp => state.pane.wheel_scroll(true, last_view_h),
                        MouseEventKind::ScrollDown => state.pane.wheel_scroll(false, last_view_h),
                        MouseEventKind::Down(crossterm::event::MouseButton::Left) => {
                            state.pane.selection.start(row, col);
                        }
                        MouseEventKind::Drag(crossterm::event::MouseButton::Left) => {
                            state.pane.selection.drag(row, col);
                        }
                        MouseEventKind::Up(crossterm::event::MouseButton::Left) => {
                            if let Some(text) =
                                state.pane.selection.copy_text(state.pane.plain_lines())
                            {
                                let count = text.chars().count();
                                let escape = clipboard_osc52(&text);
                                let mut stdout = io::stdout();
                                let _ = stdout.write_all(escape.as_bytes());
                                let _ = stdout.flush();
                                state.activity = format!("Copied {count} characters");
                            }
                        }
                        _ => {}
                    }
                }
                Event::Paste(text) => editor.insert_str(&text),
                Event::Key(key)
                    if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) =>
                {
                    let live_picker = editor.active_picker(&slash_catalog, &project_files);
                    if let Some(action) = handle_key(
                        key,
                        &mut editor,
                        &mut state.pane,
                        live_picker.as_ref(),
                        active_turn.as_ref().map(|(_, c)| c),
                        last_view_h,
                    ) {
                        match action {
                            UiAction::Quit => {
                                if let Some((_, cancel)) = active_turn.take() {
                                    cancel.cancel();
                                }
                                quit = true;
                                break;
                            }
                            UiAction::Submit(raw) => {
                                let trimmed = raw.trim();
                                if trimmed.is_empty() {
                                    continue;
                                }
                                if trimmed.starts_with('/') {
                                    if let Some(act) =
                                        slash_ctx.dispatch(trimmed, snapshots.as_ref())
                                    {
                                        match act {
                                            SlashAction::Quit => {
                                                quit = true;
                                                break;
                                            }
                                            SlashAction::OpenSearch => {
                                                state.pane.start_search(SearchDir::Forward);
                                            }
                                            SlashAction::OpenPager => {
                                                let _ = scrollback::open_in_pager(
                                                    &mut terminal,
                                                    &state.pane,
                                                    state.last_output_path.as_deref(),
                                                );
                                            }
                                            SlashAction::Info(lines) => {
                                                for line in lines {
                                                    state.pane.push(line);
                                                }
                                                state.pane.scroll_to_bottom();
                                            }
                                            SlashAction::SendPrompt(expanded) => {
                                                queued.push_back(expanded);
                                            }
                                        }
                                    }
                                } else {
                                    queued.push_back(trimmed.to_string());
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
            if !event::poll(Duration::ZERO)? {
                break;
            }
        }
        if quit {
            break;
        }
    }

    // Restore the terminal before printing a shell-friendly resume command.
    let session_id = agent_slot
        .as_ref()
        .map(|agent| agent.session_id().to_string());
    drop(_guard);
    if let Some(id) = session_id {
        println!("Resume with: gc --session {id}");
    }
    Ok(())
}

enum UiAction {
    Quit,
    Submit(String),
}

fn handle_key(
    key: KeyEvent,
    editor: &mut InputEditor,
    pane: &mut TranscriptPane,
    picker: Option<&crate::tui::input::ActivePicker>,
    active_cancel: Option<&CancellationToken>,
    view_h: usize,
) -> Option<UiAction> {
    // Active in-place `/` or `?` search bar consumes typing without touching editor text.
    if pane.search_prompt.is_some() {
        match key.code {
            KeyCode::Esc => pane.clear_search(),
            KeyCode::Enter => {
                pane.update_search(view_h);
                pane.search_prompt = None;
            }
            KeyCode::Backspace => {
                pane.search_buf.pop();
                pane.update_search(view_h);
            }
            KeyCode::Char(c) => {
                pane.search_buf.push(c);
                pane.update_search(view_h);
            }
            _ => {}
        }
        return None;
    }

    let half = (view_h / 2).max(1);
    match (key.code, key.modifiers) {
        (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
            if let Some(c) = active_cancel {
                c.cancel();
                return None;
            }
            return Some(UiAction::Quit);
        }
        (KeyCode::Char('d'), KeyModifiers::CONTROL) if editor.is_empty() => {
            return Some(UiAction::Quit);
        }
        (KeyCode::Char('f'), KeyModifiers::CONTROL) => {
            pane.start_search(SearchDir::Forward);
            return None;
        }
        (KeyCode::Char('l'), KeyModifiers::CONTROL) => {
            pane.clear_search();
            return None;
        }
        (KeyCode::PageUp, _) => {
            pane.scroll_up(half, view_h);
            return None;
        }
        (KeyCode::PageDown, _) => {
            pane.scroll_down(half);
            return None;
        }
        (KeyCode::Esc, _) if active_cancel.is_some() => {
            if let Some(c) = active_cancel {
                c.cancel();
            }
            return None;
        }
        (KeyCode::Tab, _) => {
            if let Some(p) = picker {
                editor.accept_picker(p);
                return None;
            }
        }
        (KeyCode::Up, _) if picker.is_some() => {
            if let Some(p) = picker {
                editor.picker_selected = p.selected.saturating_sub(1);
            }
            return None;
        }
        (KeyCode::Down, _) if picker.is_some() => {
            if let Some(p) = picker {
                editor.picker_selected = (p.selected + 1).min(p.items.len().saturating_sub(1));
            }
            return None;
        }
        // In Vim Normal mode: `/` & `?` open in-place transcript search, `n`/`N` jump matches.
        (KeyCode::Char('/'), _) if editor.is_normal_mode() => {
            pane.start_search(SearchDir::Forward);
            return None;
        }
        (KeyCode::Char('?'), _) if editor.is_normal_mode() => {
            pane.start_search(SearchDir::Backward);
            return None;
        }
        (KeyCode::Char('n'), _) if editor.is_normal_mode() && !pane.search.query.is_empty() => {
            pane.step_search(true, view_h);
            return None;
        }
        (KeyCode::Char('N'), _) if editor.is_normal_mode() && !pane.search.query.is_empty() => {
            pane.step_search(false, view_h);
            return None;
        }
        _ => {}
    }

    match editor.handle_key(key) {
        EditorOutcome::Submit(text) => Some(UiAction::Submit(text)),
        EditorOutcome::None => None,
    }
}

fn handle_agent_event(ev: AgentEvent, state: &mut HudState) {
    match ev {
        AgentEvent::TurnStart { turn } => {
            state.activity = format!("turn {turn} · thinking…");
        }
        AgentEvent::ReasoningDelta(_) => {
            if !state.activity.contains("running") {
                state.activity = "reasoning…".to_string();
            }
        }
        AgentEvent::TextDelta(delta) => {
            state.activity = "streaming…".to_string();
            for line in state.md.push_delta(&delta) {
                state.pane.push(line);
            }
        }
        AgentEvent::ToolStart {
            call_id,
            tool,
            description,
            command,
            output_path,
        } => {
            if let Some(tail) = state.md.flush() {
                state.pane.push(tail);
            }
            state.last_output_path = Some(output_path);
            state.activity = format!("running [{tool}] {description}");
            let title_style = Style::default()
                .fg(Color::Rgb(0xde, 0xe0, 0xe1))
                .add_modifier(Modifier::BOLD);
            let line = if tool == "bash" {
                Line::from(Span::styled(format!(" $ {command}"), title_style))
            } else if tool == "edit" {
                Line::from(Span::styled(format!(" edit {command}"), title_style))
            } else {
                Line::from(vec![
                    Span::styled(format!(" {tool}"), title_style),
                    Span::styled(
                        format!("  {description}"),
                        Style::default().fg(Color::Rgb(0x9d, 0xa5, 0xa9)),
                    ),
                ])
            };
            state.pane.push_tool_panel(&call_id, line, TOOL_PENDING_BG);
        }
        AgentEvent::ToolEnd {
            call_id,
            exit_code,
            timed_out,
            duration_s,
            ..
        } => {
            let (suffix, color, background) = if timed_out {
                (
                    " · timed out".to_string(),
                    Color::Rgb(0xea, 0x7f, 0x81),
                    TOOL_ERROR_BG,
                )
            } else if exit_code == 0 {
                (
                    format!(" · {duration_s:.1}s"),
                    Color::Rgb(0x7e, 0x88, 0x8e),
                    TOOL_SUCCESS_BG,
                )
            } else {
                (
                    format!(" · exit {exit_code} · {duration_s:.1}s"),
                    Color::Rgb(0xea, 0x7f, 0x81),
                    TOOL_ERROR_BG,
                )
            };
            state.pane.finish_tool_panel(
                &call_id,
                background,
                Span::styled(suffix, Style::default().fg(color)),
            );
            state.activity = "thinking…".to_string();
        }
        AgentEvent::HookBlocked { reason, .. } => {
            state.pane.push(Line::from(Span::styled(
                format!("Error: bash blocked by hook: {reason}"),
                Style::default().fg(Color::Rgb(0xea, 0x7f, 0x81)),
            )));
        }
        AgentEvent::Compacted {
            messages_before,
            messages_after,
            forced,
        } => {
            let kind = if forced { "overflow" } else { "proactive" };
            state.pane.push_panel(
                Line::from(Span::styled(
                    format!(" [compaction] {kind}: {messages_before} -> {messages_after} items"),
                    Style::default().fg(Color::Rgb(0x9d, 0xa5, 0xa9)),
                )),
                CUSTOM_MESSAGE_BG,
            );
        }
        AgentEvent::TranscriptEdited {
            when,
            before,
            after,
        } => {
            state.pane.push(Line::from(Span::styled(
                format!("Transcript edited {when}: {before} -> {after} items"),
                Style::default().fg(Color::Rgb(0x7e, 0x88, 0x8e)),
            )));
        }
        AgentEvent::TranscriptReverted { reason } => {
            state.pane.push(Line::from(Span::styled(
                format!(
                    "Warning: transcript edit rejected; restored last accepted version ({reason})"
                ),
                Style::default().fg(Color::Rgb(0xcd, 0x9a, 0x22)),
            )));
        }
        AgentEvent::Retry {
            attempt,
            max_retries,
            wait_s,
            ..
        } => {
            // Like Pi's retry status indicator, transient retries stay in the
            // activity area instead of adding repeated transcript rows.
            state.activity = format!("retrying {attempt}/{max_retries} in {wait_s:.1}s…");
        }
        AgentEvent::EditPreview {
            call_id,
            path,
            diff,
            error,
        } => {
            let background = if error.is_some() {
                TOOL_ERROR_BG
            } else {
                TOOL_SUCCESS_BG
            };
            state.pane.replace_tool_panel(
                &call_id,
                background,
                crate::tui::edit_render::edit_panel_lines(&path, diff.as_ref(), error.as_deref()),
            );
        }
        AgentEvent::EditResult {
            call_id,
            path,
            diff,
            error,
        } => {
            let background = if error.is_some() {
                TOOL_ERROR_BG
            } else {
                TOOL_SUCCESS_BG
            };
            state.pane.replace_tool_panel(
                &call_id,
                background,
                crate::tui::edit_render::edit_panel_lines(&path, diff.as_ref(), error.as_deref()),
            );
        }
        AgentEvent::Meter(snap) => {
            state.context_tokens = snap.last_context_tokens;
            state.context_window = snap.context_window;
            state.cost_usd = snap.cost_usd;
            state.cost_known = snap.cost_known;
        }
        AgentEvent::Finished(_) => {}
    }
}

fn push_user_prompt(pane: &mut TranscriptPane, text: &str) {
    pane.push(Line::from(""));
    // Pi uses a quiet, full-width message panel rather than a chat-style
    // speaker prefix. Empty panel rows provide vertical Markdown padding.
    pane.push_panel(Line::from(" "), USER_MESSAGE_BG);
    for line in text.split('\n') {
        pane.push_panel(
            Line::from(Span::styled(
                format!(" {line}"),
                Style::default().fg(Color::Rgb(0xde, 0xe0, 0xe1)),
            )),
            USER_MESSAGE_BG,
        );
    }
    pane.push_panel(Line::from(" "), USER_MESSAGE_BG);
}

fn spawn_model_turn(
    mut agent: Agent<OpenAIChatClient>,
    prompt: String,
    snapshots: Option<&Snapshots>,
) -> (oneshot::Receiver<TurnReturn>, CancellationToken) {
    if let Some(snaps) = snapshots {
        let _ = snaps.checkpoint(&format!(
            "before turn {}",
            prompt.chars().take(40).collect::<String>()
        ));
    }
    let cancel = CancellationToken::new();
    let turn_cancel = cancel.clone();
    let (done_tx, done_rx) = oneshot::channel();
    tokio::spawn(async move {
        let res = agent.run_turn(&prompt, turn_cancel).await;
        let _ = done_tx.send((agent, res));
    });
    (done_rx, cancel)
}
