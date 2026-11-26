use std::path::{Path, PathBuf};

use maestro_core::{Allowlist, ErrorCode, Profile, ProfileGuard};
use maestro_engine::{load_workflow, parse_and_validate, preflight, RunInputs, ValidationContext};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

fn personal_guard() -> ProfileGuard {
    let allowlist = Allowlist {
        profile: Profile::Personal,
        binaries: vec![
            "claude".to_owned(),
            "agy".to_owned(),
            "git".to_owned(),
            "make".to_owned(),
            "cargo".to_owned(),
            "gh".to_owned(),
            "gitleaks".to_owned(),
            "maestro-tools".to_owned(),
            "test".to_owned(),
        ],
        mcp: vec!["context7".to_owned(), "mem0".to_owned()],
        repos: vec!["~/Projects/*".to_owned()],
        workflow_dirs: vec![
            "workflows/personal".to_owned(),
            "crates/maestro-engine/tests/fixtures/exec".to_owned(),
        ],
    };
    ProfileGuard::new(Profile::Personal, allowlist)
        .unwrap()
        .with_base_dir(repo_root())
}

#[test]
fn preflight_rejects_missing_input_unknown_var_bad_out() {
    let root = repo_root();
    let guard = personal_guard();
    let path = root.join("crates/maestro-engine/tests/fixtures/exec/bad-inputs.yaml");
    let ctx = ValidationContext {
        guard: &guard,
        allowed_dirs: &[],
    };
    let wf = load_workflow(&path, &ctx).expect("fixture should pass static validation");

    let issues = preflight(&wf, RunInputs::default(), &guard).unwrap_err();
    assert!(
        issues
            .iter()
            .any(|i| i.code == ErrorCode::WorkflowInvalid && i.pointer == "/inputs/required_msg"),
        "expected missing required input issue, got: {issues:?}"
    );
    assert!(
        issues
            .iter()
            .any(|i| i.code == ErrorCode::WorkflowInvalid && i.pointer == "/steps/0/run"),
        "expected unknown var issue, got: {issues:?}"
    );
    assert!(
        issues
            .iter()
            .any(|i| i.code == ErrorCode::WorkflowInvalid && i.pointer == "/steps/0/out"),
        "expected bad out issue, got: {issues:?}"
    );
}

#[test]
fn preflight_warns_fanout_and_on_conflict() {
    let root = repo_root();
    let guard = personal_guard();
    let path = root.join("crates/maestro-engine/tests/fixtures/exec/fanout.yaml");
    let ctx = ValidationContext {
        guard: &guard,
        allowed_dirs: &[],
    };
    let wf = load_workflow(&path, &ctx).expect("fanout fixture should validate");

    let (_plan, warnings) = preflight(&wf, RunInputs::default(), &guard)
        .expect("preflight should succeed with warnings");
    assert!(
        warnings.iter().any(|w| w.pointer == "/steps/1/fanout"),
        "expected fanout warning, got: {warnings:?}"
    );
    assert!(
        warnings.iter().any(|w| w.pointer == "/steps/1/on_conflict"),
        "expected on_conflict warning, got: {warnings:?}"
    );
}

#[test]
fn inputs_parse_kv_defaults_and_rejects_secret_type() {
    let parsed = RunInputs::parse_kv(&["a=1".to_owned(), "b=hello world".to_owned()]).unwrap();
    assert_eq!(parsed.get("a"), Some("1"));
    assert_eq!(parsed.get("b"), Some("hello world"));

    let missing_eq = RunInputs::parse_kv(&["nope".to_owned()]).unwrap_err();
    assert_eq!(missing_eq.code, ErrorCode::WorkflowInvalid);

    let dup = RunInputs::parse_kv(&["a=1".to_owned(), "a=2".to_owned()]).unwrap_err();
    assert_eq!(dup.code, ErrorCode::WorkflowInvalid);

    let root = repo_root();
    let guard = personal_guard();
    let yaml = r#"
name: secret-input
profile: personal
inputs:
  api_key: { type: secret, required: false }
steps:
  - id: status
    run: git status --short
"#;
    let origin = root.join("crates/maestro-engine/tests/fixtures/exec/secret.yaml");
    let ctx = ValidationContext {
        guard: &guard,
        allowed_dirs: &[],
    };
    let wf = parse_and_validate(yaml, &origin, &ctx).expect("schema allows string type");
    let issues = preflight(&wf, RunInputs::default(), &guard).unwrap_err();
    assert!(
        issues
            .iter()
            .any(|i| i.code == ErrorCode::WorkflowInvalid && i.pointer == "/inputs/api_key/type"),
        "expected secret type rejection, got: {issues:?}"
    );
}

#[test]
fn hello_e2e_validates_and_preflights_with_personal_allowlist() {
    let root = repo_root();
    let allowlist_raw = std::fs::read_to_string(root.join("profiles/personal/allowlist.toml"))
        .expect("personal allowlist");
    let allowlist = maestro_core::Allowlist::from_toml(&allowlist_raw).expect("parse allowlist");
    let guard = ProfileGuard::new(Profile::Personal, allowlist)
        .unwrap()
        .with_base_dir(&root);

    let path = root.join("workflows/personal/hello-e2e.yaml");
    let ctx = ValidationContext {
        guard: &guard,
        allowed_dirs: &[],
    };
    let wf = load_workflow(&path, &ctx).expect("hello-e2e.yaml must validate");
    let (plan, warnings) =
        preflight(&wf, RunInputs::default(), &guard).expect("hello-e2e.yaml must preflight");
    assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
    assert_eq!(
        plan.resolved_inputs().get("task").map(String::as_str),
        Some("Create a file hello.txt in the repo root containing exactly: hola maestro")
    );
}
