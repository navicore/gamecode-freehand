use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};

use crate::error::CoreError;
use crate::session::Meta;

#[derive(Debug, Clone)]
pub struct SessionSummary {
    pub session_id: String,
    pub profile: String,
    pub model: String,
    pub workdir: PathBuf,
    pub turn: u32,
    pub cost_usd: f64,
    pub cost_known: bool,
    pub status: String,
    pub updated_at: DateTime<Utc>,
}

pub fn find_latest_for_cwd(sessions_root: &Path, cwd: &Path) -> Result<String, CoreError> {
    let target = normalize_dir(cwd);
    let mut matches = list_sessions(sessions_root, Some(&target))?;
    matches
        .drain(..)
        .next()
        .map(|s| s.session_id)
        .ok_or(CoreError::NoSessionForCwd(target))
}

pub fn find_by_prefix(sessions_root: &Path, prefix: &str) -> Result<String, CoreError> {
    let all = list_sessions(sessions_root, None)?;
    let hits: Vec<String> = all
        .into_iter()
        .filter(|s| s.session_id.starts_with(prefix))
        .map(|s| s.session_id)
        .collect();
    match hits.len() {
        0 => Err(CoreError::SessionNotFound(prefix.to_string())),
        1 => Ok(hits.into_iter().next().unwrap_or_default()),
        _ => Err(CoreError::AmbiguousSession(prefix.to_string())),
    }
}

pub fn list_sessions(
    sessions_root: &Path,
    cwd_filter: Option<&Path>,
) -> Result<Vec<SessionSummary>, CoreError> {
    if !sessions_root.is_dir() {
        return Ok(Vec::new());
    }
    let filter = cwd_filter.map(normalize_dir);
    let mut out = Vec::new();
    for entry in fs::read_dir(sessions_root)? {
        let path = entry?.path().join("meta.json");
        let Ok(raw) = fs::read(&path) else { continue };
        let Ok(meta) = serde_json::from_slice::<Meta>(&raw) else {
            continue;
        };
        if let Some(ref want) = filter
            && normalize_dir(&meta.workdir) != *want
        {
            continue;
        }
        out.push(SessionSummary {
            session_id: meta.session_id,
            profile: meta.profile,
            model: meta.model,
            workdir: meta.workdir,
            turn: meta.turn,
            cost_usd: meta.cost_usd,
            cost_known: meta.cost_known,
            status: meta.status,
            updated_at: meta.updated_at,
        });
    }
    out.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| b.session_id.cmp(&a.session_id))
    });
    Ok(out)
}

pub fn normalize_dir(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}
