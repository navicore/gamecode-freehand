use std::collections::HashMap;
use std::fs;
use std::io::{self, Stdout};
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::tui::mouse_select::MouseSelection;
use crate::tui::render::wrap_line;

const GESTURE_GAP_MS: u128 = 200;
const REFERENCE_GAP_MS: f64 = 100.0;
const MAX_AUTO_LINES: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchDir {
    Forward,
    Backward,
}

#[derive(Debug, Clone, Default)]
pub struct SearchState {
    pub query: String,
    pub dir: Option<SearchDir>,
    pub matches: Vec<usize>,
    pub current: Option<usize>,
}

impl SearchState {
    pub fn execute(&mut self, plain_lines: &[String], query: String, dir: SearchDir, from: usize) {
        self.query = query;
        self.dir = Some(dir);
        self.matches.clear();
        self.current = None;
        if self.query.is_empty() {
            return;
        }
        let needle = self.query.to_ascii_lowercase();
        for (i, line) in plain_lines.iter().enumerate() {
            if line.to_ascii_lowercase().contains(&needle) {
                self.matches.push(i);
            }
        }
        if self.matches.is_empty() {
            return;
        }
        let pos = match dir {
            SearchDir::Forward => self
                .matches
                .iter()
                .position(|&idx| idx >= from)
                .unwrap_or(0),
            SearchDir::Backward => self
                .matches
                .iter()
                .rposition(|&idx| idx <= from)
                .unwrap_or(self.matches.len() - 1),
        };
        self.current = Some(pos);
    }

    pub fn step(&mut self, forward: bool) -> Option<usize> {
        if self.matches.is_empty() {
            return None;
        }
        let len = self.matches.len();
        let dir_fwd = match self.dir.unwrap_or(SearchDir::Forward) {
            SearchDir::Forward => forward,
            SearchDir::Backward => !forward,
        };
        let next = match self.current {
            Some(i) if dir_fwd => (i + 1) % len,
            Some(i) => (i + len - 1) % len,
            None => 0,
        };
        self.current = Some(next);
        Some(self.matches[next])
    }

    pub fn current_line(&self) -> Option<usize> {
        self.current.and_then(|i| self.matches.get(i).copied())
    }
}

const MOUSE_CAPTURE_ENABLE: &str = "\x1b[?1000h\x1b[?1002h\x1b[?1006h";
const MOUSE_CAPTURE_DISABLE: &str = "\x1b[?1006l\x1b[?1003l\x1b[?1002l\x1b[?1015l\x1b[?1000l";

pub fn enable_wheel_capture<W: io::Write>(stdout: &mut W) -> io::Result<()> {
    stdout.write_all(MOUSE_CAPTURE_ENABLE.as_bytes())?;
    stdout.flush()
}

pub fn disable_wheel_capture<W: io::Write>(stdout: &mut W) -> io::Result<()> {
    stdout.write_all(MOUSE_CAPTURE_DISABLE.as_bytes())?;
    stdout.flush()
}

/// Velocity-sensitive wheel/trackpad scroll accelerator (matching Pi's feel:
/// isolated notches move 1 line; fast two-finger swipes scale smoothly up to 6 lines/event).
#[derive(Debug, Default)]
pub struct WheelAccelerator {
    last_time: Option<Instant>,
    last_up: Option<bool>,
}

impl WheelAccelerator {
    pub fn lines_for(&mut self, up: bool) -> usize {
        let now = Instant::now();
        let lines = match (self.last_time, self.last_up) {
            (Some(prev), Some(prev_up)) if prev_up == up => {
                let gap_ms = now.duration_since(prev).as_millis();
                if gap_ms > GESTURE_GAP_MS {
                    1
                } else {
                    let scaled = (REFERENCE_GAP_MS / (gap_ms.max(1) as f64)).round() as usize;
                    scaled.clamp(1, MAX_AUTO_LINES)
                }
            }
            _ => 1,
        };
        self.last_time = Some(now);
        self.last_up = Some(up);
        lines
    }
}

