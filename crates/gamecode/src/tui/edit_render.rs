use gamecode_edit::{DisplayDiff, DisplayLine, intra_line_diff};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

const DIFF_ADDED: Color = Color::Rgb(0x68, 0xb7, 0x8d);
const DIFF_REMOVED: Color = Color::Rgb(0xea, 0x7f, 0x81);
const DIFF_CONTEXT: Color = Color::Rgb(0x7e, 0x88, 0x8e);
const TOOL_TITLE: Color = Color::Rgb(0xde, 0xe0, 0xe1);

pub fn edit_panel_lines(
    path: &str,
    diff: Option<&DisplayDiff>,
    error: Option<&str>,
) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(Span::styled(
        format!(" edit {path}"),
        Style::default().fg(TOOL_TITLE).add_modifier(Modifier::BOLD),
    ))];
    if let Some(error) = error {
        lines.push(Line::from(Span::styled(
            format!(" {error}"),
            Style::default().fg(DIFF_REMOVED),
        )));
        return lines;
    }
    if let Some(diff) = diff {
        lines.push(Line::from(" "));
        lines.extend(render_diff_lines(diff));
    }
    lines
}

fn render_diff_lines(diff: &DisplayDiff) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut index = 0usize;
    while index < diff.lines.len() {
        match &diff.lines[index] {
            DisplayLine::Removed { .. } => {
                let mut removed = Vec::new();
                while index < diff.lines.len() {
                    let DisplayLine::Removed { old_line, text } = &diff.lines[index] else {
                        break;
                    };
                    removed.push((*old_line, text.clone()));
                    index += 1;
                }
                let mut added = Vec::new();
                while index < diff.lines.len() {
                    let DisplayLine::Added { new_line, text } = &diff.lines[index] else {
                        break;
                    };
                    added.push((*new_line, text.clone()));
                    index += 1;
                }
                if removed.len() == 1 && added.len() == 1 {
                    let (old_num, old_text) = &removed[0];
                    let (new_num, new_text) = &added[0];
                    lines.push(intra_line(*old_num, *new_num, old_text, new_text, true));
                    lines.push(intra_line(*old_num, *new_num, old_text, new_text, false));
                } else {
                    for (old_num, text) in removed {
                        lines.push(colored_line(
                            format!("-{old_num} {}", tabs(&text)),
                            DIFF_REMOVED,
                        ));
                    }
                    for (new_num, text) in added {
                        lines.push(colored_line(
                            format!("+{new_num} {}", tabs(&text)),
                            DIFF_ADDED,
                        ));
                    }
                }
            }
            DisplayLine::Added { new_line, text } => {
                lines.push(colored_line(
                    format!("+{new_line} {}", tabs(text)),
                    DIFF_ADDED,
                ));
                index += 1;
            }
            DisplayLine::Context { line, text } => {
                lines.push(colored_line(
                    format!(" {line} {}", tabs(text)),
                    DIFF_CONTEXT,
                ));
                index += 1;
            }
            DisplayLine::Elided => {
                lines.push(colored_line(" ...".to_string(), DIFF_CONTEXT));
                index += 1;
            }
        }
    }
    lines
}

fn intra_line(
    old_num: usize,
    new_num: usize,
    old_text: &str,
    new_text: &str,
    removed: bool,
) -> Line<'static> {
    let (old_parts, new_parts) = intra_line_diff(&tabs(old_text), &tabs(new_text));
    let (line_num, color, parts) = if removed {
        (old_num, DIFF_REMOVED, old_parts)
    } else {
        (new_num, DIFF_ADDED, new_parts)
    };
    let prefix = if removed { "-" } else { "+" };
    let mut spans = vec![Span::styled(
        format!("{prefix}{line_num} "),
        Style::default().fg(color),
    )];
    for part in parts {
        let style = if part.changed {
            Style::default().fg(color).add_modifier(Modifier::REVERSED)
        } else {
            Style::default().fg(color)
        };
        spans.push(Span::styled(part.text, style));
    }
    Line::from(spans)
}

fn colored_line(text: String, color: Color) -> Line<'static> {
    Line::from(Span::styled(text, Style::default().fg(color)))
}

fn tabs(text: &str) -> String {
    text.replace('\t', "   ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use gamecode_edit::{TextEdit, preview_edits};

    #[test]
    fn edit_panel_renders_diff_and_intra_line_inverse() {
        let (_, diff) = preview_edits(
            "fn main() {\n    old_value();\n}\n",
            &[TextEdit {
                old_text: "old_value();".into(),
                new_text: "new_value();".into(),
            }],
            "main.rs",
        )
        .unwrap();
        let lines = edit_panel_lines("main.rs", Some(&diff), None);
        assert!(lines[0].spans[0].content.starts_with(" edit main.rs"));
        let inverse = lines.iter().any(|line| {
            line.spans.iter().any(|span| {
                span.style.add_modifier.contains(Modifier::REVERSED)
                    && span.content.contains("old_value")
            })
        });
        assert!(inverse);
        assert!(lines.iter().any(|line| {
            line.spans
                .iter()
                .any(|span| span.content.contains("new_value"))
        }));
    }
}
