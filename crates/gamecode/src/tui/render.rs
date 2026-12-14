use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Position};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::tui::input::{ActivePicker, InputEditor, PickerKind};
use crate::tui::scrollback::{SearchDir, TranscriptPane};

const SPINNER: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub struct FrameView<'a> {
    pub profile: &'a str,
    pub model: &'a str,
    pub busy: bool,
    pub tick: usize,
    pub activity: &'a str,
    pub streaming_tail: &'a str,
    pub queued_count: usize,
    pub context_tokens: u64,
    pub context_window: Option<u64>,
    pub cost_usd: f64,
    pub cost_known: bool,
    pub editor: &'a InputEditor,
    pub picker: Option<&'a ActivePicker>,
}

/// Render the unified Pi-style split layout: scrollable message history on top (stays
/// responsive to two-finger trackpad scroll) above a pinned `vim-line` input & HUD footer.
/// Returns the height of the top transcript viewport for scroll clamping.
pub fn render_screen(
    frame: &mut Frame<'_>,
    pane: &mut TranscriptPane,
    view: &FrameView<'_>,
) -> usize {
    let picker_rows = view
        .picker
        .map(|p| p.items.len().min(4) as u16)
        .unwrap_or(0);
    let search_rows = if pane.search_prompt.is_some() || !pane.search.query.is_empty() {
        1u16
    } else {
        0u16
    };
    // `str::lines()` drops a trailing empty row, so "draft\n" would keep the
    // editor one row high even though the cursor is already on line two.
    let input_lines = view.editor.text().split('\n').count().max(1);
    let input_box_h = (input_lines.clamp(1, 5) as u16) + 2; // +2 for top/bottom borders

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(3),
            Constraint::Length(1),
            Constraint::Length(input_box_h),
            Constraint::Length(picker_rows),
            Constraint::Length(search_rows),
            Constraint::Length(1),
        ])
        .split(frame.area());

    // 0. Top scrollable message history pane
    let transcript_area = chunks[0];
    let view_h = transcript_area.height as usize;
    pane.ensure_wrapped(transcript_area.width as usize);
    let mut visible = pane.visible_lines(view_h);
    // When following bottom and a line is actively streaming, show it right at the bottom.
    if pane.scroll_from_bottom() == 0 && !view.streaming_tail.is_empty() {
        if visible.len() >= view_h && !visible.is_empty() {
            visible.remove(0);
        }
        visible.push(Line::from(view.streaming_tail.to_string()));
    }
    frame.render_widget(Paragraph::new(visible), transcript_area);

    // 1. Activity / scroll-offset divider row
    frame.render_widget(Paragraph::new(build_activity_line(pane, view)), chunks[1]);

    // 2. Pinned `vim-line` multi-line input box. The hardware cursor shape
    // carries the mode cue; no redundant mode text is needed on the border.
    let mut input_block = Block::default()
        .borders(Borders::TOP | Borders::BOTTOM)
        // Pi's current `system` thinkingMax color: burnt orange/red.
        .border_style(Style::default().fg(Color::Rgb(0xe0, 0x82, 0x7d)));
    if view.busy {
        input_block = input_block.title(Span::styled(
            " Queue follow-up (Esc interrupts) ",
            Style::default().fg(Color::Yellow),
        ));
    }
    let inner = input_block.inner(chunks[2]);
    let (cur_row, cur_col) = view.editor.cursor_row_col();
    let visible_rows = inner.height.max(1) as usize;
    let scroll_y = cur_row.saturating_sub(visible_rows.saturating_sub(1)) as u16;
    let prompt_widget = if view.editor.is_empty() {
        Paragraph::new(Line::from(Span::styled(
            "Ask anything, /command, or @file…",
            Style::default().fg(Color::DarkGray),
        )))
    } else {
        Paragraph::new(render_editor_text(view.editor))
    };
    frame.render_widget(
        prompt_widget.block(input_block).scroll((scroll_y, 0)),
        chunks[2],
    );

    // 3. Optional `/` or `@` picker rows
    if let Some(picker) = view.picker
        && chunks[3].height > 0
    {
        let tag = match picker.kind {
            PickerKind::Slash => "cmd",
            PickerKind::File => "file",
        };
        let start = picker
            .selected
            .saturating_sub((chunks[3].height as usize).saturating_sub(1));
        let rows: Vec<Line<'_>> = picker
            .items
            .iter()
            .enumerate()
            .skip(start)
            .take(chunks[3].height as usize)
            .map(|(i, item)| {
                let is_sel = i == picker.selected;
                let style = if is_sel {
                    Style::default().bg(Color::Cyan).fg(Color::Black)
                } else {
                    Style::default().fg(Color::Gray)
                };
                let detail = if item.detail.is_empty() {
                    String::new()
                } else {
                    format!(" — {}", item.detail)
                };
                Line::from(Span::styled(
                    format!("  [{tag}] {}{detail}", item.label),
                    style,
                ))
            })
            .collect();
        frame.render_widget(Paragraph::new(rows), chunks[3]);
    }

    // 4. Optional in-place `/` / `?` search bar
    if search_rows > 0 {
        frame.render_widget(Paragraph::new(build_search_bar(pane)), chunks[4]);
    }

    // 5. Status footer
    frame.render_widget(Paragraph::new(build_footer(view)), chunks[5]);

    // Position real terminal cursor in search bar when typing search, else in input box.
    if pane.search_prompt.is_some() && search_rows > 0 {
        let col = (1 + pane.search_buf.chars().count()) as u16;
        let cx = chunks[4].x + col.min(chunks[4].width.saturating_sub(1));
        frame.set_cursor_position(Position::new(cx, chunks[4].y));
    } else if inner.width > 0 && inner.height > 0 {
        let cx = inner.x + (cur_col as u16).min(inner.width.saturating_sub(1));
        let cy = inner.y
            + (cur_row as u16)
                .saturating_sub(scroll_y)
                .min(inner.height - 1);
        frame.set_cursor_position(Position::new(cx, cy));
    }

    view_h
}