/// Scrollable conversation pane that auto-follows the bottom while streaming and detaches
/// cleanly on trackpad swipe or PgUp/PgDn without disturbing the input editor.
#[derive(Debug, Default)]
pub struct TranscriptPane {
    raw_lines: Vec<Line<'static>>,
    tool_panels: HashMap<String, (usize, usize)>,
    cached_width: usize,
    wrapped: Vec<Line<'static>>,
    plain: Vec<String>,
    /// `0` means pinned to the bottom (auto-follow). Positive values scroll up by N display rows.
    scroll_from_bottom: usize,
    wheel: WheelAccelerator,
    pub selection: MouseSelection,
    pub search: SearchState,
    pub search_prompt: Option<SearchDir>,
    pub search_buf: String,
}

pub const USER_MESSAGE_BG: Color = Color::Rgb(0x21, 0x3b, 0x49);
pub const TOOL_PENDING_BG: Color = Color::Rgb(0x34, 0x38, 0x3a);
pub const TOOL_SUCCESS_BG: Color = Color::Rgb(0x25, 0x41, 0x31);
pub const TOOL_ERROR_BG: Color = Color::Rgb(0x5b, 0x28, 0x2a);
pub const CUSTOM_MESSAGE_BG: Color = Color::Rgb(0x3a, 0x30, 0x55);

impl TranscriptPane {
    pub fn push(&mut self, line: Line<'static>) {
        if self.cached_width > 0 {
            let added = wrap_line(&line, self.cached_width);
            let added_count = added.len();
            for w in added {
                let text: String = w.spans.iter().map(|s| s.content.as_ref()).collect();
                self.plain.push(text);
                self.wrapped.push(w);
            }
            // If user scrolled up to read history, keep their viewport anchored on the same text.
            if self.scroll_from_bottom > 0 {
                self.scroll_from_bottom = self.scroll_from_bottom.saturating_add(added_count);
            }
        }
        self.raw_lines.push(line);
    }

    /// Push a Pi-style full-width panel row. Padding to the viewport happens
    /// during wrapping so the background covers the entire transcript width.
    pub fn push_panel(&mut self, mut line: Line<'static>, background: Color) {
        line.style = line.style.bg(background);
        self.push(line);
    }

    /// Start a tool row and remember it so completion changes its background
    /// in place instead of appending a second status row.
    pub fn push_tool_panel(&mut self, call_id: &str, line: Line<'static>, background: Color) {
        let index = self.raw_lines.len();
        self.push_panel(line, background);
        self.tool_panels
            .insert(call_id.to_string(), (index, index + 1));
    }

    pub fn finish_tool_panel(&mut self, call_id: &str, background: Color, suffix: Span<'static>) {
        let Some((start, end)) = self.tool_panels.remove(call_id) else {
            return;
        };
        let mut line = self.raw_lines[start].clone();
        line.style = line.style.bg(background);
        line.spans.push(suffix);
        self.raw_lines.splice(start..end, [line]);
        self.tool_panels
            .insert(call_id.to_string(), (start, start + 1));
        // Force panel padding and wrapping to be rebuilt on the next draw.
        self.cached_width = 0;
    }

    pub fn replace_tool_panel(
        &mut self,
        call_id: &str,
        background: Color,
        lines: Vec<Line<'static>>,
    ) {
        let Some((start, end)) = self.tool_panels.remove(call_id) else {
            for line in lines {
                self.push_panel(line, background);
            }
            return;
        };
        let new_len = lines.len();
        let styled = lines.into_iter().map(|mut line| {
            line.style = line.style.bg(background);
            line
        });
        self.raw_lines.splice(start..end, styled);
        self.tool_panels
            .insert(call_id.to_string(), (start, start + new_len));
        self.cached_width = 0;
    }

