use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

use gamecode_core::bash::{BashArgs, filter_env, parse_args, run_bash, truncate_middle};
use gamecode_core::{CoreError, InheritMode, ShellEnvPolicy};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

#[test]
fn parse_args_requires_command_and_description_and_valid_timeout() {
    assert!(parse_args(r#"{"command":"ls"}"#, 120).is_err());
    assert!(parse_args(r#"{"description":"List"}"#, 120).is_err());
    assert!(
        parse_args(
            r#"{"command":"ls","description":"List files","timeout_s":0}"#,
            120
        )
        .is_err()
    );
    assert!(
        parse_args(
            r#"{"command":"ls","description":"List files","timeout_s":99999}"#,
            120
        )
        .is_err()
    );

    let ok = parse_args(
        r#"{"command":"ls -la","description":"List files in directory","timeout_s":15}"#,
        120,
    )
    .expect("valid args");
    assert_eq!(ok.command, "ls -la");
    assert_eq!(ok.description, "List files in directory");
    assert_eq!(ok.timeout_s, 15);
}

#[test]
fn filter_env_respects_inherit_excludes_includes_and_set() {
    let mut base = BTreeMap::new();
    base.insert("HOME".into(), "/home/u".into());
    base.insert("PATH".into(), "/usr/bin".into());
    base.insert("OPENAI_API_KEY".into(), "secret".into());
    base.insert("MY_TOKEN".into(), "tok".into());
    base.insert("CUSTOM_VAR".into(), "1".into());

    let mut policy = ShellEnvPolicy {
        inherit: InheritMode::All,
        ignore_default_excludes: false,
        exclude: vec!["CUSTOM_*".into()],
        include_only: Vec::new(),
        set: BTreeMap::from([("ADDED".into(), "yes".into())]),
    };
    let filtered = filter_env(&base, &policy, Path::new("/tmp/sess"));
    assert!(filtered.contains_key("HOME"));
    assert!(!filtered.contains_key("OPENAI_API_KEY"));
    assert!(!filtered.contains_key("MY_TOKEN"));
    assert!(!filtered.contains_key("CUSTOM_VAR"));
    assert_eq!(filtered.get("ADDED").map(String::as_str), Some("yes"));
    assert_eq!(
        filtered.get("GAMECODE_SESSION").map(String::as_str),
        Some("/tmp/sess")
    );

    policy.inherit = InheritMode::Core;
    policy.exclude.clear();
    let core = filter_env(&base, &policy, Path::new("/tmp/sess"));
    assert!(core.contains_key("HOME"));
    assert!(!core.contains_key("CUSTOM_VAR"));

    policy.inherit = InheritMode::None;
    let none = filter_env(&base, &policy, Path::new("/tmp/sess"));
    assert!(!none.contains_key("HOME"));
    assert_eq!(none.get("ADDED").map(String::as_str), Some("yes"));
}

#[test]
fn truncate_middle_is_utf8_safe_and_names_output_path() {
    let text = "α".repeat(200);
    let out = truncate_middle(&text, 80, Path::new("/tmp/out.txt"));
    assert!(out.contains("120 chars omitted"));
    assert!(out.contains("/tmp/out.txt"));
    assert!(out.starts_with(&"α".repeat(40)));
    assert!(out.ends_with(&"α".repeat(40)));
}

#[tokio::test]
async fn run_bash_logs_output_and_kills_process_group_on_timeout() {
    let dir = tempdir().expect("tempdir");
    let pid_file = dir.path().join("child.pid");
    let out_file = dir.path().join("out.txt");

    // Spawn a background grandchild in the same process group, record its PID, then wait.
    let cmd = format!("sleep 30 & echo $! > {}; wait", pid_file.display());
    let args = BashArgs {
        command: cmd,
        description: "Spawn grandchild and wait".into(),
        timeout_s: 1,
    };

    let res = run_bash(
        &args,
        dir.path(),
        &out_file,
        &ShellEnvPolicy::default(),
        dir.path(),
        40_000,
        CancellationToken::new(),
    )
    .await
    .expect("timeout returns BashResult");

    assert!(res.timed_out);
    assert!(res.output.contains("killed after 1s timeout"));
    assert!(out_file.is_file());

    // Give the kernel a moment to reap, then confirm grandchild PID is dead.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let child_pid: i32 = fs::read_to_string(&pid_file)
        .expect("pid file written")
        .trim()
        .parse()
        .expect("numeric pid");
    let alive = unsafe { libc::kill(child_pid, 0) } == 0;
    assert!(!alive, "grandchild process {child_pid} should be dead");
}

#[tokio::test]
async fn run_bash_aborts_promptly_on_cancel() {
    let dir = tempdir().expect("tempdir");
    let out_file = dir.path().join("cancel.txt");
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        trigger.cancel();
    });

    let args = BashArgs {
        command: "sleep 30".into(),
        description: "Sleep until cancelled".into(),
        timeout_s: 30,
    };
    let err = run_bash(
        &args,
        dir.path(),
        &out_file,
        &ShellEnvPolicy::default(),
        dir.path(),
        40_000,
        cancel,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, CoreError::Cancelled));
}
