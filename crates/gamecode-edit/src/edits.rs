use crate::diff::generate_edit_diff;
use crate::normalize::{
    apply_replacements, normalize_for_fuzzy_match, normalize_to_lf, widen_replacements_to_lines,
};
use crate::types::{DisplayDiff, EditError, EditOutcome, Replacement, TextEdit};

struct MatchResult {
    found: bool,
    index: usize,
    match_length: usize,
    used_fuzzy: bool,
}

fn fuzzy_find(content: &str, old_text: &str) -> MatchResult {
    if let Some(index) = content.find(old_text) {
        return MatchResult {
            found: true,
            index,
            match_length: old_text.len(),
            used_fuzzy: false,
        };
    }
    let fuzzy_content = normalize_for_fuzzy_match(content);
    let fuzzy_old = normalize_for_fuzzy_match(old_text);
    MatchResult {
        found: fuzzy_content.find(&fuzzy_old).is_some(),
        index: fuzzy_content.find(&fuzzy_old).unwrap_or(0),
        match_length: fuzzy_old.len(),
        used_fuzzy: true,
    }
}

fn occurrences(content: &str, old_text: &str) -> usize {
    let fuzzy_content = normalize_for_fuzzy_match(content);
    let fuzzy_old = normalize_for_fuzzy_match(old_text);
    if fuzzy_old.is_empty() {
        return 0;
    }
    fuzzy_content.split(&fuzzy_old).count().saturating_sub(1)
}

pub fn apply_edits_to_normalized_content(
    normalized_content: &str,
    edits: &[TextEdit],
    display_path: &str,
) -> Result<EditOutcome, EditError> {
    let normalized_edits: Vec<TextEdit> = edits
        .iter()
        .map(|edit| TextEdit {
            old_text: normalize_to_lf(&edit.old_text),
            new_text: normalize_to_lf(&edit.new_text),
        })
        .collect();
    for (index, edit) in normalized_edits.iter().enumerate() {
        if edit.old_text.is_empty() {
            return Err(EditError::new(if normalized_edits.len() == 1 {
                format!("oldText must not be empty in {display_path}.")
            } else {
                format!("edits[{index}].oldText must not be empty in {display_path}.")
            }));
        }
    }

    let initial: Vec<MatchResult> = normalized_edits
        .iter()
        .map(|edit| fuzzy_find(normalized_content, &edit.old_text))
        .collect();
    let used_fuzzy = initial.iter().any(|m| m.used_fuzzy);
    let replacement_base = if used_fuzzy {
        normalize_for_fuzzy_match(normalized_content)
    } else {
        normalized_content.to_string()
    };

    let mut matched = Vec::new();
    for (index, edit) in normalized_edits.iter().enumerate() {
        let found = fuzzy_find(&replacement_base, &edit.old_text);
        if !found.found {
            return Err(EditError::new(if normalized_edits.len() == 1 {
                format!(
                    "Could not find the exact text in {display_path}. The old text must match exactly including all whitespace and newlines."
                )
            } else {
                format!(
                    "Could not find edits[{index}] in {display_path}. The oldText must match exactly including all whitespace and newlines."
                )
            }));
        }
        let count = occurrences(&replacement_base, &edit.old_text);
        if count > 1 {
            return Err(EditError::new(if normalized_edits.len() == 1 {
                format!(
                    "Found {count} occurrences of the text in {display_path}. The text must be unique. Please provide more context to make it unique."
                )
            } else {
                format!(
                    "Found {count} occurrences of edits[{index}] in {display_path}. Each oldText must be unique. Please provide more context to make it unique."
                )
            }));
        }
        matched.push(Replacement {
            edit_index: index,
            match_index: found.index,
            match_length: found.match_length,
            new_text: edit.new_text.clone(),
        });
    }
    matched.sort_by_key(|r| r.match_index);
    for pair in matched.windows(2) {
        let previous = &pair[0];
        let current = &pair[1];
        if previous.match_index + previous.match_length > current.match_index {
            return Err(EditError::new(format!(
                "edits[{}] and edits[{}] overlap in {display_path}. Merge them into one edit or target disjoint regions.",
                previous.edit_index, current.edit_index
            )));
        }
    }

    let replacements = if used_fuzzy {
        widen_replacements_to_lines(normalized_content, &replacement_base, &matched)?
    } else {
        matched
    };
    let new_content = apply_replacements(normalized_content, &replacements, 0);
    if new_content == normalized_content {
        return Err(EditError::new(if normalized_edits.len() == 1 {
            format!(
                "No changes made to {display_path}. The replacement produced identical content. This might indicate an issue with special characters or the text not existing as expected."
            )
        } else {
            format!(
                "No changes made to {display_path}. The replacements produced identical content."
            )
        }));
    }

    Ok(EditOutcome {
        base_content: normalized_content.to_string(),
        new_content,
        replacements,
    })
}

pub fn preview_edits(
    normalized_content: &str,
    edits: &[TextEdit],
    display_path: &str,
) -> Result<(EditOutcome, DisplayDiff), EditError> {
    let outcome = apply_edits_to_normalized_content(normalized_content, edits, display_path)?;
    let diff = generate_edit_diff(
        &outcome.base_content,
        &outcome.new_content,
        &outcome.replacements,
    );
    Ok((outcome, diff))
}
