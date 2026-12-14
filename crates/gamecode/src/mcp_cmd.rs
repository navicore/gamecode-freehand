use std::env;
use std::process::ExitCode;
use std::time::Duration;

use clap::Subcommand;
use gamecode_core::mcp::daemon::{self, DaemonRequest};
use gamecode_core::mcp::{McpClient, McpServerSpec, socket_path};
use gamecode_core::{Config, CoreError, Paths, ToolSpec};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

#[derive(Subcommand, Debug)]
pub enum McpAction {
    /// List configured MCP servers
    List,
    /// List tools exposed by an MCP server, or inspect one tool's schema
    Tools {
        server: String,
        tool: Option<String>,
    },
    /// Call a tool on a configured MCP server
    Call {
        server: String,
        tool: String,
        /// JSON object of tool arguments (defaults to '{}')
        arguments: Option<String>,
    },
    /// Stop persistent Unix-socket daemon(s) for stdio MCP servers
    Stop { server: Option<String> },
    /// Internal: run persistent Unix-socket daemon for a stdio MCP server
    #[command(name = "_daemon", hide = true)]
    Daemon { server: String },
}

pub async fn run_mcp(paths: &Paths, action: McpAction) -> Result<ExitCode, CoreError> {
    let config = load_config_or_empty(paths)?;

    match action {
        McpAction::List => {
            if config.mcp_servers.is_empty() {
                println!(
                    "(no MCP servers configured in {})",
                    paths.config_file.display()
                );
                return Ok(ExitCode::SUCCESS);
            }
            for (name, spec) in &config.mcp_servers {
                println!("{name:20} {}", spec.summary());
            }
            Ok(ExitCode::SUCCESS)
        }
        McpAction::Tools { server, tool } => {
            let spec = lookup_server(&config, &server)?;
            let tools = fetch_tools(paths, &server, spec).await?;
            if let Some(target) = tool {
                let Some(found) = tools.into_iter().find(|t| t.name == target) else {
                    eprintln!("gc mcp tools: tool '{target}' not found on server '{server}'");
                    return Ok(ExitCode::FAILURE);
                };
                println!("{}", serde_json::to_string_pretty(&found)?);
            } else {
                for t in tools {
                    println!("{}: {}", t.name, t.description);
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        McpAction::Call {
            server,
            tool,
            arguments,
        } => {
            let spec = lookup_server(&config, &server)?;
            let args: Value = match arguments {
                Some(raw) => serde_json::from_str(&raw)
                    .map_err(|e| CoreError::Config(format!("invalid JSON arguments: {e}")))?,
                None => json!({}),
            };
            let result = invoke_tool(paths, &server, spec, &tool, args).await?;
            match result {
                Value::String(s) => println!("{s}"),
                other => println!("{}", serde_json::to_string_pretty(&other)?),
            }
            Ok(ExitCode::SUCCESS)
        }
        McpAction::Stop { server } => {
            let targets: Vec<(&String, &McpServerSpec)> = match server {
                Some(ref name) => vec![(name, lookup_server(&config, name)?)],
                None => config.mcp_servers.iter().collect(),
            };
            for (name, spec) in targets {
                if !spec.is_stdio() {
                    continue;
                }
                let sock = socket_path(&paths.mcp_dir, name, spec);
                if sock.exists() {
                    let _ = daemon::send_daemon_request(
                        &sock,
                        &DaemonRequest::Stop,
                        Duration::from_secs(5),
                    )
                    .await;
                    println!("stopped {name}");
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        McpAction::Daemon { server } => {
            let spec = lookup_server(&config, &server)?.clone();
            let sock = socket_path(&paths.mcp_dir, &server, &spec);
            daemon::serve_daemon(&sock, spec)
                .await
                .map_err(CoreError::Config)?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

async fn fetch_tools(
    paths: &Paths,
    server: &str,
    spec: &McpServerSpec,
) -> Result<Vec<ToolSpec>, CoreError> {
    if spec.is_stdio() {
        let val = via_daemon(paths, server, spec, &DaemonRequest::Tools).await?;
        let tools: Vec<ToolSpec> = serde_json::from_value(val)?;
        return Ok(tools);
    }
    let mut client = McpClient::connect(spec, CancellationToken::new())
        .await
        .map_err(CoreError::Config)?;
    client
        .list_tools(CancellationToken::new())
        .await
        .map_err(CoreError::Config)
}

async fn invoke_tool(
    paths: &Paths,
    server: &str,
    spec: &McpServerSpec,
    tool: &str,
    arguments: Value,
) -> Result<Value, CoreError> {
    if spec.is_stdio() {
        let req = DaemonRequest::Call {
            tool: tool.to_string(),
            arguments,
        };
        return via_daemon(paths, server, spec, &req).await;
    }
    let mut client = McpClient::connect(spec, CancellationToken::new())
        .await
        .map_err(CoreError::Config)?;
    client
        .call_tool(tool, arguments, None, CancellationToken::new())
        .await
        .map_err(CoreError::Config)
}

async fn via_daemon(
    paths: &Paths,
    server: &str,
    spec: &McpServerSpec,
    req: &DaemonRequest,
) -> Result<Value, CoreError> {
    let sock = socket_path(&paths.mcp_dir, server, spec);
    let exe = env::current_exe()?;
    daemon::ensure_daemon_running(&exe, server, &sock)
        .await
        .map_err(CoreError::Config)?;
    daemon::send_daemon_request(&sock, req, Duration::from_secs(spec.timeout_s.max(1)))
        .await
        .map_err(CoreError::Config)
}

fn lookup_server<'a>(config: &'a Config, name: &str) -> Result<&'a McpServerSpec, CoreError> {
    config
        .mcp_servers
        .get(name)
        .ok_or_else(|| CoreError::Config(format!("unknown MCP server '{name}'")))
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
