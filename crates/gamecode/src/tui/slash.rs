use std::path::Path;

use gamecode_core::{
    AddonRegistry, Config, Paths, SkillInfo, Snapshots, TrustStore, UserCommand, commands, context,
    session,
};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

use crate::tui::input::PickerItem;

pub enum SlashAction {
    Info(Vec<Line<'static>>),
    SendPrompt(String),
    OpenSearch,
    OpenPager,
    Quit,
}

const BUILTINS: &[(&str, &str)] = &[
    ("/help", "Show keybindings and slash commands"),
    (
        "/search",
        "Search message history in place (or Ctrl-F / Normal-mode / ?)",
    ),
    ("/open", "Open latest tool output or scrollback in $PAGER"),
    (
        "/undo",
        "Restore working directory to pre-turn shadow snapshot",
    ),
    ("/diff", "Show files modified since the last turn snapshot"),
    ("/sessions", "List sessions for this directory"),
    ("/skills", "Show visible skills and folder trust status"),
    (
        "/addons",
        "Show discovered CLI add-ons and configured MCP servers",
    ),
    ("/quit", "Exit interactive session"),
];

pub struct SlashContext {
    pub paths: Paths,
    pub config: Config,
    pub workdir: std::path::PathBuf,
    pub trusted: bool,
    pub user_commands: Vec<UserCommand>,
    pub skills: Vec<SkillInfo>,
    pub addons: AddonRegistry,
}

impl SlashContext {
    pub fn load(paths: Paths, config: Config, workdir: std::path::PathBuf) -> Self {
        let trusted = TrustStore::load(&paths.trust_file)
            .map(|s| s.is_trusted(&workdir))
            .unwrap_or(false);
        let user_commands = commands::discover_commands(&paths, &config, &workdir, trusted);
        let skills = context::discover_skills(&paths, &config, &workdir, trusted);
        let addons = AddonRegistry::discover(&paths, &config);
        Self {
            paths,
            config,
            workdir,
            trusted,
            user_commands,
            skills,
            addons,
        }
    }

    pub fn picker_items(&self) -> Vec<PickerItem> {
        let mut items: Vec<PickerItem> = BUILTINS
            .iter()
            .map(|(name, desc)| PickerItem {
                label: (*name).to_string(),
                insert: format!("{name} "),
                detail: (*desc).to_string(),
            })
            .collect();

        for cmd in &self.user_commands {
            let label = format!("/{}", cmd.name);
            items.push(PickerItem {
                label: label.clone(),
                insert: format!("{label} "),
                detail: if cmd.description.is_empty() {
                    format!("command ({})", cmd.path.display())
                } else {
                    cmd.description.clone()
                },
            });
        }

        for sk in &self.skills {
            let label = format!("/{}", sk.name);
            if items.iter().any(|i| i.label == label) {
                continue;
            }
            items.push(PickerItem {
                label: label.clone(),
                insert: format!("{label} "),
                detail: format!("skill: {}", sk.description),
            });
        }
        items
    }

    pub fn dispatch(&self, input: &str, snapshots: Option<&Snapshots>) -> Option<SlashAction> {
        let trimmed = input.trim();
        let rest = trimmed.strip_prefix('/')?;
        let (name, args) = match rest.split_once(char::is_whitespace) {
            Some((n, a)) => (n, a.trim()),
            None => (rest, ""),
        };

        match name {
            "quit" | "exit" => return Some(SlashAction::Quit),
            "search" => return Some(SlashAction::OpenSearch),
            "open" => return Some(SlashAction::OpenPager),
            "help" => return Some(SlashAction::Info(help_lines(&self.user_commands))),
            "sessions" => {
                return Some(SlashAction::Info(sessions_lines(
                    &self.paths,
                    &self.workdir,
                )));
            }
            "skills" => return Some(SlashAction::Info(skills_lines(self.trusted, &self.skills))),
            "addons" => return Some(SlashAction::Info(addons_lines(&self.addons, &self.config))),
            "undo" => return Some(SlashAction::Info(undo_lines(snapshots))),
            "diff" => return Some(SlashAction::Info(diff_lines(snapshots))),
            _ => {}
        }

        if let Some(cmd) = self.user_commands.iter().find(|c| c.name == name) {
            return Some(SlashAction::SendPrompt(commands::expand_template(
                cmd, args,
            )));
        }
        if let Some(sk) = self.skills.iter().find(|s| s.name == name) {
            let mut prompt = format!(
                "Read and follow the skill instructions in {} for this request.",
                sk.path.display()
            );
            if !args.is_empty() {
                prompt.push_str("\n\n");
                prompt.push_str(args);
            }
            return Some(SlashAction::SendPrompt(prompt));
        }
        Some(SlashAction::Info(vec![info_line(
            format!("unknown command '/{name}' — try /help"),
            Color::Red,
        )]))
    }
}

fn help_lines(user_cmds: &[UserCommand]) -> Vec<Line<'static>> {
    let mut lines = vec![
        info_line(
            "Keybindings (vim-line input + scrollable transcript):",
            Color::Cyan,
        ),
        info_line(
            "  Enter send · Shift+Enter (or Alt+Enter / Ctrl-J) newline · Tab complete / or @",
            Color::Gray,
        ),
        info_line(
            "  Esc (idle) Vim Normal mode · Esc (busy) interrupt · Two-finger swipe / PgUp / PgDn scroll history",
            Color::Gray,
        ),
        info_line(
            "  Ctrl-F (or Normal-mode / and ?) search history · Normal-mode n/N next/prev · Ctrl-D quit",
            Color::Gray,
        ),
        info_line("Commands:", Color::Cyan),
    ];
    for (name, desc) in BUILTINS {
        lines.push(info_line(format!("  {name:12} {desc}"), Color::Gray));
    }
    if !user_cmds.is_empty() {
        lines.push(info_line("Custom Markdown commands:", Color::Cyan));
        for c in user_cmds {
            lines.push(info_line(
                format!("  /{:<11} {}", c.name, c.description),
                Color::Gray,
            ));
        }
    }
    lines
}

