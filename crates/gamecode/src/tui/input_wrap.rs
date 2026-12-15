use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::tui::input::InputEditor;

pub struct WrappedInput {
    pub lines: Vec<Line<'static>>,
    pub cursor_row: usize,
    pub cursor_col: usize,
}

/// Soft-wrap the editor at word boundaries without changing the submitted text.
/// Explicit newlines remain hard boundaries; only an overlong word is split.
pub fn wrap_editor(editor: &InputEditor, width: usize) -> WrappedInput {
    let width = width.max(1);
    let text = editor.text();
    let cursor = editor.cursor_byte();
    let selection = editor.selection();
    let mut rows = Vec::new();
    let mut line_start = 0usize;

    for logical in text.split('\n') {
        wrap_logical_line(
            text,
            logical,
            line_start,
            width,
            selection.as_ref(),
            &mut rows,
        );
        line_start += logical.len() + 1;
    }
    if rows.is_empty() {
        rows.push(InputRow {
            start: 0,
            end: 0,
            line: Line::from(""),
        });
    }

    let (cursor_row, cursor_col) = cursor_position(text, cursor, &rows, width);
    let lines = rows.into_iter().map(|row| row.line).collect();
    WrappedInput {
        lines,
        cursor_row,
        cursor_col,
    }
}

struct InputRow {
    start: usize,
    end: usize,
    line: Line<'static>,
}

fn wrap_logical_line(
    full_text: &str,
    logical: &str,
    base: usize,
    width: usize,
    selection: Option<&std::ops::Range<usize>>,
    rows: &mut Vec<InputRow>,
) {
    if logical.is_empty() {
        rows.push(InputRow {
            start: base,
            end: base,
            line: Line::from(""),
        });
        return;
    }

    let chars: Vec<(usize, char)> = logical.char_indices().collect();
    let mut row_start = 0usize;
    let mut i = 0usize;
    let mut row_width = 0usize;
    let mut last_space: Option<usize> = None;

    while i < chars.len() {
        let (byte_idx, ch) = chars[i];
        let ch_width = UnicodeWidthChar::width(ch).unwrap_or(0);
        if row_width > 0 && row_width + ch_width > width {
            let break_end = last_space
                .filter(|&space| space > row_start)
                .unwrap_or(byte_idx);
            push_row(
                full_text, base, logical, row_start, break_end, selection, rows,
            );
            row_start = if last_space.is_some_and(|space| space > row_start) {
                break_end
                    + logical[break_end..]
                        .chars()
                        .next()
                        .map_or(0, char::len_utf8)
            } else {
                break_end
            };
            i = row_start;
            row_width = 0;
            last_space = None;
            continue;
        }
        if ch.is_whitespace() {
            last_space = Some(i);
        }
        row_width += ch_width;
        i += 1;
    }
    push_row(
        full_text,
        base,
        logical,
        row_start,
        logical.len(),
        selection,
        rows,
    );
}

fn push_row(
    full_text: &str,
    base: usize,
    logical: &str,
    start: usize,
    end: usize,
    selection: Option<&std::ops::Range<usize>>,
    rows: &mut Vec<InputRow>,
) {
    let spans = styled_range(
        &logical[start..end],
        base + start,
        base + end,
        full_text.len(),
        selection,
    );
    rows.push(InputRow {
        start: base + start,
        end: base + end,
        line: Line::from(spans),
    });
}

fn styled_range(
    slice: &str,
    start: usize,
    end: usize,
    text_len: usize,
    selection: Option<&std::ops::Range<usize>>,
) -> Vec<Span<'static>> {
    let Some(sel) = selection else {
        return vec![Span::raw(slice.to_string())];
    };
    let sel_start = sel.start.min(text_len);
    let sel_end = sel.end.min(text_len);
    if sel_end <= start || sel_start >= end {
        return vec![Span::raw(slice.to_string())];
    }
    let highlight_start = sel_start.max(start);
    let highlight_end = sel_end.min(end);
    let before_len = highlight_start - start;
    let marked_len = highlight_end - highlight_start;
    let mut spans = Vec::new();
    if before_len > 0 {
        spans.push(Span::raw(slice[..before_len].to_string()));
    }
    if marked_len > 0 {
        spans.push(Span::styled(
            slice[before_len..before_len + marked_len].to_string(),
            Style::default().bg(Color::Blue).fg(Color::White),
        ));
    }
    if before_len + marked_len < slice.len() {
        spans.push(Span::raw(slice[before_len + marked_len..].to_string()));
    }
    spans
}

fn cursor_position(text: &str, cursor: usize, rows: &[InputRow], width: usize) -> (usize, usize) {
    for (index, row) in rows.iter().enumerate() {
        if cursor < row.start || cursor > row.end {
            continue;
        }
        if cursor == row.end && index + 1 < rows.len() && rows[index + 1].start == cursor {
            continue;
        }
        let col = if row.end == row.start {
            0
        } else {
            let relative = cursor.saturating_sub(row.start);
            let end = relative.min(row.end - row.start);
            UnicodeWidthStr::width(&text[row.start..row.start + end]).min(width)
        };
        return (index, col);
    }
    let last = rows.len().saturating_sub(1);
    (last, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(lines: &[Line<'static>]) -> Vec<String> {
        lines
            .iter()
            .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    #[test]
    fn wraps_at_word_boundaries_and_tracks_cursor() {
        let mut editor = InputEditor::default();
        editor.insert_str("alpha beta gamma");
        let wrapped = wrap_editor(&editor, 11);
        assert_eq!(plain(&wrapped.lines), vec!["alpha beta", "gamma"]);
        assert_eq!(wrapped.cursor_row, 1);
        assert_eq!(wrapped.cursor_col, 5);
    }

    #[test]
    fn trailing_newline_and_long_word_remain_usable() {
        let mut editor = InputEditor::default();
        editor.insert_str("draft\n");
        assert_eq!(wrap_editor(&editor, 20).lines.len(), 2);

        let mut long = InputEditor::default();
        long.insert_str("abcdefghijkl");
        assert_eq!(
            plain(&wrap_editor(&long, 5).lines),
            vec!["abcde", "fghij", "kl"]
        );
    }
}