fn build_activity_line<'a>(pane: &TranscriptPane, view: &FrameView<'a>) -> Line<'a> {
    let mut spans = Vec::new();
    if view.busy {
        let spin = SPINNER[view.tick % SPINNER.len()];
        spans.push(Span::styled(
            format!(" {spin} "),
            Style::default().fg(Color::Cyan),
        ));
        spans.push(Span::styled(
            view.activity,
            Style::default().fg(Color::Yellow),
        ));
        if view.queued_count > 0 {
            spans.push(Span::styled(
                format!("  [queued: {}]", view.queued_count),
                Style::default().fg(Color::Magenta),
            ));
        }
    } else if !view.activity.is_empty() {
        spans.push(Span::styled(
            format!(" {}", view.activity),
            Style::default().fg(Color::DarkGray),
        ));
    } else {
        spans.push(Span::styled(
            " Enter send · Shift+Enter newline · Esc vim normal · swipe/PgUp scroll · /help",
            Style::default().fg(Color::DarkGray),
        ));
    }

    if pane.scroll_from_bottom() > 0 {
        spans.push(Span::styled(
            format!(
                "   [↑ {} lines below · End/scroll to follow]",
                pane.scroll_from_bottom()
            ),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ));
    }
    Line::from(spans)
}

fn build_search_bar(pane: &TranscriptPane) -> Line<'static> {
    if let Some(dir) = pane.search_prompt {
        let prefix = if dir == SearchDir::Forward { "/" } else { "?" };
        let count = if pane.search_buf.is_empty() {
            String::new()
        } else if let Some(c) = pane.search.current {
            format!("  [{}/{}]", c + 1, pane.search.matches.len())
        } else {
            "  [no match]".to_string()
        };
        return Line::from(vec![
            Span::styled(
                format!("{prefix}{}", pane.search_buf),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(count, Style::default().fg(Color::DarkGray)),
        ]);
    }
    let info = if let Some(c) = pane.search.current {
        format!(
            " search '{}': {}/{}  (Normal mode: n/N next · / ? new · Ctrl-L clear)",
            pane.search.query,
            c + 1,
            pane.search.matches.len()
        )
    } else {
        format!(" search '{}': 0 matches", pane.search.query)
    };
    Line::from(Span::styled(info, Style::default().fg(Color::Yellow)))
}

fn build_footer(view: &FrameView<'_>) -> Line<'static> {
    // Match the input placeholder's shadow exactly.
    let shadow = Style::default().fg(Color::DarkGray);
    let pct = view
        .context_window
        .filter(|&w| w > 0)
        .map(|w| ((view.context_tokens as f64 / w as f64) * 100.0).clamp(0.0, 100.0))
        .unwrap_or(0.0);
    let filled = ((pct / 100.0) * 12.0).round().min(12.0) as usize;
    let bar = format!("{}{}", "━".repeat(filled), "─".repeat(12 - filled));
    let cost = if view.cost_known {
        format!("  ${:.2}", view.cost_usd)
    } else {
        String::new()
    };
    Line::from(vec![
        Span::styled(format!(" {} ({})", view.profile, view.model), shadow),
        Span::raw("  "),
        Span::styled(bar, shadow),
        Span::styled(format!(" {:>3.0}%{cost}", pct), shadow),
    ])
}

fn render_editor_text(editor: &InputEditor) -> Text<'static> {
    let text = editor.text();
    let Some(sel) = editor.selection() else {
        return Text::from(text.to_string());
    };
    let sel_style = Style::default().bg(Color::Blue).fg(Color::White);
    let mut lines = Vec::new();
    let mut offset = 0usize;
    for raw_line in text.split('\n') {
        let line_end = offset + raw_line.len();
        if sel.end <= offset || sel.start >= line_end {
            lines.push(Line::from(raw_line.to_string()));
        } else {
            let s = sel.start.saturating_sub(offset).min(raw_line.len());
            let e = sel.end.saturating_sub(offset).min(raw_line.len());
            let mut spans = Vec::new();
            if s > 0 {
                spans.push(Span::raw(raw_line[..s].to_string()));
            }
            if e > s {
                spans.push(Span::styled(raw_line[s..e].to_string(), sel_style));
            }
            if e < raw_line.len() {
                spans.push(Span::raw(raw_line[e..].to_string()));
            }
            lines.push(Line::from(spans));
        }
        offset = line_end + 1;
    }
    Text::from(lines)
}

