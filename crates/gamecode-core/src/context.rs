use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::Local;

use crate::addons::AddonRegistry;
use crate::config::{Config, Paths};
use crate::session::normalize_dir;
use crate::trust::git_root;

const MAX_INSTRUCTION_CHARS: usize = 40_000;
const MAX_FRONTMATTER_BYTES: usize = 8_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
    pub model_invocation: bool,
}

/// Build the `<context>` block prepended once to the first user message of a new session.
/// Repository instructions (`AGENTS.md`/`CLAUDE.md`) and project skills are included
/// *only* when `trusted` is true.
pub fn build_context_block(paths: &Paths, config: &Config, cwd: &Path, trusted: bool) -> String {
    let mut parts = vec![format!(
        "<environment>\n{}\n</environment>",
        format_environment(cwd, trusted)
    )];

    if let Some(user_agents) = user_instructions_file(paths)
        && let Ok(text) = fs::read_to_string(&user_agents)
    {
        let body = clip_instructions(&text, &user_agents);
        if !body.is_empty() {
            parts.push(format!(
                "<user_instructions path=\"{}\">\n{body}\n</user_instructions>",
                user_agents.display()
            ));
        }
    }

    if trusted {
        for file in project_instruction_files(cwd) {
            if let Ok(text) = fs::read_to_string(&file) {
                let body = clip_instructions(&text, &file);
                if !body.is_empty() {
                    parts.push(format!(
                        "<project_instructions path=\"{}\">\n{body}\n</project_instructions>",
                        file.display()
                    ));
                }
            }
        }
    }

    let skills: Vec<SkillInfo> = discover_skills(paths, config, cwd, trusted)
        .into_iter()
        .filter(|s| s.model_invocation)
        .collect();
    if !skills.is_empty() {
        let rows: Vec<String> = skills
            .iter()
            .map(|s| format!("- {}: {} ({})", s.name, s.description, s.path.display()))
            .collect();
        parts.push(format!(
            "<skills>\nInstructions kept for particular kinds of task, one file each. \
             Read a file when your task matches its description.\n{}\n</skills>",
            rows.join("\n")
        ));
    }

    let addons = AddonRegistry::discover(paths, config);
    if !addons.is_empty() {
        let names = addons.names().join(", ");
        parts.push(format!(
            "<addons>\nInstalled CLI add-ons available in codemode (`await api()` for schemas): {names}\n</addons>"
        ));
    }

    if !config.mcp_servers.is_empty() {
        let names: Vec<&str> = config.mcp_servers.keys().map(String::as_str).collect();
        parts.push(format!(
            "<mcp_servers>\nConfigured MCP servers mounted as codemode namespaces \
             (`await api(\"<name>\")` for tool schemas, `await tools.<name>.<tool>(args)` to call) \
             and callable from bash via `gc mcp tools/call`: {}\n</mcp_servers>",
            names.join(", ")
        ));
    }

    format!("<context>\n{}\n</context>\n\n", parts.join("\n"))
}

pub fn user_instructions_file(paths: &Paths) -> Option<PathBuf> {
    let p = paths.config_dir.join("AGENTS.md");
    p.is_file().then_some(p)
}

/// Walk from `git_root(cwd)` (or `cwd`) down to `cwd`, collecting `AGENTS.md` (or `CLAUDE.md`
/// when a directory has no `AGENTS.md`).
pub fn project_instruction_files(cwd: &Path) -> Vec<PathBuf> {
    let cwd_norm = normalize_dir(cwd);
    let root = git_root(&cwd_norm).unwrap_or_else(|| cwd_norm.clone());

    let mut dirs = Vec::new();
    let mut cur = cwd_norm.as_path();
    loop {
        dirs.push(cur.to_path_buf());
        if cur == root {
            break;
        }
        let Some(parent) = cur.parent() else { break };
        cur = parent;
    }
    dirs.reverse();

    let mut out = Vec::new();
    for dir in dirs {
        let agents = dir.join("AGENTS.md");
        if agents.is_file() {
            out.push(agents);
        } else {
            let claude = dir.join("CLAUDE.md");
            if claude.is_file() {
                out.push(claude);
            }
        }
    }
    out
}

