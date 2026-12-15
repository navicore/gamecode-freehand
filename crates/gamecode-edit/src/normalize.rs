use unicode_normalization::UnicodeNormalization;

use crate::types::Replacement;

pub fn normalize_to_lf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

pub fn normalize_for_fuzzy_match(text: &str) -> String {
    text.nfkc()
        .collect::<String>()
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
        .replace(['\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}'], "'")
        .replace(['\u{201C}', '\u{201D}', '\u{201E}', '\u{201F}'], "\"")
        .replace(
            [
                '\u{2010}', '\u{2011}', '\u{2012}', '\u{2013}', '\u{2014}', '\u{2015}', '\u{2212}',
            ],
            "-",
        )
        .replace(
            [
                '\u{00A0}', '\u{2002}', '\u{2003}', '\u{2004}', '\u{2005}', '\u{2006}', '\u{2007}',
                '\u{2008}', '\u{2009}', '\u{200A}', '\u{202F}', '\u{205F}', '\u{3000}',
            ],
            " ",
        )
}

/// Apply replacements computed against LF-normalized content back to the
/// original bytes, preserving untouched line endings and CRLF seams.
pub fn apply_replacements_to_original(original: &str, replacements: &[Replacement]) -> String {
    let mut crlf_before = 0isize;
    let mut next_crlf = original.find("\r\n").map(|i| i as isize).unwrap_or(-1);
    let mut to_original = |offset: usize| {
        while next_crlf != -1 && next_crlf - crlf_before < offset as isize {
            crlf_before += 1;
            next_crlf = if let Some(relative) = original[next_crlf as usize..].find("\r\n") {
                next_crlf + relative as isize + 2
            } else {
                -1
            };
        }
        offset + crlf_before as usize
    };

    let mut parts = Vec::new();
    let mut ends_with_cr = false;
    let mut push = |part: &str| {
        if part.is_empty() {
            return;
        }
        if ends_with_cr && part.starts_with('\n') {
            parts.push("\n".to_string());
        }
        parts.push(part.to_string());
        ends_with_cr = part.ends_with('\r');
    };

    let mut position = 0usize;
    for replacement in replacements {
        let start = to_original(replacement.match_index);
        push(&original[position..start]);
        let ending = line_ending_at(original, start);
        if ending == "\n" {
            push(&replacement.new_text);
        } else {
            push(&replacement.new_text.replace('\n', ending));
        }
        position = to_original(replacement.match_index + replacement.match_length);
    }
    push(&original[position..]);
    parts.join("")
}

fn line_ending_at(content: &str, offset: usize) -> &'static str {
    match content[offset..].find('\n') {
        Some(relative) => {
            let idx = offset + relative;
            if idx > 0 && content.as_bytes()[idx - 1] == b'\r' {
                "\r\n"
            } else {
                "\n"
            }
        }
        None if content[..offset].ends_with('\r') => "\r",
        None => "\n",
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct LineSpan {
    pub start: usize,
    pub end: usize,
}

pub(crate) fn line_spans(content: &str) -> Vec<LineSpan> {
    let mut spans = Vec::new();
    let mut start = 0usize;
    for (idx, ch) in content.char_indices() {
        if ch == '\n' {
            let end = idx + 1;
            spans.push(LineSpan { start, end });
            start = end;
        }
    }
    if start < content.len() {
        spans.push(LineSpan {
            start,
            end: content.len(),
        });
    }
    spans
}

pub(crate) fn replacement_line_range(
    lines: &[LineSpan],
    replacement: &Replacement,
) -> Result<(usize, usize), crate::EditError> {
    let start = replacement.match_index;
    let end = start + replacement.match_length;
    let Some(start_line) = lines
        .iter()
        .position(|line| start >= line.start && start < line.end)
    else {
        return Err(crate::EditError::new(
            "Replacement range is outside the base content.",
        ));
    };
    let mut end_line = start_line;
    while end_line < lines.len() && lines[end_line].end < end {
        end_line += 1;
    }
    if end_line >= lines.len() {
        return Err(crate::EditError::new(
            "Replacement range is outside the base content.",
        ));
    }
    Ok((start_line, end_line + 1))
}

pub(crate) fn apply_replacements(
    content: &str,
    replacements: &[Replacement],
    offset: usize,
) -> String {
    let mut result = content.to_string();
    for replacement in replacements.iter().rev() {
        let idx = replacement.match_index - offset;
        result.replace_range(idx..idx + replacement.match_length, &replacement.new_text);
    }
    result
}

pub(crate) fn widen_replacements_to_lines(
    original: &str,
    base: &str,
    replacements: &[Replacement],
) -> Result<Vec<Replacement>, crate::EditError> {
    let original_lines = line_spans(original);
    let base_lines = line_spans(base);
    if original_lines.len() != base_lines.len() {
        return Err(crate::EditError::new(
            "Cannot preserve unchanged lines because the base content has a different line count.",
        ));
    }

    struct Group {
        start_line: usize,
        end_line: usize,
        replacements: Vec<Replacement>,
    }

    let mut groups: Vec<Group> = Vec::new();
    let mut sorted = replacements.to_vec();
    sorted.sort_by_key(|r| r.match_index);
    for replacement in sorted {
        let (start_line, end_line) = replacement_line_range(&base_lines, &replacement)?;
        if let Some(current) = groups.last_mut()
            && start_line < current.end_line
        {
            current.end_line = current.end_line.max(end_line);
            current.replacements.push(replacement);
            continue;
        }
        groups.push(Group {
            start_line,
            end_line,
            replacements: vec![replacement],
        });
    }

    let mut widened = Vec::new();
    for group in groups {
        let base_start = base_lines[group.start_line].start;
        let base_end = base_lines[group.end_line - 1].end;
        let original_start = original_lines[group.start_line].start;
        widened.push(Replacement {
            edit_index: group.replacements[0].edit_index,
            match_index: original_start,
            match_length: original_lines[group.end_line - 1].end - original_start,
            new_text: apply_replacements(
                &base[base_start..base_end],
                &group.replacements,
                base_start,
            ),
        });
    }
    Ok(widened)
}