    pub fn ensure_wrapped(&mut self, width: usize) {
        let w = width.max(1);
        if self.cached_width == w {
            return;
        }
        self.cached_width = w;
        self.wrapped.clear();
        self.plain.clear();
        for raw in &self.raw_lines {
            for line in wrap_line(raw, w) {
                let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
                self.plain.push(text);
                self.wrapped.push(line);
            }
        }
        if !self.search.query.is_empty()
            && let Some(dir) = self.search.dir
        {
            let q = self.search.query.clone();
            let from = self.wrapped.len().saturating_sub(1);
            self.search.execute(&self.plain, q, dir, from);
        }
    }

    pub fn scroll_from_bottom(&self) -> usize {
        self.scroll_from_bottom
    }

    pub fn wheel_scroll(&mut self, up: bool, view_h: usize) {
        let step = self.wheel.lines_for(up);
        if up {
            self.scroll_up(step, view_h);
        } else {
            self.scroll_down(step);
        }
    }

    pub fn scroll_up(&mut self, lines: usize, view_h: usize) {
        let max_scroll = self.wrapped.len().saturating_sub(view_h);
        self.scroll_from_bottom = self
            .scroll_from_bottom
            .saturating_add(lines)
            .min(max_scroll);
    }

    pub fn scroll_down(&mut self, lines: usize) {
        self.scroll_from_bottom = self.scroll_from_bottom.saturating_sub(lines);
    }

    pub fn scroll_to_bottom(&mut self) {
        self.scroll_from_bottom = 0;
    }

    pub fn start_search(&mut self, dir: SearchDir) {
        self.search_prompt = Some(dir);
        self.search_buf.clear();
    }

    pub fn update_search(&mut self, view_h: usize) {
        let Some(dir) = self.search_prompt else {
            return;
        };
        let total = self.wrapped.len();
        let top = self.top_row(view_h);
        let from = match dir {
            SearchDir::Forward => top,
            SearchDir::Backward => (top + view_h.saturating_sub(1)).min(total.saturating_sub(1)),
        };
        self.search
            .execute(&self.plain, self.search_buf.clone(), dir, from);
        if let Some(idx) = self.search.current_line() {
            self.center_on(idx, view_h);
        }
    }

    pub fn step_search(&mut self, forward: bool, view_h: usize) {
        if let Some(idx) = self.search.step(forward) {
            self.center_on(idx, view_h);
        }
    }

    pub fn clear_search(&mut self) {
        self.search_prompt = None;
        self.search_buf.clear();
        self.search = SearchState::default();
    }

    pub fn top_row(&self, view_h: usize) -> usize {
        let max_top = self.wrapped.len().saturating_sub(view_h);
        max_top.saturating_sub(self.scroll_from_bottom)
    }

    pub fn visible_lines(&self, view_h: usize) -> Vec<Line<'static>> {
        let total = self.wrapped.len();
        let top = self.top_row(view_h);
        let end = (top + view_h).min(total);
        (top..end)
            .map(|i| {
                let highlighted = highlight_line(&self.wrapped[i], &self.plain[i], &self.search, i);
                self.selection.highlight_line(i, &highlighted)
            })
            .collect()
    }

    pub fn plain_lines(&self) -> &[String] {
        &self.plain
    }

    pub fn dump_plain(&self) -> String {
        self.raw_lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn center_on(&mut self, line_idx: usize, view_h: usize) {
        let max_top = self.wrapped.len().saturating_sub(view_h);
        let desired_top = line_idx.saturating_sub(view_h / 3).min(max_top);
        self.scroll_from_bottom = max_top.saturating_sub(desired_top);
    }
}

