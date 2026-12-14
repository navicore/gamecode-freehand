use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use gamecode_core::provider::BoxFuture;
use gamecode_core::provider::wire::build_assistant_message;
use gamecode_core::{
    AgentEvent, ApiError, ChatClient, ChatRequest, ChatResponse, CodemodeConfig, Config,
    HooksConfig, Paths, Profile, RouterConfig, ShellEnvPolicy, Snapshots, Usage, commands, router,
};
use serde_json::Map;
use tempfile::tempdir;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
struct ScriptedClient {
    responses: Arc<Mutex<VecDeque<Result<ChatResponse, ApiError>>>>,
}

impl ScriptedClient {
    fn new(items: Vec<Result<ChatResponse, ApiError>>) -> Self {
        Self {
            responses: Arc::new(Mutex::new(items.into())),
        }
    }
}

impl ChatClient for ScriptedClient {
    fn complete<'a>(
        &'a self,
        _req: &'a ChatRequest,
        _events: &'a mpsc::UnboundedSender<AgentEvent>,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ChatResponse, ApiError>> {
        let next = self
            .responses
            .lock()
            .expect("lock")
            .pop_front()
            .expect("missing scripted response");
        Box::pin(async move { next })
    }
}

fn sample_config(command_dirs: Vec<PathBuf>, router_cfg: RouterConfig) -> Config {
    let mut profiles = BTreeMap::new();
    for (name, model) in [
        ("kimi", "k3.1-pro"),
        ("flash", "deepseek/deepseek-v4.1-flash"),
    ] {
        profiles.insert(
            name.into(),
            Profile {
                base_url: "https://example.invalid/v1".into(),
                api_key_env: String::new(),
                model: model.into(),
                context_window: Some(128_000),
                echo_reasoning: true,
                fill_empty_reasoning: false,
                extra_headers: BTreeMap::new(),
                extra_body: Map::new(),
                pricing: None,
            },
        );
    }
    Config {
        default_profile: "kimi".into(),
        bash_timeout_s: 30,
        tool_output_max_chars: 40_000,
        stall_timeout_s: 30,
        max_turns: Some(10),
        max_cost_usd: None,
        shell_env: ShellEnvPolicy::default(),
        skill_dirs: Vec::new(),
        addon_dirs: Vec::new(),
        command_dirs,
        hooks: HooksConfig::default(),
        compaction: Default::default(),
        codemode: CodemodeConfig::default(),
        router: router_cfg,
        mcp_servers: Default::default(),
        profiles,
    }
}

#[test]
fn markdown_commands_respect_trust_and_expand_arguments() {
    let tmp = tempdir().expect("tempdir");
    let paths = Paths::under_root(tmp.path().join("gamecode_home"));
    fs::create_dir_all(&paths.commands_dir).expect("mkdir cmds");
    fs::write(
        paths.commands_dir.join("check.md"),
        "---\ndescription: Check drift\n---\nCompare code against docs for $ARGUMENTS.",
    )
    .expect("write check");

    let extra_dir = tmp.path().join("myspec_cmds");
    fs::create_dir_all(&extra_dir).expect("mkdir extra");
    fs::write(
        extra_dir.join("review.md"),
        "---\ndescription: Review changes\n---\nReview all uncommitted work.",
    )
    .expect("write review");

    let repo = tmp.path().join("repo");
    fs::create_dir_all(repo.join(".git")).expect("mkdir .git");
    fs::create_dir_all(repo.join(".gamecode/commands")).expect("mkdir repo cmds");
    fs::write(
        repo.join(".gamecode/commands/repo-only.md"),
        "---\ndescription: Repo cmd\n---\nRun repo task $ARGUMENTS",
    )
    .expect("write repo cmd");

    let cfg = sample_config(vec![extra_dir], RouterConfig::default());

    let untrusted = commands::discover_commands(&paths, &cfg, &repo, false);
    let untrusted_names: Vec<&str> = untrusted.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(untrusted_names, vec!["check", "review"]);

    let trusted = commands::discover_commands(&paths, &cfg, &repo, true);
    let trusted_names: Vec<&str> = trusted.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(trusted_names, vec!["check", "repo-only", "review"]);

    let check = trusted.iter().find(|c| c.name == "check").unwrap();
    assert_eq!(
        commands::expand_template(check, "phase 4"),
        "Compare code against docs for phase 4."
    );
    let review = trusted.iter().find(|c| c.name == "review").unwrap();
    assert_eq!(
        commands::expand_template(review, "focus on tui"),
        "Review all uncommitted work.\n\nfocus on tui"
    );
}

