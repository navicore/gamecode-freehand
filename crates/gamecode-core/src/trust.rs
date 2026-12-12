use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::session::normalize_dir;
use crate::transcript::atomic_write;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct TrustDisk {
    #[serde(default)]
    trusted: BTreeMap<String, bool>,
}

/// Persisted folder-trust decisions (`~/.local/share/gamecode/trust.json`).
/// Never reads repository config or invokes `git`.
#[derive(Debug, Clone)]
pub struct TrustStore {
    path: PathBuf,
    data: TrustDisk,
}

impl TrustStore {
    pub fn load(path: &Path) -> Result<Self, CoreError> {
        let data = match fs::read(path) {
            Ok(raw) => serde_json::from_slice::<TrustDisk>(&raw).unwrap_or_default(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => TrustDisk::default(),
            Err(e) => return Err(e.into()),
        };
        Ok(Self {
            path: path.to_path_buf(),
            data,
        })
    }

    pub fn is_trusted(&self, cwd: &Path) -> bool {
        let key = project_key(cwd);
        self.data
            .trusted
            .get(&key.display().to_string())
            .copied()
            .unwrap_or(false)
    }

    pub fn set_trusted(&mut self, cwd: &Path, trusted: bool) -> Result<PathBuf, CoreError> {
        let key = project_key(cwd);
        self.data.trusted.insert(key.display().to_string(), trusted);
        self.save()?;
        Ok(key)
    }

    pub fn remove(&mut self, cwd: &Path) -> Result<(PathBuf, bool), CoreError> {
        let key = project_key(cwd);
        let removed = self
            .data
            .trusted
            .remove(&key.display().to_string())
            .is_some();
        if removed {
            self.save()?;
        }
        Ok((key, removed))
    }

    pub fn list(&self) -> Vec<(PathBuf, bool)> {
        self.data
            .trusted
            .iter()
            .map(|(k, &v)| (PathBuf::from(k), v))
            .collect()
    }

    fn save(&self) -> Result<(), CoreError> {
        let bytes = serde_json::to_vec_pretty(&self.data)?;
        atomic_write(&self.path, &bytes)
    }
}

/// Locate the nearest enclosing directory containing `.git` (directory or file for worktrees)
/// purely via filesystem ancestry so untrusted `.git/config` files are never executed.
pub fn git_root(cwd: &Path) -> Option<PathBuf> {
    let start = normalize_dir(cwd);
    for dir in start.ancestors() {
        if dir.join(".git").exists() {
            return Some(dir.to_path_buf());
        }
    }
    None
}

/// Canonical project boundary used as the trust key: `git_root(cwd)` if present, else `cwd`.
pub fn project_key(cwd: &Path) -> PathBuf {
    git_root(cwd).unwrap_or_else(|| normalize_dir(cwd))
}
