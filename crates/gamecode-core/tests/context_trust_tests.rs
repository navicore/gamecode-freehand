use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use gamecode_core::{Config, Paths, TrustStore, context, trust};
use tempfile::tempdir;

fn minimal_config(skill_dirs: Vec<PathBuf>) -> Config {
    Config {
        default_profile: String::new(),
        bash_timeout_s: 120,
        tool_output_max_chars: 40_000,
        stall_timeout_s: 90,
        max_turns: None,
        max_cost_usd: None,
        shell_env: Default::default(),
        skill_dirs,
        addon_dirs: Vec::new(),
        command_dirs: Vec::new(),
        hooks: Default::default(),
        compaction: Default::default(),
        codemode: Default::default(),
        router: Default::default(),
        mcp_servers: Default::default(),
        profiles: BTreeMap::new(),
    }
}

fn write_skill(dir: &std::path::Path, folder: &str, content: &str) {
    let p = dir.join(folder);
    fs::create_dir_all(&p).expect("mkdir skill");
    fs::write(p.join("SKILL.md"), content).expect("write skill");
}

#[test]
fn trust_store_uses_git_root_without_running_git_and_persists() {
    let tmp = tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    let nested = repo.join("crates").join("sub");
    fs::create_dir_all(repo.join(".git")).expect("mkdir .git");
    fs::create_dir_all(&nested).expect("mkdir nested");

    assert_eq!(
        trust::git_root(&nested),
        Some(fs::canonicalize(&repo).unwrap())
    );

    let trust_path = tmp.path().join("trust.json");
    let mut store = TrustStore::load(&trust_path).expect("load empty");
    assert!(!store.is_trusted(&nested));

    // Trusting nested subdir trusts the repo root key.
    let key = store.set_trusted(&nested, true).expect("trust");
    assert_eq!(key, fs::canonicalize(&repo).unwrap());

    let reloaded = TrustStore::load(&trust_path).expect("reload");
    assert!(reloaded.is_trusted(&repo));
    assert!(reloaded.is_trusted(&nested));
}

#[test]
fn untrusted_repo_hides_project_agents_and_skills_but_keeps_user_ones() {
    let tmp = tempdir().expect("tempdir");
    let paths = Paths::under_root(tmp.path().join("gamecode_home"));
    fs::create_dir_all(&paths.config_dir).expect("mkdir cfg");
    fs::write(paths.config_dir.join("AGENTS.md"), "USER RULE ALWAYS").expect("user agents");
    write_skill(
        &paths.config_dir.join("skills"),
        "deploy",
        "---\nname: deploy\ndescription: User deploy skill\n---\nbody",
    );

    let repo = tmp.path().join("untrusted_repo");
    let sub = repo.join("pkg");
    fs::create_dir_all(repo.join(".git")).expect("mkdir .git");
    fs::create_dir_all(&sub).expect("mkdir sub");
    fs::write(repo.join("AGENTS.md"), "REPO ROOT SECRET").expect("repo agents");
    fs::write(sub.join("CLAUDE.md"), "SUB CLAUDE RULE").expect("sub claude");
    write_skill(
        &repo.join(".agents").join("skills"),
        "deploy",
        "---\nname: deploy\ndescription: Repo override deploy\n---\nbody",
    );
    write_skill(
        &repo.join(".gamecode").join("skills"),
        "hidden",
        "---\nname: hidden\ndescription: Manual only\ndisable-model-invocation: true\n---\nbody",
    );

    let extra_skills = tmp.path().join("extra_skills");
    write_skill(
        &extra_skills,
        "rust-check",
        "---\nname: rust-check\ndescription: Extra configured skill\n---\nbody",
    );
    let cfg = minimal_config(vec![extra_skills]);

    // Untrusted: user instructions + user/configured skills appear; repo content does not.
    let untrusted_block = context::build_context_block(&paths, &cfg, &sub, false);
    assert!(untrusted_block.contains("USER RULE ALWAYS"));
    assert!(untrusted_block.contains("User deploy skill"));
    assert!(untrusted_block.contains("Extra configured skill"));
    assert!(!untrusted_block.contains("REPO ROOT SECRET"));
    assert!(!untrusted_block.contains("SUB CLAUDE RULE"));
    assert!(!untrusted_block.contains("Repo override deploy"));

    // Trusted: repo root AGENTS.md + sub CLAUDE.md appear, repo skill overrides user skill,
    // and disable-model-invocation skill stays out of the model context.
    let trusted_block = context::build_context_block(&paths, &cfg, &sub, true);
    assert!(trusted_block.contains("USER RULE ALWAYS"));
    assert!(trusted_block.contains("REPO ROOT SECRET"));
    assert!(trusted_block.contains("SUB CLAUDE RULE"));
    assert!(trusted_block.contains("Repo override deploy"));
    assert!(!trusted_block.contains("User deploy skill"));
    assert!(!trusted_block.contains("Manual only"));

    // AGENTS.md takes precedence over CLAUDE.md in the same directory.
    fs::write(sub.join("AGENTS.md"), "SUB AGENTS WINS").expect("sub agents");
    let files = context::project_instruction_files(&sub);
    assert_eq!(files.len(), 2);
    assert!(files[0].ends_with("AGENTS.md"));
    assert!(files[1].ends_with("pkg/AGENTS.md"));
}