fn sessions_lines(paths: &Paths, workdir: &Path) -> Vec<Line<'static>> {
    match session::list_sessions(&paths.sessions_dir, Some(workdir)) {
        Ok(list) if !list.is_empty() => list
            .into_iter()
            .take(10)
            .map(|s| {
                info_line(
                    format!(
                        "  {}  {} ({})  t={}  {}",
                        s.session_id, s.profile, s.model, s.turn, s.status
                    ),
                    Color::Gray,
                )
            })
            .collect(),
        Ok(_) => vec![info_line(
            "  (no sessions for this directory)",
            Color::DarkGray,
        )],
        Err(e) => vec![info_line(format!("  error: {e}"), Color::Red)],
    }
}

fn skills_lines(trusted: bool, skills: &[SkillInfo]) -> Vec<Line<'static>> {
    let mut out = vec![info_line(
        format!(
            "  folder trust: {}",
            if trusted {
                "trusted"
            } else {
                "untrusted (run `gc trust`)"
            }
        ),
        Color::Cyan,
    )];
    if skills.is_empty() {
        out.push(info_line("  (no skills discovered)", Color::DarkGray));
    } else {
        for s in skills {
            out.push(info_line(
                format!("  /{}: {} ({})", s.name, s.description, s.path.display()),
                Color::Gray,
            ));
        }
    }
    out
}

fn addons_lines(addons: &AddonRegistry, config: &Config) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let entries = addons.list_entries();
    if entries.is_empty() {
        out.push(info_line("  CLI add-ons: (none)", Color::DarkGray));
    } else {
        for e in entries {
            out.push(info_line(
                format!("  addon {:16} {}", e.name, e.path.display()),
                Color::Gray,
            ));
        }
    }
    if config.mcp_servers.is_empty() {
        out.push(info_line("  MCP servers: (none)", Color::DarkGray));
    } else {
        for (name, spec) in &config.mcp_servers {
            out.push(info_line(
                format!("  mcp   {:16} {}", name, spec.summary()),
                Color::Gray,
            ));
        }
    }
    out
}

fn undo_lines(snapshots: Option<&Snapshots>) -> Vec<Line<'static>> {
    let Some(snaps) = snapshots else {
        return vec![info_line("  no session snapshots yet", Color::DarkGray)];
    };
    match snaps.undo_last() {
        Ok(None) => vec![info_line("  nothing to undo", Color::DarkGray)],
        Ok(Some(changes)) if changes.is_empty() => {
            vec![info_line(
                "  checkpoint popped (working tree had no file changes)",
                Color::Gray,
            )]
        }
        Ok(Some(changes)) => {
            let mut out = vec![info_line(
                format!("  restored {} file(s):", changes.len()),
                Color::Green,
            )];
            for (st, p) in changes.into_iter().take(25) {
                out.push(info_line(format!("    {st} {p}"), Color::Gray));
            }
            out
        }
        Err(e) => vec![info_line(format!("  undo failed: {e}"), Color::Red)],
    }
}

fn diff_lines(snapshots: Option<&Snapshots>) -> Vec<Line<'static>> {
    let Some(snaps) = snapshots else {
        return vec![info_line("  no session snapshots yet", Color::DarkGray)];
    };
    match snaps.changed_since_last() {
        Ok(changes) if changes.is_empty() => {
            vec![info_line(
                "  no file changes since last checkpoint",
                Color::DarkGray,
            )]
        }
        Ok(changes) => {
            let mut out = vec![info_line(
                format!("  {} file(s) changed since last turn:", changes.len()),
                Color::Cyan,
            )];
            for (st, p) in changes.into_iter().take(30) {
                out.push(info_line(format!("    {st} {p}"), Color::Gray));
            }
            out
        }
        Err(e) => vec![info_line(format!("  diff failed: {e}"), Color::Red)],
    }
}

fn info_line(text: impl Into<String>, color: Color) -> Line<'static> {
    Line::from(Span::styled(text.into(), Style::default().fg(color)))
}
