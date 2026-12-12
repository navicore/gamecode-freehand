use std::fs;
use std::path::PathBuf;

use serde_json::Value;

use crate::transcript::atomic_write;

/// Session-scoped JSON key-value store persisted under `<session>/.state/store/`.
#[derive(Debug, Clone)]
pub struct SessionStore {
    root: PathBuf,
}

impl SessionStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn set(&self, key: &str, value: &Value) -> Result<(), String> {
        let path = self.key_path(key)?;
        let bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
        atomic_write(&path, &bytes).map_err(|e| e.to_string())
    }

    pub fn get(&self, key: &str) -> Result<Option<Value>, String> {
        let path = self.key_path(key)?;
        match fs::read(&path) {
            Ok(raw) => serde_json::from_slice(&raw)
                .map(Some)
                .map_err(|e| format!("corrupt stored value for '{key}': {e}")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn key_path(&self, key: &str) -> Result<PathBuf, String> {
        if key.is_empty() || key.len() > 128 {
            return Err("store key must be 1..=128 characters".into());
        }
        if !key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
            || key.starts_with('.')
            || key.contains("..")
        {
            return Err(format!(
                "invalid store key '{key}': use only [A-Za-z0-9._-] without leading dot or '..'"
            ));
        }
        Ok(self.root.join(format!("{key}.json")))
    }
}
