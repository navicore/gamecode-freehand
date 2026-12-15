use similar::{ChangeTag, TextDiff};

use crate::types::{DiffSpan, DisplayDiff, DisplayLine, Replacement};
use crate::{DIFF_CONTEXT_LINES, DIFF_WINDOW_MARGIN_LINES};

#[derive(Debug)]
struct Window {
    old_start: usize,
    old_end: usize,
    old_line: usize,
    new_start: isize,
    new_end: isize,
    new_line: isize,
}

pub fn generate_edit_diff(
    base_content: &str,
    new_content: &str,
    replacements: &[Replacement],
) -> DisplayDiff {
    let mut output = Vec::new();
    let mut first_changed_line = None;
    for window in diff_windows(base_content, replacements) {
        let old_text = &base_content[window.old_start..window.old_end];
        let new_text = &new_content[window.new_start as usize..window.new_end as usize];
        let shown = format_display_diff(
            old_text,
            new_text,
            window.old_line + 1,
            (window.new_line + 1).max(0) as usize,
        );
        first_changed_line = first_changed_line.or(shown.first_changed_line);
        let mut lines = shown.lines;
        if output.last() == Some(&DisplayLine::Elided)
            && lines.first() == Some(&DisplayLine::Elided)
        {
            lines.remove(0);
        }
        output.extend(lines);
    }
    DisplayDiff {
        lines: output,
        first_changed_line,
    }
}

fn format_display_diff(
    old_text: &str,
    new_text: &str,
    old_start: usize,
    new_start: usize,
) -> DisplayDiff {
    let document = TextDiff::from_lines(old_text, new_text);
    let mut changes: Vec<(ChangeTag, String)> = Vec::new();
    for change in document.iter_all_changes() {
        if let Some(last) = changes.last_mut()
            && last.0 == change.tag()
        {
            last.1.push_str(change.value());
            continue;
        }
        changes.push((change.tag(), change.value().to_string()));
    }
    let mut lines = Vec::new();
    let mut old_line = old_start;
    let mut new_line = new_start;
    let mut last_was_change = false;
    let mut first_changed_line = None;

    for (index, (tag, value)) in changes.iter().enumerate() {
        let mut raw: Vec<&str> = value.split('\n').collect();
        if raw.last() == Some(&"") {
            raw.pop();
        }
        match *tag {
            ChangeTag::Delete | ChangeTag::Insert => {
                first_changed_line.get_or_insert(new_line);
                for line in raw {
                    if *tag == ChangeTag::Insert {
                        lines.push(DisplayLine::Added {
                            new_line,
                            text: line.to_string(),
                        });
                        new_line += 1;
                    } else {
                        lines.push(DisplayLine::Removed {
                            old_line,
                            text: line.to_string(),
                        });
                        old_line += 1;
                    }
                }
                last_was_change = true;
            }
            ChangeTag::Equal => {
                let trailing_change = changes
                    .get(index + 1)
                    .is_some_and(|next| matches!(next.0, ChangeTag::Delete | ChangeTag::Insert));
                let leading_change = last_was_change;
                if leading_change && trailing_change {
                    if raw.len() <= DIFF_CONTEXT_LINES * 2 {
                        push_context(&mut lines, &raw, &mut old_line, &mut new_line);
                    } else {
                        push_context(
                            &mut lines,
                            &raw[..DIFF_CONTEXT_LINES],
                            &mut old_line,
                            &mut new_line,
                        );
                        let skipped = raw.len() - DIFF_CONTEXT_LINES * 2;
                        lines.push(DisplayLine::Elided);
                        old_line += skipped;
                        new_line += skipped;
                        push_context(
                            &mut lines,
                            &raw[raw.len() - DIFF_CONTEXT_LINES..],
                            &mut old_line,
                            &mut new_line,
                        );
                    }
                } else if leading_change {
                    let shown = raw.len().min(DIFF_CONTEXT_LINES);
                    push_context(&mut lines, &raw[..shown], &mut old_line, &mut new_line);
                    let skipped = raw.len() - shown;
                    if skipped > 0 {
                        lines.push(DisplayLine::Elided);
                        old_line += skipped;
                        new_line += skipped;
                    }
                } else if trailing_change {
                    let skipped = raw.len().saturating_sub(DIFF_CONTEXT_LINES);
                    if skipped > 0 {
                        lines.push(DisplayLine::Elided);
                        old_line += skipped;
                        new_line += skipped;
                    }
                    push_context(&mut lines, &raw[skipped..], &mut old_line, &mut new_line);
                } else {
                    old_line += raw.len();
                    new_line += raw.len();
                }
                last_was_change = false;
            }
        }
    }
    DisplayDiff {
        lines,
        first_changed_line,
    }
}

