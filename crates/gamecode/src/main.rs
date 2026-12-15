mod commands;
mod mcp_cmd;
mod tui;
mod web_cmd;

use std::env;
use std::io::{self, Read};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use gamecode_core::{
    Agent, AgentEvent, Config, CoreError, OpenAIChatClient, Paths, ResumeOpts, StartOpts,
    StopReason, router,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::commands::{AddonAction, TrustAction};
use crate::mcp_cmd::McpAction;
use crate::web_cmd::WebAction;

#[derive(Parser, Debug)]
#[command(
    name = "gc",
    about = "gamecode-freehand — minimal frontier-model coding harness"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    /// Run a headless prompt (pass '-' to read from stdin)
    #[arg(short = 'p', long = "prompt")]
    prompt: Option<String>,

    /// Continue the most recent session for this working directory
    #[arg(short = 'c', long = "continue")]
    resume: bool,

    /// Resume a specific session by ID or unique prefix
    #[arg(long = "session")]
    session: Option<String>,

    /// Model profile name from config.toml
    #[arg(short = 'm', long = "profile")]
    profile: Option<String>,

    /// Working directory for commands and session matching (defaults to current directory)
    #[arg(long = "cwd")]
    cwd: Option<PathBuf>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// List recorded sessions
    Sessions {
        /// Filter to sessions for this directory (defaults to all directories)
        #[arg(long = "cwd")]
        cwd: Option<PathBuf>,
    },
    /// Manage trusted folders for repo AGENTS.md and project skills (defaults to trusting cwd)
    Trust {
        #[command(subcommand)]
        action: Option<TrustAction>,
    },
    /// Show skills visible to the model in a directory
    Skills {
        /// Directory to inspect (defaults to current directory)
        #[arg(long = "cwd")]
        cwd: Option<PathBuf>,
    },
    /// Inspect or call Unix CLI add-ons directly
    Addon {
        #[command(subcommand)]
        action: AddonAction,
    },
    /// List, inspect, or call configured MCP servers
    Mcp {
        #[command(subcommand)]
        action: McpAction,
    },
    /// Search the web or fetch a readable URL directly
    Web {
        #[command(subcommand)]
        action: WebAction,
    },
    /// Run a one-shot, tool-free sidecar prompt against a configured profile
    Ask {
        /// Model profile name (defaults to default_profile)
        #[arg(short = 'm', long = "profile")]
        profile: Option<String>,
        /// Optional system prompt override
        #[arg(long = "system")]
        system: Option<String>,
        /// Emit structured JSON (`{ profile, model, reply, usage }`)
        #[arg(long = "json")]
        json: bool,
        /// Prompt text (pass '-' to read from stdin)
        prompt: String,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(code) => code,
        Err(err) => {
            eprintln!("gc: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<ExitCode, CoreError> {
    let cli = Cli::parse();
    let paths = Paths::resolve()?;

    match cli.command {
        Some(Commands::Sessions { cwd }) => {
            return commands::print_sessions(&paths, cwd.as_deref());
        }
        Some(Commands::Trust { action }) => return commands::run_trust(&paths, action),
        Some(Commands::Skills { cwd }) => return commands::print_skills(&paths, cwd.as_deref()),
        Some(Commands::Addon { action }) => return commands::run_addon(&paths, action).await,
        Some(Commands::Mcp { action }) => return mcp_cmd::run_mcp(&paths, action).await,
        Some(Commands::Web { action }) => return web_cmd::run_web(action).await,
        Some(Commands::Ask {
            profile,
            system,
            json,
            prompt,
        }) => return commands::run_ask(&paths, profile, system, prompt, json).await,
        None => {}
    }

    let config = Config::load(&paths.config_file)?;
    let workdir = match cli.cwd {
        Some(dir) => dir,
        None => env::current_dir()?,
    };

    let Some(raw_prompt) = cli.prompt else {
        tui::run_interactive(tui::InteractiveOpts {
            paths,
            config,
            profile: cli.profile,
            resume: cli.resume,
            session_prefix: cli.session,
            workdir,
        })
        .await?;
        return Ok(ExitCode::SUCCESS);
    };

    let prompt = if raw_prompt == "-" {
        read_stdin()?
    } else {
        raw_prompt
    };

    let client = OpenAIChatClient::new(config.stall_timeout_s)?;
    let (tx, mut rx) = mpsc::unbounded_channel::<AgentEvent>();

    let mut agent = if cli.resume || cli.session.is_some() {
        Agent::resume(
            ResumeOpts {
                paths,
                config,
                profile_override: cli.profile,
                session_prefix: cli.session,
                workdir,
            },
            client,
            tx,
        )?
    } else {
        let chosen_profile = match cli.profile {
            Some(p) => Some(p),
            None if config.router.enabled => {
                let picked =
                    router::select_profile(&config, &client, &prompt, CancellationToken::new())
                        .await;
                eprintln!("[gc] routed to profile '{picked}'");
                Some(picked)
            }
            None => None,
        };
        Agent::start(
            StartOpts {
                paths,
                config,
                profile_name: chosen_profile,
                workdir,
            },
            client,
            tx,
        )?
    };

    eprintln!("[gc] session {}", agent.session_id());

    let cancel = CancellationToken::new();
    let cancel_sig = cancel.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            eprintln!("\n[gc] interrupting...");
            cancel_sig.cancel();
        }
    });

    let printer = tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            render_stderr_event(&ev);
        }
    });

    let outcome = agent.run_turn(&prompt, cancel).await?;
    drop(agent);
    let _ = printer.await;

    match outcome.reason {
        StopReason::Done => {
            if !outcome.reply.is_empty() {
                println!("{}", outcome.reply);
            }
            Ok(ExitCode::SUCCESS)
        }
        StopReason::Cancelled => Ok(ExitCode::from(130)),
        other => {
            eprintln!("[gc] stopped ({other:?}): {}", outcome.reply);
            Ok(ExitCode::FAILURE)
        }
    }
}

