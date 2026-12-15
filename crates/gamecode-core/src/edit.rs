use std::fs;
use std::path::{Path, PathBuf};

use gamecode_edit::{
    DisplayDiff, EditOutcome, TextEdit, apply_replacements_to_original, normalize_to_lf,
    preview_edits,
};
use serde::Deserialize;

use crate::transcript::atomic_write;

#[derive(Debug, Clone)]
pub struct EditArgs {
    pub path: String,
    pub edits: Vec<TextEdit>,
}

pub struct EditPreview {
    pub path: String,
    pub diff: Option<DisplayDiff>,
    pub error: Option<String>,
    absolute_path: PathBuf,
    bom: String,
    original_content: String,
    normalized_content: String,
    outcome: Option<EditOutcome>,
}

#[derive(Deserialize)]
struct RawEditArgs {
    #[serde(alias = "file_path")]
    path: String,
    #[serde(default, rename = "oldText")]
    old_text: Option<String>,
    #[serde(default, rename = "newText")]
    new_text: Option<String>,
    #[serde(default)]
    edits: Option<Vec<TextEdit>>,
}

pub fn parse_args(raw_json: &str) -> Result<EditArgs, String> {
    let raw: RawEditArgs = serde_json::from_str(raw_json)
        .map_err(|e| format!("edit: arguments are not valid JSON ({e})"))?;
    if raw.path.trim().is_empty() {
        return Err("edit: path must not be empty".into());
    }
    let edits = match (raw.edits, raw.old_text, raw.new_text) {
        (Some(edits), None, None) if !edits.is_empty() => edits,
        (None, Some(old_text), Some(new_text)) => vec![TextEdit { old_text, new_text }],
        (Some(_), _, _) => {
            return Err("edit: edits must not be empty".into());
        }
        _ => {
            return Err(
                "edit: provide either edits: [{oldText,newText}] or oldText and newText".into(),
            );
        }
    };
    Ok(EditArgs {
        path: raw.path,
        edits,
    })
}

pub fn preview(workdir: &Path, args: &EditArgs) -> EditPreview {
    let absolute_path = if Path::new(&args.path).is_absolute() {
        PathBuf::from(&args.path)
    } else {
        workdir.join(&args.path)
    };
    let original_content = match fs::read_to_string(&absolute_path) {
        Ok(content) => content,
        Err(err) => {
            return EditPreview {
                path: args.path.clone(),
                diff: None,
                error: Some(format!(
                    "Could not edit file: {}. {err}.",
                    absolute_path.display()
                )),
                absolute_path,
                bom: String::new(),
                original_content: String::new(),
                normalized_content: String::new(),
                outcome: None,
            };
        }
    };
    let (bom, content) = match original_content.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}".to_string(), rest.to_string()),
        None => (String::new(), original_content.clone()),
    };
    let normalized_content = normalize_to_lf(&content);
    match preview_edits(&normalized_content, &args.edits, &args.path) {
        Ok((outcome, diff)) => EditPreview {
            path: args.path.clone(),
            diff: Some(diff),
            error: None,
            absolute_path,
            bom,
            original_content,
            normalized_content,
            outcome: Some(outcome),
        },
        Err(err) => EditPreview {
            path: args.path.clone(),
            diff: None,
            error: Some(err.message),
            absolute_path,
            bom,
            original_content,
            normalized_content,
            outcome: None,
        },
    }
}

pub fn execute(preview: EditPreview) -> Result<DisplayDiff, String> {
    if let Some(error) = preview.error {
        return Err(error);
    }
    let Some(outcome) = preview.outcome else {
        return Err("edit: no computed replacement".into());
    };
    let final_body = if preview.original_content == preview.normalized_content {
        outcome.new_content
    } else {
        apply_replacements_to_original(&preview.original_content, &outcome.replacements)
    };
    let final_content = format!("{}{}", preview.bom, final_body);
    atomic_write(&preview.absolute_path, final_content.as_bytes())
        .map_err(|e| format!("Could not write {}: {e}", preview.absolute_path.display()))?;
    preview
        .diff
        .ok_or_else(|| "edit: diff missing after write".into())
}