fn push_context(
    lines: &mut Vec<DisplayLine>,
    raw: &[&str],
    old_line: &mut usize,
    new_line: &mut usize,
) {
    for text in raw {
        lines.push(DisplayLine::Context {
            line: *old_line,
            text: (*text).to_string(),
        });
        *old_line += 1;
        *new_line += 1;
    }
}

fn diff_windows(base: &str, replacements: &[Replacement]) -> Vec<Window> {
    let mut windows: Vec<Window> = Vec::new();
    let mut offset_delta = 0isize;
    let mut line_delta = 0isize;
    let mut cursor_offset = 0usize;
    let mut cursor_line = 0usize;

    for replacement in replacements {
        let match_end = replacement.match_index + replacement.match_length;
        let mut start = line_start_before(base, replacement.match_index);
        for _ in 0..DIFF_WINDOW_MARGIN_LINES {
            if start == 0 {
                break;
            }
            start = line_start_before(base, start - 1);
        }
        let mut end = match_end;
        for index in 0..=DIFF_WINDOW_MARGIN_LINES {
            if end >= base.len() {
                break;
            }
            let search = if index == 0 {
                (match_end - 1).max(replacement.match_index)
            } else {
                end
            };
            end = base[search..]
                .find('\n')
                .map(|i| search + i + 1)
                .unwrap_or(base.len());
        }

        let replacement_offset_delta =
            replacement.new_text.len() as isize - replacement.match_length as isize;
        let replacement_line_delta = count_line_feeds(&replacement.new_text) as isize
            - count_line_feeds(&base[replacement.match_index..match_end]) as isize;
        if let Some(previous) = windows.last_mut()
            && start <= previous.old_end
        {
            previous.old_end = previous.old_end.max(end);
            previous.new_end = previous.old_end as isize + offset_delta + replacement_offset_delta;
        } else {
            cursor_line += count_line_feeds(&base[cursor_offset..start]);
            cursor_offset = start;
            windows.push(Window {
                old_start: start,
                old_end: end,
                old_line: cursor_line,
                new_start: start as isize + offset_delta,
                new_end: end as isize + offset_delta + replacement_offset_delta,
                new_line: cursor_line as isize + line_delta,
            });
        }
        offset_delta += replacement_offset_delta;
        line_delta += replacement_line_delta;
    }
    windows
}

fn line_start_before(text: &str, offset: usize) -> usize {
    if offset == 0 {
        return 0;
    }
    text[..offset].rfind('\n').map(|i| i + 1).unwrap_or(0)
}

fn count_line_feeds(text: &str) -> usize {
    text.bytes().filter(|&b| b == b'\n').count()
}

pub fn intra_line_diff(old_content: &str, new_content: &str) -> (Vec<DiffSpan>, Vec<DiffSpan>) {
    let mut indent = 0usize;
    for (old_ch, new_ch) in old_content.chars().zip(new_content.chars()) {
        if old_ch == new_ch && old_ch.is_whitespace() {
            indent += old_ch.len_utf8();
        } else {
            break;
        }
    }
    let common_indent = &old_content[..indent];
    let diff = TextDiff::from_words(&old_content[indent..], &new_content[indent..]);
    let mut removed = vec![DiffSpan {
        text: common_indent.to_string(),
        changed: false,
    }];
    let mut added = removed.clone();
    let mut first_removed = true;
    let mut first_added = true;

    for change in diff.iter_all_changes() {
        let value = change.value();
        match change.tag() {
            ChangeTag::Delete => {
                let text = if first_removed {
                    first_removed = false;
                    value.trim_start()
                } else {
                    value
                };
                if !text.is_empty() {
                    removed.push(DiffSpan {
                        text: text.to_string(),
                        changed: true,
                    });
                }
            }
            ChangeTag::Insert => {
                let text = if first_added {
                    first_added = false;
                    value.trim_start()
                } else {
                    value
                };
                if !text.is_empty() {
                    added.push(DiffSpan {
                        text: text.to_string(),
                        changed: true,
                    });
                }
            }
            ChangeTag::Equal => {
                removed.push(DiffSpan {
                    text: value.to_string(),
                    changed: false,
                });
                added.push(DiffSpan {
                    text: value.to_string(),
                    changed: false,
                });
            }
        }
    }
    (removed, added)
}
