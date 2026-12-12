mod lookup;

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::error::CoreError;
use crate::transcript::atomic_write;

pub use lookup::{
    SessionSummary, find_by_prefix, find_latest_for_cwd, list_sessions, normalize_dir,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Meta {
    pub session_id: String,
    pub profile: String,
    pub model: String,
    pub workdir: PathBuf,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub turn: u32,
    pub bash_calls: u32,
    pub input_tokens: u64,
    pub cached_tokens: u64,
    pub output_tokens: u64,
    pub last_context_tokens: u64,
    pub cost_usd: f64,
    pub cost_known: bool,
    pub elapsed_s: f64,
    pub transcript_sha: String,
    pub transcript_edit_pending: bool,
    pub status: String,
}

struct SessionLock {
    file: File,
}

impl Drop for SessionLock {
    fn drop(&mut self) {
        // Explicit unlock guarantees immediate release even if another thread is mid-fork/exec.
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

impl SessionLock {
    fn acquire(lock_path: &Path, session_id: &str) -> Result<Self, CoreError> {
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(lock_path)?;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::WouldBlock {
                return Err(CoreError::SessionBusy(session_id.to_string()));
            }
            return Err(CoreError::Io(err));
        }
        Ok(Self { file })
    }
}

pub struct SessionDir {
    pub root: PathBuf,
    pub trace_dir: PathBuf,
    pub meta: Meta,
    trace_seq: u32,
    _lock: SessionLock,
}

impl SessionDir {
    pub fn create(
        sessions_root: &Path,
        traces_root: &Path,
        profile: &str,
        model: &str,
        workdir: &Path,
        prompt_template: &str,
    ) -> Result<Self, CoreError> {
        let workdir = normalize_dir(workdir);
        let now = Utc::now();
        let session_id = make_session_id(now, &workdir);
        let root = sessions_root.join(&session_id);
        let trace_dir = traces_root.join(&session_id);
        fs::create_dir_all(root.join("outputs"))?;
        fs::create_dir_all(root.join(".state"))?;
        fs::create_dir_all(&trace_dir)?;

        let lock = SessionLock::acquire(&root.join(".state").join("session.lock"), &session_id)?;
        let rendered_prompt = prompt_template.replace(
            "{transcript_path}",
            &root.join("transcript.json").display().to_string(),
        );
        fs::write(root.join("prompt.md"), rendered_prompt)?;

        let meta = Meta {
            session_id,
            profile: profile.to_string(),
            model: model.to_string(),
            workdir,
            created_at: now,
            updated_at: now,
            turn: 0,
            bash_calls: 0,
            input_tokens: 0,
            cached_tokens: 0,
            output_tokens: 0,
            last_context_tokens: 0,
            cost_usd: 0.0,
            cost_known: true,
            elapsed_s: 0.0,
            transcript_sha: String::new(),
            transcript_edit_pending: false,
            status: "running".to_string(),
        };
        let mut session = Self {
            root,
            trace_dir,
            meta,
            trace_seq: 0,
            _lock: lock,
        };
        session.save_meta()?;
        Ok(session)
    }

    pub fn open(sessions_root: &Path, traces_root: &Path, id: &str) -> Result<Self, CoreError> {
        let root = sessions_root.join(id);
        if !root.is_dir() {
            return Err(CoreError::SessionNotFound(id.to_string()));
        }
        let lock = SessionLock::acquire(&root.join(".state").join("session.lock"), id)?;
        let meta: Meta = serde_json::from_slice(&fs::read(root.join("meta.json"))?)?;
        let trace_dir = traces_root.join(&meta.session_id);
        fs::create_dir_all(&trace_dir)?;
        let trace_seq = fs::read_dir(&trace_dir)
            .map(|rd| rd.count() as u32)
            .unwrap_or(0);
        Ok(Self {
            root,
            trace_dir,
            meta,
            trace_seq,
            _lock: lock,
        })
    }

    pub fn transcript_path(&self) -> PathBuf {
        self.root.join("transcript.json")
    }

    pub fn last_good_path(&self) -> PathBuf {
        self.root.join(".state").join("transcript.last_good.json")
    }

    pub fn output_path(&self, turn: u32, call_idx: usize) -> PathBuf {
        self.root
            .join("outputs")
            .join(format!("t{turn:03}_c{call_idx}.txt"))
    }

    pub fn read_prompt(&self) -> Result<String, CoreError> {
        Ok(fs::read_to_string(self.root.join("prompt.md"))?)
    }

    pub fn save_meta(&mut self) -> Result<(), CoreError> {
        self.meta.updated_at = Utc::now();
        let bytes = serde_json::to_vec_pretty(&self.meta)?;
        atomic_write(&self.root.join("meta.json"), &bytes)
    }

    pub fn append_journal(
        &self,
        kind: &str,
        mut fields: Map<String, Value>,
    ) -> Result<(), CoreError> {
        fields.insert("ts".into(), Value::String(Utc::now().to_rfc3339()));
        fields.insert("kind".into(), Value::String(kind.to_string()));
        let mut line = serde_json::to_string(&Value::Object(fields))?;
        line.push('\n');
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.root.join("journal.jsonl"))?;
        f.write_all(line.as_bytes())?;
        Ok(())
    }

    pub fn next_trace_seq(&mut self) -> u32 {
        self.trace_seq += 1;
        self.trace_seq
    }

    pub fn write_trace(&self, name: &str, value: &Value) -> Result<(), CoreError> {
        let bytes = serde_json::to_vec_pretty(value)?;
        atomic_write(&self.trace_dir.join(name), &bytes)
    }
}

fn make_session_id(now: DateTime<Utc>, workdir: &Path) -> String {
    let mut hasher = Sha256::new();
    hasher.update(now.timestamp_nanos_opt().unwrap_or_default().to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());
    hasher.update(workdir.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    format!(
        "{}-{:02x}{:02x}{:02x}",
        now.format("%Y%m%d-%H%M%S"),
        digest[0],
        digest[1],
        digest[2],
    )
}
