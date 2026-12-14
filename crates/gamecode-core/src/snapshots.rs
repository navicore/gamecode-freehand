use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::CoreError;
use crate::session::normalize_dir;
use crate::transcript::atomic_write;

const MAX_FILE_BYTES: u64 = 1_048_576;
const DEFAULT_EXCLUDES: &[&str] = &[
    ".git/",
    "target/",
    "node_modules/",
    ".venv/",
    "__pycache__/",
    ".cache/",
    "dist/",
    "build/",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotEntry {
    pub commit: String,
    pub label: String,
}

/// Non-invasive per-turn working-tree snapshots stored in a separate shadow git store
/// under `~/.local/share/gamecode/snapshots/`. Never mutates the repository's `.git`.
#[derive(Debug, Clone)]
pub struct Snapshots {
    shadow_git_dir: PathBuf,
    workdir: PathBuf,
    manifest_path: PathBuf,
}

impl Snapshots {
    pub fn new(snapshots_root: &Path, session_root: &Path, workdir: &Path) -> Self {
        let workdir = normalize_dir(workdir);
        let key = workdir_hash(&workdir);
        Self {
            shadow_git_dir: snapshots_root.join(format!("{key}.git")),
            workdir,
            manifest_path: session_root.join(".state").join("snapshots.json"),
        }
    }

    pub fn entries(&self) -> Vec<SnapshotEntry> {
        fs::read(&self.manifest_path)
            .ok()
            .and_then(|raw| serde_json::from_slice::<Vec<SnapshotEntry>>(&raw).ok())
            .unwrap_or_default()
    }

    pub fn checkpoint(&self, label: &str) -> Result<String, CoreError> {
        self.ensure_initialized()?;
        self.write_excludes()?;
        self.git(&["add", "-A", "--", "."])?;

        let has_head = self.git_ok(&["rev-parse", "--verify", "HEAD"]);
        let dirty = !self.git_ok(&["diff", "--cached", "--quiet"]);
        if !has_head || dirty {
            let msg = format!("gc snapshot: {label}");
            self.git(&["commit", "--allow-empty", "--no-verify", "-m", &msg])?;
        }
        let commit = self.git(&["rev-parse", "HEAD"])?.trim().to_string();

        let mut list = self.entries();
        list.push(SnapshotEntry {
            commit: commit.clone(),
            label: label.to_string(),
        });
        self.save_entries(&list)?;
        Ok(commit)
    }

    /// Return `(status, path)` pairs modified or added in `workdir` relative to the latest checkpoint.
    pub fn changed_since_last(&self) -> Result<Vec<(String, String)>, CoreError> {
        let list = self.entries();
        let Some(last) = list.last() else {
            return Ok(Vec::new());
        };
        self.diff_from(&last.commit)
    }

    /// Restore `workdir` to the most recent checkpoint and pop it from the session manifest.
    pub fn undo_last(&self) -> Result<Option<Vec<(String, String)>>, CoreError> {
        let mut list = self.entries();
        let Some(entry) = list.pop() else {
            return Ok(None);
        };
        let changes = self.diff_from(&entry.commit)?;
        let mut to_checkout = Vec::new();
        let mut to_remove = Vec::new();
        for (status, path) in &changes {
            if status == "A" {
                to_remove.push(path.clone());
            } else {
                to_checkout.push(path.clone());
            }
        }

        if !to_checkout.is_empty() {
            let mut args = vec!["checkout", &entry.commit, "--"];
            for p in &to_checkout {
                args.push(p.as_str());
            }
            self.git(&args)?;
        }
        for rel in to_remove {
            let full = self.workdir.join(&rel);
            if full.is_file() || full.is_symlink() {
                let _ = fs::remove_file(&full);
            } else if full.is_dir() {
                let _ = fs::remove_dir_all(&full);
            }
        }

        self.save_entries(&list)?;
        Ok(Some(changes))
    }

    fn diff_from(&self, commit: &str) -> Result<Vec<(String, String)>, CoreError> {
        self.ensure_initialized()?;
        self.write_excludes()?;
        self.git(&["add", "-A", "--", "."])?;
        let out = self.git(&["diff", "--cached", "--name-status", commit])?;
        let mut pairs = Vec::new();
        for line in out.lines() {
            let mut parts = line.splitn(2, '\t');
            if let (Some(st), Some(path)) = (parts.next(), parts.next()) {
                let code = st.chars().next().unwrap_or('M').to_string();
                pairs.push((code, path.to_string()));
            }
        }
        Ok(pairs)
    }

    fn ensure_initialized(&self) -> Result<(), CoreError> {
        if self.shadow_git_dir.join("HEAD").is_file() {
            return Ok(());
        }
        fs::create_dir_all(&self.shadow_git_dir)?;
        let out = Command::new("git")
            .args(["init", "--bare", "--quiet"])
            .arg(&self.shadow_git_dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output()?;
        if !out.status.success() {
            return Err(CoreError::Config(format!(
                "shadow git init failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Ok(())
    }

    fn write_excludes(&self) -> Result<(), CoreError> {
        let info_dir = self.shadow_git_dir.join("info");
        fs::create_dir_all(&info_dir)?;
        let mut lines: Vec<String> = DEFAULT_EXCLUDES.iter().map(|s| (*s).to_string()).collect();
        let mut large = Vec::new();
        collect_large_files(&self.workdir, &self.workdir, &mut large, 0);
        lines.extend(large);
        fs::write(info_dir.join("exclude"), lines.join("\n") + "\n")?;
        Ok(())
    }

    fn git(&self, args: &[&str]) -> Result<String, CoreError> {
        let out = self.git_cmd(args).output()?;
        if !out.status.success() {
            return Err(CoreError::Config(format!(
                "snapshot git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn git_ok(&self, args: &[&str]) -> bool {
        self.git_cmd(args)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    fn git_cmd(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new("git");
        cmd.arg("-c")
            .arg("core.hooksPath=/dev/null")
            .arg("-c")
            .arg("user.name=gc")
            .arg("-c")
            .arg("user.email=gc@local")
            .arg("-c")
            .arg("core.quotepath=false")
            .args(args)
            .current_dir(&self.workdir)
            .env("GIT_DIR", &self.shadow_git_dir)
            .env("GIT_WORK_TREE", &self.workdir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null");
        cmd
    }

    fn save_entries(&self, list: &[SnapshotEntry]) -> Result<(), CoreError> {
        let bytes = serde_json::to_vec_pretty(list)?;
        atomic_write(&self.manifest_path, &bytes)
    }
}

fn workdir_hash(workdir: &Path) -> String {
    let digest = Sha256::digest(workdir.to_string_lossy().as_bytes());
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

fn collect_large_files(root: &Path, dir: &Path, out: &mut Vec<String>, depth: usize) {
    if depth > 8 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    for entry in rd.filter_map(Result::ok) {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if matches!(
            name_str.as_ref(),
            ".git" | "target" | "node_modules" | ".venv" | "__pycache__" | ".cache"
        ) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            collect_large_files(root, &path, out, depth + 1);
        } else if meta.is_file()
            && meta.len() > MAX_FILE_BYTES
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.push(format!("/{}", rel.to_string_lossy()));
        }
    }
}