fn render_stderr_event(ev: &AgentEvent) {
    match ev {
        AgentEvent::TurnStart { turn } => eprintln!("[gc] --- turn {turn} ---"),
        AgentEvent::ToolStart {
            tool, description, ..
        } => eprintln!("[gc] > [{tool}] {description}"),
        AgentEvent::ToolEnd {
            tool,
            exit_code,
            timed_out,
            duration_s,
            ..
        } => {
            if *timed_out {
                eprintln!("[gc]   [{tool}] killed after timeout ({duration_s:.1}s)");
            } else {
                eprintln!("[gc]   [{tool}] exit {exit_code} ({duration_s:.1}s)");
            }
        }
        AgentEvent::HookBlocked { reason, .. } => {
            eprintln!("[gc]   blocked by pre_bash hook: {reason}");
        }
        AgentEvent::Compacted {
            messages_before,
            messages_after,
            forced,
        } => {
            let mode = if *forced { "overflow" } else { "proactive" };
            eprintln!(
                "[gc] compacted context ({mode}): {messages_before} -> {messages_after} items"
            );
        }
        AgentEvent::TranscriptEdited {
            when,
            before,
            after,
        } => {
            eprintln!("[gc] transcript edited ({when}): {before} -> {after} items");
        }
        AgentEvent::TranscriptReverted { reason } => {
            eprintln!("[gc] transcript reverted to last good ({reason})");
        }
        AgentEvent::Retry {
            attempt,
            max_retries,
            wait_s,
            reason,
        } => {
            eprintln!("[gc] retry {attempt}/{max_retries} in {wait_s:.1}s ({reason})");
        }
        AgentEvent::Meter(snap) => eprintln!("{}", snap.status_line),
        AgentEvent::EditPreview {
            error: Some(err), ..
        } => eprintln!("[gc] edit error: {err}"),
        AgentEvent::EditResult { .. } | AgentEvent::EditPreview { error: None, .. } => {}
        AgentEvent::TextDelta(_) | AgentEvent::ReasoningDelta(_) | AgentEvent::Finished(_) => {}
    }
}

fn read_stdin() -> Result<String, CoreError> {
    let mut buf = String::new();
    io::stdin().read_to_string(&mut buf)?;
    Ok(buf)
}