#[derive(Default)]
pub struct MarkdownStreamer {
    buf: String,
    in_code: bool,
}

impl MarkdownStreamer {
    pub fn push_delta(&mut self, delta: &str) -> Vec<Line<'static>> {
        self.buf.push_str(delta);
        let mut ready = Vec::new();
        while let Some(pos) = self.buf.find('\n') {
            let line: String = self.buf.drain(..=pos).collect();
            let trimmed = line.trim_end_matches(['\r', '\n']);
            ready.push(self.style_line(trimmed));
        }
        ready
    }

    pub fn flush(&mut self) -> Option<Line<'static>> {
        if self.buf.is_empty() {
            return None;
        }
        let rem = std::mem::take(&mut self.buf);
        Some(self.style_line(rem.trim_end_matches(['\r', '\n'])))
    }

    pub fn current_tail(&self) -> &str {
        self.buf.as_str()
    }

    pub fn reset(&mut self) {
        self.buf.clear();
        self.in_code = false;
    }

    pub fn style_line(&mut self, line: &str) -> Line<'static> {
        if line.trim_start().starts_with("```") {
            self.in_code = !self.in_code;
            return Line::from(Span::styled(
                line.to_string(),
                Style::default().fg(Color::DarkGray),
            ));
        }
        if self.in_code {
            return Line::from(Span::styled(
                line.to_string(),
                Style::default().fg(Color::Green),
            ));
        }
        if line.starts_with('#') {
            return Line::from(Span::styled(
                line.to_string(),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        Line::from(line.to_string())
    }
}

pub fn wrap_line(line: &Line<'static>, width: usize) -> Vec<Line<'static>> {
    let w = width.max(1);
    let plain: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
    let panel_bg = line.style.bg;
    let mut out = if plain.chars().count() <= w {
        vec![line.clone()]
    } else {
        let style = line
            .style
            .patch(line.spans.first().map(|s| s.style).unwrap_or_default());
        let mut wrapped = Vec::new();
        let mut cur = String::new();
        let mut count = 0;
        for ch in plain.chars() {
            cur.push(ch);
            count += 1;
            if count >= w {
                wrapped.push(
                    Line::from(Span::styled(std::mem::take(&mut cur), style)).style(line.style),
                );
                count = 0;
            }
        }
        if !cur.is_empty() {
            wrapped.push(Line::from(Span::styled(cur, style)).style(line.style));
        }
        wrapped
    };

    // Pi message/tool panels paint the whole row, including unused cells at
    // the right edge. Ratatui otherwise colors only the populated spans.
    if let Some(bg) = panel_bg {
        for wrapped in &mut out {
            let used = wrapped
                .spans
                .iter()
                .map(|s| s.content.chars().count())
                .sum::<usize>();
            if used < w {
                wrapped
                    .spans
                    .push(Span::styled(" ".repeat(w - used), Style::default().bg(bg)));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_background_pads_to_full_terminal_width() {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;
        use ratatui::widgets::{Paragraph, Widget};

        let bg = Color::Rgb(0x21, 0x3b, 0x49);
        let line = Line::from(Span::styled(
            " user text",
            Style::default().fg(Color::Rgb(0xde, 0xe0, 0xe1)),
        ))
        .style(Style::default().bg(bg));
        let wrapped = wrap_line(&line, 20);
        assert_eq!(wrapped.len(), 1);
        let cells = wrapped[0]
            .spans
            .iter()
            .map(|s| s.content.chars().count())
            .sum::<usize>();
        assert_eq!(cells, 20);
        assert_eq!(wrapped[0].spans.last().unwrap().style.bg, Some(bg));

        let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 1));
        Paragraph::new(wrapped).render(Rect::new(0, 0, 20, 1), &mut buffer);
        assert_eq!(buffer.cell((0, 0)).unwrap().style().bg, Some(bg));
        assert_eq!(buffer.cell((19, 0)).unwrap().style().bg, Some(bg));
    }

    #[test]
    fn trailing_newline_counts_as_another_input_row() {
        // Rendering uses split('\n'), not str::lines(), which drops this row.
        assert_eq!("draft".lines().count(), 1);
        assert_eq!("draft\n".lines().count(), 1);
        assert_eq!("draft\n".split('\n').count(), 2);
        assert_eq!("draft\nnext".split('\n').count(), 2);
        assert_eq!("draft\nnext\n".split('\n').count(), 3);
    }
}
