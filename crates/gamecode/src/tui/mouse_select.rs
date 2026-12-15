use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthChar;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct TextPos {
    row: usize,
    col: usize,
}

#[derive(Debug, Default)]
pub struct MouseSelection {
    anchor: Option<TextPos>,
    focus: Option<TextPos>,
}

impl MouseSelection {
    pub fn start(&mut self, row: usize, col: usize) {
        let pos = TextPos { row, col };
        self.anchor = Some(pos);
        self.focus = Some(pos);
    }

    pub fn drag(&mut self, row: usize, col: usize) {
        if self.anchor.is_some() {
            self.focus = Some(TextPos { row, col });
        }
    }

    pub fn copy_text(&self, lines: &[String]) -> Option<String> {
        let (start, end) = self.positions()?;
        if start.row >= lines.len() {
            return None;
        }
        let first = lines[start.row].trim_end();
        if start.row == end.row {
            let text = slice_columns(first, start.col, end.col);
            return (!text.trim().is_empty()).then_some(text);
        }

        let mut copied = vec![slice_columns(first, start.col, usize::MAX)];
        for line in lines
            .iter()
            .take(end.row.min(lines.len()))
            .skip(start.row + 1)
        {
            copied.push(line.trim_end().to_string());
        }
        if end.row < lines.len() {
            copied.push(slice_columns(lines[end.row].trim_end(), 0, end.col));
        }
        let text = copied.join("\n");
        (!text.trim().is_empty()).then_some(text)
    }

    pub fn highlight_line(&self, index: usize, line: &Line<'static>) -> Line<'static> {
        let Some((start_col, end_col)) = self.selected_columns(index) else {
            return line.clone();
        };
        let mut output = Vec::new();
        let mut col = 0usize;
        for span in &line.spans {
            for ch in span.content.chars() {
                let width = UnicodeWidthChar::width(ch).unwrap_or(0);
                let selected = col < end_col && col + width > start_col;
                let style = if selected {
                    span.style.add_modifier(Modifier::REVERSED)
                } else {
                    span.style
                };
                output.push(Span::styled(ch.to_string(), style));
                col += width;
            }
        }
        Line::from(output)
    }

    fn positions(&self) -> Option<(TextPos, TextPos)> {
        let start = self.anchor?;
        let end = self.focus?;
        Some(if start <= end {
            (start, end)
        } else {
            (end, start)
        })
    }

    fn selected_columns(&self, row: usize) -> Option<(usize, usize)> {
        let (start, end) = self.positions()?;
        if row < start.row || row > end.row {
            return None;
        }
        let start_col = if row == start.row { start.col } else { 0 };
        let end_col = if row == end.row { end.col } else { usize::MAX };
        Some((start_col, end_col))
    }
}

pub fn clipboard_osc52(text: &str) -> String {
    format!("\x1b]52;c;{}\x07", BASE64_STANDARD.encode(text.as_bytes()))
}

fn slice_columns(text: &str, start_col: usize, end_col: usize) -> String {
    if start_col >= end_col {
        return String::new();
    }
    let start = display_col_to_byte(text, start_col);
    let end = display_col_to_byte(text, end_col);
    text[start..end].to_string()
}

fn display_col_to_byte(text: &str, target_col: usize) -> usize {
    if target_col == usize::MAX {
        return text.len();
    }
    let mut col = 0usize;
    for (idx, ch) in text.char_indices() {
        if col >= target_col {
            return idx;
        }
        col += UnicodeWidthChar::width(ch).unwrap_or(0);
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_single_and_multiline_ranges_without_panel_padding() {
        let lines = vec![
            "first line     ".to_string(),
            "second line    ".to_string(),
            "third line     ".to_string(),
        ];
        let mut selection = MouseSelection::default();
        selection.start(0, 6);
        selection.drag(1, 6);
        assert_eq!(selection.copy_text(&lines).unwrap(), "line\nsecond");

        let mut backward = MouseSelection::default();
        backward.start(1, 6);
        backward.drag(0, 6);
        assert_eq!(backward.copy_text(&lines).unwrap(), "line\nsecond");
    }

    #[test]
    fn utf8_columns_and_osc52_are_safe() {
        let lines = vec!["αβγδε".to_string()];
        let mut selection = MouseSelection::default();
        selection.start(0, 1);
        selection.drag(0, 4);
        assert_eq!(selection.copy_text(&lines).unwrap(), "βγδ");
        assert_eq!(clipboard_osc52("hi"), "\x1b]52;c;aGk=\x07");
    }

    #[test]
    fn selected_cells_are_highlighted() {
        let mut selection = MouseSelection::default();
        selection.start(0, 1);
        selection.drag(0, 3);
        let line = selection.highlight_line(0, &Line::from("abcd"));
        assert!(
            line.spans[1]
                .style
                .add_modifier
                .contains(Modifier::REVERSED)
        );
        assert!(
            line.spans[2]
                .style
                .add_modifier
                .contains(Modifier::REVERSED)
        );
        assert!(
            !line.spans[0]
                .style
                .add_modifier
                .contains(Modifier::REVERSED)
        );
    }
}