/// Discover Agent Skills (`*/SKILL.md`). Later directories override earlier ones by skill `name`.
pub fn discover_skills(
    paths: &Paths,
    config: &Config,
    cwd: &Path,
    trusted: bool,
) -> Vec<SkillInfo> {
    let mut dirs = vec![paths.config_dir.join("skills")];
    for extra in &config.skill_dirs {
        dirs.push(expand_tilde(extra));
    }

    if trusted {
        let cwd_norm = normalize_dir(cwd);
        let mut bases = Vec::new();
        if let Some(root) = git_root(&cwd_norm) {
            bases.push(root);
        }
        if !bases.contains(&cwd_norm) {
            bases.push(cwd_norm);
        }
        for base in bases {
            dirs.push(base.join(".agents").join("skills"));
            dirs.push(base.join(".gamecode").join("skills"));
        }
    }

    let mut by_name: BTreeMap<String, SkillInfo> = BTreeMap::new();
    for root in dirs {
        for skill_file in sorted_skill_files(&root) {
            if let Some(info) = load_skill_file(&skill_file) {
                by_name.insert(info.name.clone(), info);
            }
        }
    }
    by_name.into_values().collect()
}

pub fn parse_frontmatter(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        return out;
    }
    let mut current_key: Option<String> = None;
    for line in lines {
        if line.trim() == "---" {
            break;
        }
        if let Some(ref key) = current_key
            && (line.starts_with(' ') || line.starts_with('\t'))
        {
            let extra = line.trim();
            if !extra.is_empty()
                && let Some(val) = out.get_mut(key)
            {
                if !val.is_empty() {
                    val.push(' ');
                }
                val.push_str(extra);
            }
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let raw_val = v.trim();
            let cleaned = if raw_val == "|" || raw_val == ">" {
                String::new()
            } else {
                raw_val.trim_matches('"').trim_matches('\'').to_string()
            };
            out.insert(key.clone(), cleaned);
            current_key = Some(key);
        }
    }
    out
}

fn load_skill_file(path: &Path) -> Option<SkillInfo> {
    let raw = fs::read(path).ok()?;
    let slice = &raw[..raw.len().min(MAX_FRONTMATTER_BYTES)];
    let text = String::from_utf8_lossy(slice);
    let meta = parse_frontmatter(&text);
    let fallback_name = path.parent()?.file_name()?.to_string_lossy().to_string();
    let name = meta
        .get("name")
        .filter(|s| !s.trim().is_empty())
        .cloned()
        .unwrap_or(fallback_name);
    let desc: String = meta
        .get("description")
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .unwrap_or_default()
        .chars()
        .take(500)
        .collect();
    let disabled = meta
        .get("disable-model-invocation")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "true" | "yes" | "1"))
        .unwrap_or(false);
    Some(SkillInfo {
        name,
        description: desc,
        path: path.to_path_buf(),
        model_invocation: !disabled,
    })
}

fn sorted_skill_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path().join("SKILL.md"))
        .filter(|p| p.is_file())
        .collect();
    files.sort();
    files
}

fn format_environment(cwd: &Path, trusted: bool) -> String {
    let cwd_norm = normalize_dir(cwd);
    let shell = env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
    let date = Local::now().format("%Y-%m-%d").to_string();
    let mut lines = vec![
        format!("cwd: {}", cwd_norm.display()),
        format!("os: {} ({})", env::consts::OS, env::consts::ARCH),
        format!("shell: {shell}"),
        format!("date: {date}"),
        format!("trusted: {trusted}"),
    ];
    if let Some(root) = git_root(&cwd_norm) {
        lines.push(format!("git_root: {}", root.display()));
    }
    lines.join("\n")
}

fn clip_instructions(text: &str, path: &Path) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= MAX_INSTRUCTION_CHARS {
        return trimmed.to_string();
    }
    let prefix: String = trimmed.chars().take(MAX_INSTRUCTION_CHARS).collect();
    format!("{prefix}\n…[truncated; full file: {}]", path.display())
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