fn highlight_line(
    line: &Line<'static>,
    plain: &str,
    search: &SearchState,
    idx: usize,
) -> Line<'static> {
    if search.query.is_empty() || !search.matches.contains(&idx) {
        return line.clone();
    }
    let active = search.current_line() == Some(idx);
    let hi = if active {
        Style::default()
            .bg(Color::Yellow)
            .fg(Color::Black)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().bg(Color::Blue).fg(Color::White)
    };
    let lower = plain.to_ascii_lowercase();
    let needle = search.query.to_ascii_lowercase();
    if needle.is_empty() || lower.len() != plain.len() {
        return Line::from(Span::styled(plain.to_string(), hi));
    }
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find(&needle) {
        let start = pos + rel;
        let end = start + needle.len();
        if start > pos {
            out.push(Span::raw(plain[pos..start].to_string()));
        }
        out.push(Span::styled(plain[start..end].to_string(), hi));
        pos = end;
    }
    if pos < plain.len() {
        out.push(Span::raw(plain[pos..].to_string()));
    }
    Line::from(out)
}

pub fn open_in_pager(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    pane: &TranscriptPane,
    last_output: Option<&Path>,
) -> io::Result<()> {
    let _ = disable_raw_mode();
    {
        let backend = terminal.backend_mut();
        let _ = disable_wheel_capture(backend);
        let _ = execute!(backend, LeaveAlternateScreen);
    }

    let temp_path = if last_output.is_some_and(Path::is_file) {
        None
    } else {
        let p = std::env::temp_dir().join(format!("gc-scrollback-{}.txt", std::process::id()));
        let _ = fs::write(&p, pane.dump_plain());
        Some(p)
    };
    let target = temp_path.as_deref().or(last_output);
    if let Some(path) = target {
        let pager = std::env::var("PAGER").unwrap_or_else(|_| "less".to_string());
        let mut cmd = Command::new(&pager);
        if pager.ends_with("less") {
            cmd.arg("-R");
        }
        let _ = cmd.arg(path).status();
    }
    if let Some(p) = temp_path {
        let _ = fs::remove_file(p);
    }

    {
        let backend = terminal.backend_mut();
        let _ = execute!(backend, EnterAlternateScreen);
        let _ = enable_wheel_capture(backend);
    }
    let _ = enable_raw_mode();
    terminal.clear()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_completion_restiles_existing_panel_without_status_noise() {
        let mut pane = TranscriptPane::default();
        pane.push_tool_panel("call-1", Line::from(" $ printf hello"), TOOL_PENDING_BG);
        pane.ensure_wrapped(40);
        let rows = pane.raw_lines.len();

        pane.finish_tool_panel(
            "call-1",
            TOOL_SUCCESS_BG,
            Span::styled(" · 0.1s", Style::default().fg(Color::DarkGray)),
        );
        assert_eq!(pane.raw_lines.len(), rows);
        assert_eq!(pane.raw_lines[0].style.bg, Some(TOOL_SUCCESS_BG));
        assert!(!pane.dump_plain().contains("[bash] ok"));
    }

    #[test]
    fn transcript_pane_auto_follows_detaches_on_scroll_and_searches() {
        let mut pane = TranscriptPane::default();
        pane.ensure_wrapped(40);
        for i in 0..20 {
            pane.push(Line::from(format!("line {i} alpha")));
        }
        assert_eq!(pane.scroll_from_bottom(), 0);
        assert_eq!(pane.top_row(5), 15);

        // Scroll up detaches; pushing new lines keeps viewport anchored.
        pane.scroll_up(5, 5);
        assert_eq!(pane.scroll_from_bottom(), 5);
        pane.push(Line::from("line 20 new"));
        assert_eq!(pane.scroll_from_bottom(), 6);

        // Backward search `?` and n/N wrap around cleanly.
        let mut st = SearchState::default();
        let lines = vec!["alpha 1".into(), "beta".into(), "Alpha 2".into()];
        st.execute(&lines, "alpha".into(), SearchDir::Backward, 2);
        assert_eq!(st.current_line(), Some(2));
        assert_eq!(st.step(true), Some(0));
        assert_eq!(st.step(false), Some(2));
    }
}
