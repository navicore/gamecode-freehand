use std::collections::BTreeMap;
use std::env;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const DEFAULT_TIMEOUT_S: u64 = 60;
const DEFAULT_IDLE_S: u64 = 300;
const MAX_UNIX_PATH_BYTES: usize = 95;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpServerSpec {
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default = "default_timeout_s")]
    pub timeout_s: u64,
    #[serde(default = "default_idle_s")]
    pub idle_s: u64,
}

impl McpServerSpec {
    pub fn is_stdio(&self) -> bool {
        self.command
            .as_deref()
            .is_some_and(|c| !c.trim().is_empty())
    }

    pub fn is_http(&self) -> bool {
        self.url.as_deref().is_some_and(|u| !u.trim().is_empty())
    }

    pub fn validate(&self, name: &str) -> Result<(), String> {
        match (self.is_stdio(), self.is_http()) {
            (true, false) | (false, true) => {}
            (true, true) => {
                return Err(format!(
                    "mcp_servers.{name} must set either 'command' or 'url', not both"
                ));
            }
            (false, false) => {
                return Err(format!(
                    "mcp_servers.{name} must set either 'command' (stdio) or 'url' (HTTP)"
                ));
            }
        }
        if self.timeout_s == 0 {
            return Err(format!("mcp_servers.{name}.timeout_s must be >= 1"));
        }
        Ok(())
    }

    pub fn summary(&self) -> String {
        if let Some(ref cmd) = self.command {
            if self.args.is_empty() {
                format!("stdio: {cmd}")
            } else {
                format!("stdio: {cmd} {}", self.args.join(" "))
            }
        } else if let Some(ref url) = self.url {
            format!("http: {url}")
        } else {
            "invalid".to_string()
        }
    }
}

/// Expand `${VAR}` references against the current process environment at call time
/// so secrets do not need to be hardcoded into `config.toml`.
pub fn expand_env_vars(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$'
            && i + 1 < bytes.len()
            && bytes[i + 1] == b'{'
            && let Some(rel_end) = input[i + 2..].find('}')
        {
            let var_name = &input[i + 2..i + 2 + rel_end];
            if !var_name.is_empty()
                && var_name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                if let Ok(val) = env::var(var_name) {
                    out.push_str(&val);
                }
                i += 2 + rel_end + 1;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub fn socket_path(mcp_dir: &Path, name: &str, spec: &McpServerSpec) -> PathBuf {
    let mut hasher = Sha256::new();
    hasher.update(name.as_bytes());
    if let Ok(raw) = serde_json::to_vec(spec) {
        hasher.update(&raw);
    }
    let digest = hasher.finalize();
    let hash: String = digest[..6].iter().map(|b| format!("{b:02x}")).collect();
    let safe_name: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(20)
        .collect();
    let candidate = mcp_dir.join(format!("{safe_name}-{hash}.sock"));
    if candidate.as_os_str().len() <= MAX_UNIX_PATH_BYTES {
        return candidate;
    }
    let uid = unsafe { libc::geteuid() };
    env::temp_dir()
        .join(format!("gc-mcp-{uid}"))
        .join(format!("{hash}.sock"))
}

fn default_timeout_s() -> u64 {
    DEFAULT_TIMEOUT_S
}

fn default_idle_s() -> u64 {
    DEFAULT_IDLE_S
}
