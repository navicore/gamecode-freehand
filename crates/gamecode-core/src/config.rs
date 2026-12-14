use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::codemode::CodemodeConfig;
use crate::compaction::CompactionConfig;
use crate::error::CoreError;
use crate::hooks::HooksConfig;
use crate::mcp::McpServerSpec;
use crate::router::RouterConfig;

#[derive(Debug, Clone)]
pub struct Paths {
    pub config_dir: PathBuf,
    pub config_file: PathBuf,
    pub addons_dir: PathBuf,
    pub commands_dir: PathBuf,
    pub sessions_dir: PathBuf,
    pub traces_dir: PathBuf,
    pub trust_file: PathBuf,
    pub mcp_dir: PathBuf,
    pub snapshots_dir: PathBuf,
}

impl Paths {
    /// Resolve XDG paths (`~/.config/gamecode/config.toml` and `~/.local/share/gamecode/{sessions,traces}`),
    /// or place everything under `GAMECODE_HOME` when that variable is set.
    pub fn resolve() -> Result<Self, CoreError> {
        if let Ok(home) = env::var("GAMECODE_HOME")
            && !home.trim().is_empty()
        {
            return Ok(Self::under_root(PathBuf::from(home)));
        }

        let home = env::var("HOME")
            .map(PathBuf::from)
            .map_err(|_| CoreError::Config("HOME environment variable is not set".into()))?;

        let config_base = env::var("XDG_CONFIG_HOME")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));

        let data_base = env::var("XDG_DATA_HOME")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local").join("share"));

        let config_dir = config_base.join("gamecode");
        let data_dir = data_base.join("gamecode");
        Ok(Self {
            config_file: config_dir.join("config.toml"),
            addons_dir: config_dir.join("addons"),
            commands_dir: config_dir.join("commands"),
            config_dir,
            sessions_dir: data_dir.join("sessions"),
            traces_dir: data_dir.join("traces"),
            trust_file: data_dir.join("trust.json"),
            mcp_dir: data_dir.join("mcp"),
            snapshots_dir: data_dir.join("snapshots"),
        })
    }

    pub fn under_root(root: PathBuf) -> Self {
        Self {
            config_file: root.join("config.toml"),
            addons_dir: root.join("addons"),
            commands_dir: root.join("commands"),
            config_dir: root.clone(),
            sessions_dir: root.join("sessions"),
            traces_dir: root.join("traces"),
            trust_file: root.join("trust.json"),
            mcp_dir: root.join("mcp"),
            snapshots_dir: root.join("snapshots"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub default_profile: String,
    #[serde(default = "default_bash_timeout_s")]
    pub bash_timeout_s: u64,
    #[serde(default = "default_tool_output_max_chars")]
    pub tool_output_max_chars: usize,
    #[serde(default = "default_stall_timeout_s")]
    pub stall_timeout_s: u64,
    #[serde(default)]
    pub max_turns: Option<u32>,
    #[serde(default)]
    pub max_cost_usd: Option<f64>,
    #[serde(default)]
    pub shell_env: ShellEnvPolicy,
    #[serde(default)]
    pub skill_dirs: Vec<PathBuf>,
    #[serde(default)]
    pub addon_dirs: Vec<PathBuf>,
    #[serde(default)]
    pub command_dirs: Vec<PathBuf>,
    #[serde(default)]
    pub hooks: HooksConfig,
    #[serde(default)]
    pub compaction: CompactionConfig,
    #[serde(default)]
    pub codemode: CodemodeConfig,
    #[serde(default)]
    pub router: RouterConfig,
    #[serde(default)]
    pub mcp_servers: BTreeMap<String, McpServerSpec>,
    #[serde(default)]
    pub profiles: BTreeMap<String, Profile>,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, CoreError> {
        if !path.is_file() {
            return Err(CoreError::ConfigNotFound(path.to_path_buf()));
        }
        let raw = fs::read_to_string(path)?;
        let cfg: Config = toml::from_str(&raw)?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        if self.profiles.is_empty() {
            return Err(CoreError::Config("config defines no [profiles.*]".into()));
        }
        if !self.profiles.contains_key(&self.default_profile) {
            return Err(CoreError::Config(format!(
                "default_profile '{}' is not defined in [profiles]",
                self.default_profile
            )));
        }
        if self.bash_timeout_s == 0 || self.bash_timeout_s > 86_400 {
            return Err(CoreError::Config(
                "bash_timeout_s must be between 1 and 86400".into(),
            ));
        }
        if self.stall_timeout_s == 0 {
            return Err(CoreError::Config("stall_timeout_s must be >= 1".into()));
        }
        for (name, spec) in &self.mcp_servers {
            spec.validate(name).map_err(CoreError::Config)?;
        }
        Ok(())
    }

    pub fn profile(&self, name: Option<&str>) -> Result<(String, &Profile), CoreError> {
        let key = name.unwrap_or(&self.default_profile);
        self.profiles
            .get(key)
            .map(|p| (key.to_string(), p))
            .ok_or_else(|| CoreError::UnknownProfile(key.to_string()))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Profile {
    pub base_url: String,
    pub api_key_env: String,
    pub model: String,
    #[serde(default)]
    pub context_window: Option<u64>,
    #[serde(default = "default_true")]
    pub echo_reasoning: bool,
    #[serde(default)]
    pub fill_empty_reasoning: bool,
    #[serde(default)]
    pub extra_headers: BTreeMap<String, String>,
    #[serde(default)]
    pub extra_body: Map<String, Value>,
    #[serde(default)]
    pub pricing: Option<Pricing>,
}

impl Profile {
    pub fn api_key(&self) -> Result<String, CoreError> {
        env::var(&self.api_key_env)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .ok_or_else(|| CoreError::MissingApiKey(self.api_key_env.clone()))
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Pricing {
    pub input_per_m: f64,
    #[serde(default)]
    pub cached_input_per_m: f64,
    pub output_per_m: f64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InheritMode {
    #[default]
    All,
    Core,
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShellEnvPolicy {
    #[serde(default)]
    pub inherit: InheritMode,
    #[serde(default = "default_true")]
    pub ignore_default_excludes: bool,
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default)]
    pub include_only: Vec<String>,
    #[serde(default)]
    pub set: BTreeMap<String, String>,
}

impl Default for ShellEnvPolicy {
    fn default() -> Self {
        Self {
            inherit: InheritMode::All,
            ignore_default_excludes: true,
            exclude: Vec::new(),
            include_only: Vec::new(),
            set: BTreeMap::new(),
        }
    }
}

fn default_bash_timeout_s() -> u64 {
    120
}

fn default_tool_output_max_chars() -> usize {
    40_000
}

fn default_stall_timeout_s() -> u64 {
    90
}

fn default_true() -> bool {
    true
}
