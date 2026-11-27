use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;
use std::process::Command;

use maestro_adapters::{Adapter, AgyAdapter};
use maestro_core::{AgentKind, ErrorCode, ExitStatusInfo, Outcome};
use maestro_engine::exec::approval::format_permission_approval_summary;
use maestro_engine::exec::context::{
    build_context_bundle, read_repo_file, role_template, ContextRequest, ITEM_MAX_BYTES,
};
use maestro_engine::{InputSpec, Role};
use tempfile::tempdir;

#[tokio::test]
async fn context_bundle_inlines_refs_with_caps_and_blocks_sensitive_repo_files() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let job_dir = repo.join(".maestro/j1");
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::create_dir_all(&job_dir).unwrap();

    fs::write(repo.join(".env.local"), "SECRET=1").unwrap();
    fs::write(repo.join("key.pem"), "PEM").unwrap();
    fs::write(repo.join("id_rsa"), "RSA").unwrap();
    fs::write(repo.join("my_secret.txt"), "SEC").unwrap();
    fs::write(repo.join(".git/config"), "git").unwrap();

    for blocked in [
        ".env.local",
        "key.pem",
        "id_rsa",
        "my_secret.txt",
        ".git/config",
        "../outside",
    ] {
        let err = read_repo_file(&repo, blocked).unwrap_err();
        assert_eq!(
            err.code,
            ErrorCode::PolicyDenied,
            "expected PolicyDenied for '{blocked}'"
        );
    }

    let big = "a".repeat(ITEM_MAX_BYTES + 123);
    fs::write(job_dir.join("big.txt"), &big).unwrap();

    let mut prior = HashSet::new();
    prior.insert("big.txt".to_owned());
    let refs = vec!["big.txt".to_owned()];
    let input_specs = BTreeMap::new();
    let resolved_inputs = BTreeMap::new();

    let expanded_outputs = BTreeMap::new();
    let bundle = build_context_bundle(ContextRequest {
        role: Role::Summarize,
        skill: Some("my-skill"),
        refs: &refs,
        extra_refs: &[],
        prior_outputs: &prior,
        expanded_outputs: &expanded_outputs,
        input_specs: &input_specs,
        resolved_inputs: &resolved_inputs,
        repo_root: &repo,
        job_dir: &job_dir,
        last_run_failure: None,
        job_repos: &[],
    })
    .await
    .unwrap();

    assert!(bundle.prompt.contains("skill: my-skill"));
    assert!(bundle.prompt.contains("[truncado 123 bytes]"));
    assert_eq!(bundle.warnings.len(), 1);
    assert!(bundle.prompt_version.starts_with("sha256:"));

    // Exceeding 128 KiB total context returns BUDGET_EXCEEDED
    for i in 0..5 {
        let name = format!("chunk{i}.txt");
        fs::write(job_dir.join(&name), "x".repeat(ITEM_MAX_BYTES)).unwrap();
        prior.insert(name);
    }
    let too_many_refs = vec![
        "chunk0.txt".to_owned(),
        "chunk1.txt".to_owned(),
        "chunk2.txt".to_owned(),
        "chunk3.txt".to_owned(),
        "chunk4.txt".to_owned(),
    ];
    let err = build_context_bundle(ContextRequest {
        role: Role::Summarize,
        skill: None,
        refs: &too_many_refs,
        extra_refs: &[],
        prior_outputs: &prior,
        expanded_outputs: &expanded_outputs,
        input_specs: &input_specs,
        resolved_inputs: &resolved_inputs,
        repo_root: &repo,
        job_dir: &job_dir,
        last_run_failure: None,
        job_repos: &[],
    })
    .await
    .err()
    .expect("exceeding 128 KiB must fail");
    assert_eq!(err.code, ErrorCode::BudgetExceeded);
}

#[tokio::test]
async fn context_diff_and_test_failures_trim() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let job_dir = repo.join(".maestro/j1");
    fs::create_dir_all(&job_dir).unwrap();

    assert!(Command::new("git")
        .args(["init"])
        .current_dir(&repo)
        .output()
        .unwrap()
        .status
        .success());
    assert!(Command::new("git")
        .args(["config", "user.email", "test@example.com"])
        .current_dir(&repo)
        .output()
        .unwrap()
        .status
        .success());
    assert!(Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(&repo)
        .output()
        .unwrap()
        .status
        .success());
    fs::write(repo.join("a.txt"), "one\n").unwrap();
    assert!(Command::new("git")
        .args(["add", "a.txt"])
        .current_dir(&repo)
        .output()
        .unwrap()
        .status
        .success());
    assert!(Command::new("git")
        .args(["commit", "-m", "init"])
        .current_dir(&repo)
        .output()
        .unwrap()
        .status
        .success());

    fs::write(repo.join("a.txt"), "two\n").unwrap();

    let prior = HashSet::new();
    let input_specs: BTreeMap<String, InputSpec> = BTreeMap::new();
    let resolved_inputs = BTreeMap::new();
    let refs = vec!["diff".to_owned(), "test_failures:trim(2)".to_owned()];

    let expanded_outputs = BTreeMap::new();
    let bundle = build_context_bundle(ContextRequest {
        role: Role::Implement,
        skill: None,
        refs: &refs,
        extra_refs: &[],
        prior_outputs: &prior,
        expanded_outputs: &expanded_outputs,
        input_specs: &input_specs,
        resolved_inputs: &resolved_inputs,
        repo_root: &repo,
        job_dir: &job_dir,
        last_run_failure: Some("line1\nline2\nline3\nline4"),
        job_repos: &[],
    })
    .await
    .unwrap();

    assert!(bundle.prompt.contains("+two"));
    assert!(bundle.prompt.contains("line1\nline2"));
    assert!(!bundle.prompt.contains("line3"));
}

#[test]
fn prompts_forbid_shell_commands_for_implement_and_spec() {
    let implement = role_template(Role::Implement);
    assert!(implement.contains("file edit/write tools"));
    assert!(implement.contains("run_command"));

    let spec = role_template(Role::Spec);
    assert!(spec.contains("file edits"));
    assert!(spec.contains("shell commands"));
}

#[test]
fn agy_done_command_denial_fixture_formats_exact_command_summary() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/agy/permission-denied-command-done.jsonl");
    let stdout = fs::read_to_string(fixture).expect("read agy fixture");

    let mut parser = AgyAdapter.new_parser("gemini-4-hydrogen-medium");
    for line in stdout.lines() {
        let _ = parser.feed_line(line);
    }
    let res = parser.finish(ExitStatusInfo::exited(0), "", 500);

    assert_eq!(res.outcome, Outcome::Failure(ErrorCode::PolicyDenied));
    let summary = format_permission_approval_summary(
        AgentKind::Agy,
        &res.permission_denials,
        &res.denied_tool_rules,
    );
    assert_eq!(summary, "comando: printf probe > /tmp/agyprobe/p.txt");
}
