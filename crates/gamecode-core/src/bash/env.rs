use std::collections::BTreeMap;
use std::path::Path;

use crate::config::{InheritMode, ShellEnvPolicy};

const CORE_ENV: &[&str] = &[
    "HOME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "LOGNAME",
    "PATH",
    "SHELL",
    "TERM",
    "TMPDIR",
    "USER",
    "TZ",
    "GAMECODE_HOME",
    "GAMECODE_SESSION",
];
const DEFAULT_EXCLUDES: &[&str] = &["*KEY*", "*SECRET*", "*TOKEN*"];

pub fn filter_env(
    env_in: &BTreeMap<String, String>,
    policy: &ShellEnvPolicy,
    session_dir: &Path,
) -> BTreeMap<String, String> {
    let mut out: BTreeMap<String, String> = match policy.inherit {
        InheritMode::None => BTreeMap::new(),
        InheritMode::Core => env_in
            .iter()
            .filter(|(k, _)| CORE_ENV.contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        InheritMode::All => env_in.clone(),
    };

    let mut excludes: Vec<String> = Vec::new();
    if !policy.ignore_default_excludes {
        excludes.extend(DEFAULT_EXCLUDES.iter().map(|s| (*s).to_string()));
    }
    excludes.extend(policy.exclude.iter().cloned());

    if !excludes.is_empty() {
        out.retain(|k, _| !excludes.iter().any(|pat| glob_match_ci(pat, k)));
    }
    if !policy.include_only.is_empty() {
        out.retain(|k, _| policy.include_only.iter().any(|pat| glob_match_ci(pat, k)));
    }
    for (k, v) in &policy.set {
        out.insert(k.clone(), v.clone());
    }
    out.insert(
        "GAMECODE_SESSION".to_string(),
        session_dir.display().to_string(),
    );
    out
}

pub fn truncate_middle(text: &str, max_chars: usize, full_path: &Path) -> String {
    let total = text.chars().count();
    if total <= max_chars || max_chars < 64 {
        return text.to_string();
    }
    let keep_head = max_chars / 2;
    let keep_tail = max_chars - keep_head;
    let omitted = total - keep_head - keep_tail;
    let head_end = text
        .char_indices()
        .nth(keep_head)
        .map(|(i, _)| i)
        .unwrap_or(text.len());
    let tail_start = text
        .char_indices()
        .nth(total - keep_tail)
        .map(|(i, _)| i)
        .unwrap_or(0);
    format!(
        "{}\n…[{omitted} chars omitted; full output: {}]…\n{}",
        &text[..head_end],
        full_path.display(),
        &text[tail_start..]
    )
}

fn glob_match_ci(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_ascii_uppercase().chars().collect();
    let t: Vec<char> = text.to_ascii_uppercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}
