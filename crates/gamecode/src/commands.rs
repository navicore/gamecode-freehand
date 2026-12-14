use std::env;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::Subcommand;
use gamecode_core::{
    AddonRegistry, AskRequest, Config, CoreError, OpenAIChatClient, Paths, TrustStore, ask,
    context, session, trust,
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

#[derive(Subcommand, Debug)]
pub enum TrustAction {
    /// Trust a directory (or its enclosing git repo); defaults to current directory
    Add { path: Option<PathBuf> },
    /// Remove trust for a directory (or its enclosing git repo)
    Remove { path: Option<PathBuf> },
    /// List recorded folder trust entries
    List,
}

#[derive(Subcommand, Debug)]
pub enum AddonAction {
    /// List discovered CLI add-ons
    List,
    /// Print `--describe` schema for an add-on
    Describe { name: String },
    /// Invoke an add-on directly with JSON arguments
    Call {
        /// Add-on executable name
        name: String,
        /// Optional tool name (for namespace add-ons) or JSON arguments (for single-tool add-ons)
        arg1: Option<String>,
        /// JSON arguments when calling a namespace tool
        arg2: Option<String>,
    },
}

pub fn print_sessions(paths: &Paths, cwd: Option<&Path>) -> Result<ExitCode, CoreError> {
    let sessions = session::list_sessions(&paths.sessions_dir, cwd)?;
    if sessions.is_empty() {
        println!("(no sessions)");
        return Ok(ExitCode::SUCCESS);
    }
    for s in sessions {
        let cost = if s.cost_known {
            format!("${:.2}", s.cost_usd)
        } else {
            "-".to_string()
        };
        println!(
            "{}  {:10}  {:24}  t={:<3} {:>6}  {}  {}",
            s.session_id,
            s.profile,
            s.model,
            s.turn,
            cost,
            s.status,
            s.workdir.display(),
        );
    }
    Ok(ExitCode::SUCCESS)
}

pub fn run_trust(paths: &Paths, action: Option<TrustAction>) -> Result<ExitCode, CoreError> {
    let mut store = TrustStore::load(&paths.trust_file)?;
    match action {
        None => {
            let cwd = env::current_dir()?;
            let key = store.set_trusted(&cwd, true)?;
            println!("trusted {}", key.display());
        }
        Some(TrustAction::Add { path }) => {
            let dir = match path {
                Some(p) => p,
                None => env::current_dir()?,
            };
            let key = store.set_trusted(&dir, true)?;
            println!("trusted {}", key.display());
        }
        Some(TrustAction::Remove { path }) => {
            let dir = match path {
                Some(p) => p,
                None => env::current_dir()?,
            };
            let (key, removed) = store.remove(&dir)?;
            if removed {
                println!("untrusted {}", key.display());
            } else {
                println!("not listed: {}", key.display());
            }
        }
        Some(TrustAction::List) => {
            let entries = store.list();
            if entries.is_empty() {
                println!("(no trusted folders)");
            } else {
                for (path, trusted) in entries {
                    let state = if trusted { "trusted" } else { "untrusted" };
                    println!("{state:10} {}", path.display());
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

pub fn print_skills(paths: &Paths, cwd: Option<&Path>) -> Result<ExitCode, CoreError> {
    let dir = match cwd {
        Some(p) => p.to_path_buf(),
        None => env::current_dir()?,
    };
    let store = TrustStore::load(&paths.trust_file)?;
    let trusted = store.is_trusted(&dir);
    let key = trust::project_key(&dir);
    let config = load_config_or_empty(paths)?;

    println!(
        "project: {} ({})",
        key.display(),
        if trusted { "trusted" } else { "untrusted" }
    );
    let skills = context::discover_skills(paths, &config, &dir, trusted);
    if skills.is_empty() {
        println!("(no skills found)");
        return Ok(ExitCode::SUCCESS);
    }
    for s in skills {
        let vis = if s.model_invocation {
            ""
        } else {
            " [manual-only]"
        };
        println!(
            "- {}{vis}: {} ({})",
            s.name,
            s.description,
            s.path.display()
        );
    }
    Ok(ExitCode::SUCCESS)
}

pub async fn run_addon(paths: &Paths, action: AddonAction) -> Result<ExitCode, CoreError> {
    let config = load_config_or_empty(paths)?;
    let registry = AddonRegistry::discover(paths, &config);
    let cancel = CancellationToken::new();

    match action {
        AddonAction::List => {
            let entries = registry.list_entries();
            if entries.is_empty() {
                println!("(no add-ons found in {})", paths.addons_dir.display());
                return Ok(ExitCode::SUCCESS);
            }
            for e in entries {
                println!("{:20} {}", e.name, e.path.display());
            }
        }
        AddonAction::Describe { name } => match registry.describe(&name, cancel).await {
            Ok(desc) => println!("{}", serde_json::to_string_pretty(&desc)?),
            Err(err) => {
                eprintln!("gc addon describe: {err}");
                return Ok(ExitCode::FAILURE);
            }
        },
        AddonAction::Call { name, arg1, arg2 } => {
            let (method, raw_json) = match (arg1, arg2) {
                (Some(tool), Some(json_str)) => (Some(tool), json_str),
                (Some(maybe_json), None) => {
                    if maybe_json.trim_start().starts_with('{') {
                        (None, maybe_json)
                    } else {
                        (Some(maybe_json), "{}".to_string())
                    }
                }
                (None, None) => (None, "{}".to_string()),
                (None, Some(json_str)) => (None, json_str),
            };
            let args: Value = serde_json::from_str(&raw_json)
                .map_err(|e| CoreError::Config(format!("invalid JSON arguments: {e}")))?;
            let cwd = env::current_dir()?;
            let timeout = Duration::from_millis(config.codemode.timeout_ms);
            match registry
                .call(&name, method.as_deref(), args, &cwd, timeout, cancel)
                .await
            {
                Ok(val) => println!("{}", serde_json::to_string_pretty(&val)?),
                Err(err) => {
                    eprintln!("gc addon call: {err}");
                    return Ok(ExitCode::FAILURE);
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

pub async fn run_ask(
    paths: &Paths,
    profile: Option<String>,
    system: Option<String>,
    prompt: String,
    json_out: bool,
) -> Result<ExitCode, CoreError> {
    let prompt_text = if prompt == "-" {
        let mut buf = String::new();
        io::stdin().read_to_string(&mut buf)?;
        buf
    } else {
        prompt
    };
    let config = Config::load(&paths.config_file)?;
    let client = OpenAIChatClient::new(config.stall_timeout_s)?;
    let resp = ask::ask_profile(
        &config,
        &client,
        AskRequest {
            profile,
            prompt: prompt_text,
            system,
        },
        CancellationToken::new(),
    )
    .await?;

    if json_out {
        println!("{}", serde_json::to_string_pretty(&json!(resp))?);
    } else {
        println!("{}", resp.reply);
    }
    Ok(ExitCode::SUCCESS)
}

fn load_config_or_empty(paths: &Paths) -> Result<Config, CoreError> {
    match Config::load(&paths.config_file) {
        Ok(c) => Ok(c),
        Err(CoreError::ConfigNotFound(_)) => Ok(Config {
            default_profile: String::new(),
            bash_timeout_s: 120,
            tool_output_max_chars: 40_000,
            stall_timeout_s: 90,
            max_turns: None,
            max_cost_usd: None,
            shell_env: Default::default(),
            skill_dirs: Vec::new(),
            addon_dirs: Vec::new(),
            command_dirs: Vec::new(),
            hooks: Default::default(),
            compaction: Default::default(),
            codemode: Default::default(),
            router: Default::default(),
            mcp_servers: Default::default(),
            profiles: Default::default(),
        }),
        Err(e) => Err(e),
    }
}
