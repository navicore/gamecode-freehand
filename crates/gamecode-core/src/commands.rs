use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::{Config, Paths};
use crate::context::parse_frontmatter;
use crate::session::normalize_dir;
use crate::trust::git_root;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserCommand {
    pub name: String,
    pub description: String,
    pub body: String,
    pub path: PathBuf,
}

/// Discover Markdown slash commands (`*.md`) from `~/.config/gamecode/commands/`,
/// `config.command_dirs` (e.g. `~/git/navicore/myspec/commands`), and—only when the
/// folder is trusted—`<git_root>/.gamecode/commands/` and `<cwd>/.gamecode/commands/`.
/// Later directories override earlier ones by command name.
pub fn discover_commands(
    paths: &Paths,
    config: &Config,
    cwd: &Path,
    trusted: bool,
) -> Vec<UserCommand> {
    let mut dirs = vec![paths.commands_dir.clone()];
    for extra in &config.command_dirs {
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
            dirs.push(base.join(".gamecode").join("commands"));
        }
    }

    let mut by_name: BTreeMap<String, UserCommand> = BTreeMap::new();
    for dir in dirs {
        for md_file in sorted_md_files(&dir) {
            if let Some(cmd) = load_command_file(&md_file) {
                by_name.insert(cmd.name.clone(), cmd);
            }
        }
    }
    by_name.into_values().collect()
}

/// Expand a command template with user arguments (`$ARGUMENTS` substitution, or appended
/// when the template does not contain `$ARGUMENTS`).
pub fn expand_template(cmd: &UserCommand, args: &str) -> String {
    let trimmed_args = args.trim();
    if cmd.body.contains("$ARGUMENTS") {
        cmd.body.replace("$ARGUMENTS", trimmed_args)
    } else if trimmed_args.is_empty() {
        cmd.body.clone()
    } else {
        format!("{}\n\n{trimmed_args}", cmd.body)
    }
}

fn load_command_file(path: &Path) -> Option<UserCommand> {
    let raw = fs::read_to_string(path).ok()?;
    let stem = path.file_stem()?.to_str()?.trim();
    if stem.is_empty() || stem.starts_with('.') {
        return None;
    }
    let meta = parse_frontmatter(&raw);
    let description = meta
        .get("description")
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .unwrap_or_default();
    let body = strip_frontmatter(&raw).trim().to_string();
    if body.is_empty() {
        return None;
    }
    Some(UserCommand {
        name: stem.to_string(),
        description,
        body,
        path: path.to_path_buf(),
    })
}

fn strip_frontmatter(text: &str) -> &str {
    let mut lines = text.split_inclusive('\n');
    let Some(first) = lines.next() else {
        return text;
    };
    if first.trim() != "---" {
        return text;
    }
    let mut offset = first.len();
    for line in lines {
        offset += line.len();
        if line.trim() == "---" {
            return &text[offset..];
        }
    }
    text
}

fn sorted_md_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = rd
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("md"))
        .collect();
    files.sort();
    files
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
