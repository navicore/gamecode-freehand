use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::error::CoreError;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolCallFunction {
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type", default = "default_function_type")]
    pub kind: String,
    pub function: ToolCallFunction,
}

fn default_function_type() -> String {
    "function".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Message {
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_details: Option<Vec<Value>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Message {
    pub fn user(text: impl Into<String>) -> Self {
        Self {
            role: "user".to_string(),
            content: Some(Value::String(text.into())),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            reasoning_details: None,
            extra: Map::new(),
        }
    }

    pub fn tool_result(call_id: impl Into<String>, output: impl Into<String>) -> Self {
        Self {
            role: "tool".to_string(),
            content: Some(Value::String(output.into())),
            tool_calls: None,
            tool_call_id: Some(call_id.into()),
            reasoning_content: None,
            reasoning_details: None,
            extra: Map::new(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
enum DiskTranscript {
    Wrapped { items: Vec<Message> },
    Bare(Vec<Message>),
}

#[derive(Debug, Clone)]
pub enum EditCheck {
    Adopted {
        when: String,
        old_items: Vec<Message>,
        new_items: Vec<Message>,
        before: usize,
        after: usize,
        tail_len: usize,
    },
    ParseError(String),
}

pub struct Transcript {
    path: PathBuf,
    last_good_path: PathBuf,
    pub items: Vec<Message>,
    pub saved_sha: String,
    pub saved_len: usize,
    pub edit_pending: bool,
}

impl Transcript {
    pub fn new(path: PathBuf, last_good_path: PathBuf) -> Self {
        Self {
            path,
            last_good_path,
            items: Vec::new(),
            saved_sha: String::new(),
            saved_len: 0,
            edit_pending: false,
        }
    }

    pub fn load_existing(
        path: PathBuf,
        last_good_path: PathBuf,
        meta_sha: String,
        edit_pending: bool,
    ) -> Result<Self, CoreError> {
        let raw = fs::read(&path)?;
        let items = parse_disk_items(&raw).map_err(CoreError::Config)?;
        let disk_sha = sha256_hex(&raw);
        let saved_sha = if meta_sha.is_empty() {
            disk_sha
        } else {
            meta_sha
        };
        let saved_len = items.len();
        Ok(Self {
            path,
            last_good_path,
            items,
            saved_sha,
            saved_len,
            edit_pending,
        })
    }

    pub fn save(&mut self, good: bool) -> Result<(), CoreError> {
        let payload = serde_json::json!({ "items": &self.items });
        let bytes = serde_json::to_vec_pretty(&payload)?;
        atomic_write(&self.path, &bytes)?;
        self.saved_sha = sha256_hex(&bytes);
        self.saved_len = self.items.len();
        if good && !self.edit_pending {
            atomic_write(&self.last_good_path, &bytes)?;
        }
        Ok(())
    }

    pub fn reload_if_edited(&mut self, when: &str) -> Result<Option<EditCheck>, CoreError> {
        let raw = match fs::read(&self.path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let disk_sha = sha256_hex(&raw);
        if disk_sha == self.saved_sha {
            return Ok(None);
        }
        let before = self.saved_len.min(self.items.len());
        match parse_disk_items(&raw) {
            Err(err) => {
                self.saved_sha = disk_sha;
                Ok(Some(EditCheck::ParseError(err)))
            }
            Ok(edited) => {
                let old_items = self.items[..before].to_vec();
                let tail = self.items[before..].to_vec();
                let tail_len = tail.len();
                let after = edited.len();
                let new_items = edited.clone();
                self.items = edited;
                self.items.extend(tail);
                self.saved_sha = disk_sha;
                self.edit_pending = true;
                Ok(Some(EditCheck::Adopted {
                    when: when.to_string(),
                    old_items,
                    new_items,
                    before,
                    after,
                    tail_len,
                }))
            }
        }
    }

    pub fn revert_to_last_good(&mut self) -> Result<bool, CoreError> {
        if !self.last_good_path.is_file() {
            return Ok(false);
        }
        let raw = fs::read(&self.last_good_path)?;
        let items = parse_disk_items(&raw).map_err(CoreError::Config)?;
        self.items = items;
        self.edit_pending = false;
        self.save(true)?;
        Ok(true)
    }

    /// Insert synthetic tool results for any assistant `tool_calls` missing a paired tool message.
    pub fn repair_unpaired_tool_calls(&mut self) -> usize {
        let answered: HashSet<String> = self
            .items
            .iter()
            .filter(|m| m.role == "tool")
            .filter_map(|m| m.tool_call_id.clone())
            .collect();

        let mut repaired = 0usize;
        let mut rebuilt = Vec::with_capacity(self.items.len());
        for msg in self.items.drain(..) {
            let missing: Vec<String> = msg
                .tool_calls
                .as_ref()
                .map(|calls| {
                    calls
                        .iter()
                        .filter(|c| !answered.contains(&c.id))
                        .map(|c| c.id.clone())
                        .collect()
                })
                .unwrap_or_default();
            rebuilt.push(msg);
            for call_id in missing {
                rebuilt.push(Message::tool_result(
                    call_id,
                    "[harness] missing tool result (repaired)",
                ));
                repaired += 1;
            }
        }
        self.items = rebuilt;
        repaired
    }
}

fn parse_disk_items(raw: &[u8]) -> Result<Vec<Message>, String> {
    match serde_json::from_slice::<DiskTranscript>(raw) {
        Ok(DiskTranscript::Wrapped { items }) | Ok(DiskTranscript::Bare(items)) => Ok(items),
        Err(e) => Err(format!("expected {{\"items\": [{{...}}]}}: {e}")),
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), CoreError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)?;
    Ok(())
}