#[test]
fn shadow_snapshots_checkpoint_diff_and_undo_without_touching_repo_git() {
    let tmp = tempdir().expect("tempdir");
    let workdir = tmp.path().join("project");
    let fake_git = workdir.join(".git");
    fs::create_dir_all(&fake_git).expect("mkdir .git");
    fs::write(fake_git.join("HEAD"), "ref: refs/heads/untouched\n").expect("write HEAD");
    fs::write(workdir.join("keep.txt"), "original\n").expect("write keep");
    fs::write(workdir.join("gone.txt"), "will be deleted\n").expect("write gone");

    let snaps = Snapshots::new(
        &tmp.path().join("snapshots"),
        &tmp.path().join("session"),
        &workdir,
    );
    snaps.checkpoint("turn 1").expect("checkpoint");

    // Mutate working tree: edit keep.txt, delete gone.txt, create added.txt, add >1MB blob.
    fs::write(workdir.join("keep.txt"), "mutated\n").expect("mutate");
    fs::remove_file(workdir.join("gone.txt")).expect("delete");
    fs::write(workdir.join("added.txt"), "brand new\n").expect("add");
    fs::write(workdir.join("huge.bin"), vec![0u8; 1_200_000]).expect("huge");

    let changed = snaps.changed_since_last().expect("diff");
    assert!(changed.iter().any(|(s, p)| s == "M" && p == "keep.txt"));
    assert!(changed.iter().any(|(s, p)| s == "D" && p == "gone.txt"));
    assert!(changed.iter().any(|(s, p)| s == "A" && p == "added.txt"));
    assert!(
        !changed.iter().any(|(_, p)| p == "huge.bin"),
        "files over 1MB must be excluded from snapshots"
    );

    let undone = snaps.undo_last().expect("undo").expect("had entry");
    assert_eq!(undone.len(), 3);
    assert_eq!(
        fs::read_to_string(workdir.join("keep.txt")).unwrap(),
        "original\n"
    );
    assert_eq!(
        fs::read_to_string(workdir.join("gone.txt")).unwrap(),
        "will be deleted\n"
    );
    assert!(!workdir.join("added.txt").exists());
    // Repository's own .git must remain completely untouched.
    assert_eq!(
        fs::read_to_string(fake_git.join("HEAD")).unwrap(),
        "ref: refs/heads/untouched\n"
    );
}

#[tokio::test]
async fn pre_session_router_selects_candidate_and_falls_back_cleanly() {
    let cfg = sample_config(
        Vec::new(),
        RouterConfig {
            enabled: true,
            profile: Some("flash".into()),
            candidates: vec!["kimi".into(), "flash".into()],
        },
    );

    let ok_client = ScriptedClient::new(vec![Ok(ChatResponse {
        assistant: build_assistant_message("flash", &[], None, None),
        tool_calls: Vec::new(),
        reply: "flash\n".into(),
        usage: Usage::default(),
        finish_reason: Some("stop".into()),
    })]);
    let picked =
        router::select_profile(&cfg, &ok_client, "quick typo fix", CancellationToken::new()).await;
    assert_eq!(picked, "flash");

    // Unrecognized reply falls back to default_profile (`kimi`).
    let bad_client = ScriptedClient::new(vec![Ok(ChatResponse {
        assistant: build_assistant_message("unknown-model", &[], None, None),
        tool_calls: Vec::new(),
        reply: "unknown-model".into(),
        usage: Usage::default(),
        finish_reason: Some("stop".into()),
    })]);
    let fallback =
        router::select_profile(&cfg, &bad_client, "hard refactor", CancellationToken::new()).await;
    assert_eq!(fallback, "kimi");

    // API error also falls back to default_profile (`kimi`).
    let err_client = ScriptedClient::new(vec![Err(ApiError::network("offline"))]);
    let err_fallback =
        router::select_profile(&cfg, &err_client, "hard refactor", CancellationToken::new()).await;
    assert_eq!(err_fallback, "kimi");
}
