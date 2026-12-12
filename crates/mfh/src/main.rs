use std::env;
use std::io::{self, Read};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use mfh_core::{
    Agent, AgentEvent, Config, CoreError, OpenAIChatClient, Paths, ResumeOpts, StartOpts,
    StopReason, session,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Parser, Debug)]
#[command(
    name = "mfh",
    about = "my free hand — minimal frontier-model coding harness"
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
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(code) => code,
        Err(err) => {
            eprintln!("mfh: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<ExitCode, CoreError> {
    let cli = Cli::parse();
    let paths = Paths::resolve()?;

    if let Some(Commands::Sessions { cwd }) = cli.command {
        return print_sessions(&paths, cwd.as_deref());
    }

    let prompt = match cli.prompt {
        Some(ref p) if p == "-" => read_stdin()?,
        Some(p) => p,
        None => {
            eprintln!(
                "mfh: headless mode requires -p <prompt> (interactive TUI arrives in Phase 4)"
            );
            return Ok(ExitCode::from(2));
        }
    };

    let config = Config::load(&paths.config_file)?;
    let workdir = match cli.cwd {
        Some(dir) => dir,
        None => env::current_dir()?,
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
        Agent::start(
            StartOpts {
                paths,
                config,
                profile_name: cli.profile,
                workdir,
            },
            client,
            tx,
        )?
    };

    eprintln!("[mfh] session {}", agent.session_id());

    let cancel = CancellationToken::new();
    let cancel_sig = cancel.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            eprintln!("\n[mfh] interrupting...");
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
            eprintln!("[mfh] stopped ({other:?}): {}", outcome.reply);
            Ok(ExitCode::FAILURE)
        }
    }
}

fn print_sessions(paths: &Paths, cwd: Option<&std::path::Path>) -> Result<ExitCode, CoreError> {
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

fn render_stderr_event(ev: &AgentEvent) {
    match ev {
        AgentEvent::TurnStart { turn } => eprintln!("[mfh] --- turn {turn} ---"),
        AgentEvent::ToolStart { description, .. } => eprintln!("[mfh] > {description}"),
        AgentEvent::ToolEnd {
            exit_code,
            timed_out,
            duration_s,
            ..
        } => {
            if *timed_out {
                eprintln!("[mfh]   killed after timeout ({duration_s:.1}s)");
            } else {
                eprintln!("[mfh]   exit {exit_code} ({duration_s:.1}s)");
            }
        }
        AgentEvent::TranscriptEdited {
            when,
            before,
            after,
        } => {
            eprintln!("[mfh] transcript edited ({when}): {before} -> {after} items");
        }
        AgentEvent::TranscriptReverted { reason } => {
            eprintln!("[mfh] transcript reverted to last good ({reason})");
        }
        AgentEvent::Retry {
            attempt,
            max_retries,
            wait_s,
            reason,
        } => {
            eprintln!("[mfh] retry {attempt}/{max_retries} in {wait_s:.1}s ({reason})");
        }
        AgentEvent::Meter(snap) => eprintln!("{}", snap.status_line),
        AgentEvent::TextDelta(_) | AgentEvent::ReasoningDelta(_) | AgentEvent::Finished(_) => {}
    }
}

fn read_stdin() -> Result<String, CoreError> {
    let mut buf = String::new();
    io::stdin().read_to_string(&mut buf)?;
    Ok(buf)
}
