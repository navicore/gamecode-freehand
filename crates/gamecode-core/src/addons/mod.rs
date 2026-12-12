pub mod protocol;

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

use crate::config::{Config, Paths};

pub use protocol::{AddonDescriptor, ToolSpec};

const DESCRIBE_TIMEOUT_S: u64 = 5;

#[derive(Debug, Clone)]
pub struct AddonEntry {
    pub name: String,
    pub path: PathBuf,
}

/// Discovers user-configured CLI add-ons and lazily caches their `--describe` metadata.
#[derive(Clone, Default)]
pub struct AddonRegistry {
    entries: BTreeMap<String, PathBuf>,
    descriptors: Arc<RwLock<BTreeMap<String, AddonDescriptor>>>,
}

impl AddonRegistry {
    pub fn discover(paths: &Paths, config: &Config) -> Self {
        let mut dirs = vec![paths.addons_dir.clone()];
        for extra in &config.addon_dirs {
            dirs.push(expand_tilde(extra));
        }
        Self::from_dirs(&dirs)
    }

    pub fn from_dirs(dirs: &[PathBuf]) -> Self {
        let mut entries = BTreeMap::new();
        for dir in dirs {
            let Ok(rd) = fs::read_dir(dir) else { continue };
            let mut found: Vec<PathBuf> = rd
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| is_executable_addon(p))
                .collect();
            found.sort();
            for exe in found {
                if let Some(stem) = exe.file_name().and_then(|s| s.to_str()) {
                    entries.insert(stem.to_string(), exe);
                }
            }
        }
        Self {
            entries,
            descriptors: Arc::new(RwLock::new(BTreeMap::new())),
        }
    }

    pub fn list_entries(&self) -> Vec<AddonEntry> {
        self.entries
            .iter()
            .map(|(name, path)| AddonEntry {
                name: name.clone(),
                path: path.clone(),
            })
            .collect()
    }

    pub fn names(&self) -> Vec<String> {
        self.entries.keys().cloned().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub async fn describe(
        &self,
        name: &str,
        cancel: CancellationToken,
    ) -> Result<AddonDescriptor, String> {
        if let Some(cached) = self.descriptors.read().await.get(name).cloned() {
            return Ok(cached);
        }
        let exe = self
            .entries
            .get(name)
            .ok_or_else(|| format!("unknown add-on '{name}'"))?;
        let desc =
            protocol::describe_executable(exe, Duration::from_secs(DESCRIBE_TIMEOUT_S), cancel)
                .await?;
        self.descriptors
            .write()
            .await
            .insert(name.to_string(), desc.clone());
        Ok(desc)
    }

    pub async fn describe_all(
        &self,
        cancel: CancellationToken,
    ) -> Vec<(String, Result<AddonDescriptor, String>)> {
        let mut out = Vec::with_capacity(self.entries.len());
        for name in self.entries.keys() {
            let res = self.describe(name, cancel.clone()).await;
            out.push((name.clone(), res));
        }
        out
    }

    pub async fn call(
        &self,
        target: &str,
        method: Option<&str>,
        args: Value,
        workdir: &Path,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<Value, String> {
        let exe = self
            .entries
            .get(target)
            .ok_or_else(|| format!("unknown add-on '{target}'"))?;
        protocol::invoke_executable(exe, method, args, workdir, timeout, cancel).await
    }
}

fn is_executable_addon(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    if name.starts_with('.') {
        return false;
    }
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    meta.is_file() && (meta.permissions().mode() & 0o111 != 0)
}

fn expand_tilde(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix("~/")
        && let Ok(home) = env::var("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    path.to_path_buf()
}
