use std::path::{Path, PathBuf};

use maestro_core::{Allowlist, Profile, ProfileGuard};
use maestro_engine::{load_workflow, Rule, ValidationContext, ValidationIssue};

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .canonicalize()
        .expect("fixtures dir should canonicalize")
}

fn personal_guard() -> (ProfileGuard, Vec<PathBuf>) {
    let dir = fixtures_dir();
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
        ],
        mcp: vec!["context7".to_owned(), "mem0".to_owned()],
        repos: vec!["~/Projects/*".to_owned()],
        workflow_dirs: vec![
            dir.join("valid").to_string_lossy().into_owned(),
            dir.join("invalid").to_string_lossy().into_owned(),
        ],
    };
    let guard = ProfileGuard::new(Profile::Personal, allowlist).unwrap();
    let allowed_dirs = vec![dir.join("valid"), dir.join("invalid")];
    (guard, allowed_dirs)
}

fn validate_invalid(rel: &str) -> Vec<ValidationIssue> {
    let (guard, allowed_dirs) = personal_guard();
    let ctx = ValidationContext {
        guard: &guard,
        allowed_dirs: &allowed_dirs,
    };
    let path = fixtures_dir().join("invalid").join(rel);
    load_workflow(&path, &ctx).expect_err(&format!("expected {rel} to fail validation"))
}

#[test]
fn rejects_unknown_field() {
    let issues = validate_invalid("unknown-field.yaml");
    assert!(issues.iter().any(|i| i.rule == Rule::Schema));
}

#[test]
fn rejects_step_with_two_kinds() {
    let issues = validate_invalid("run-and-role.yaml");
    assert!(issues
        .iter()
        .any(|i| i.rule == Rule::Schema && i.pointer.starts_with("/steps/0")));
}

#[test]
fn rejects_step_without_kind() {
    let issues = validate_invalid("no-kind.yaml");
    assert!(issues
        .iter()
        .any(|i| i.rule == Rule::Schema && i.pointer.starts_with("/steps/0")));
}

#[test]
fn rejects_duplicate_step_ids() {
    let issues = validate_invalid("dup-ids.yaml");
    assert!(issues
        .iter()
        .any(|i| i.rule == Rule::DuplicateStepId && i.pointer == "/steps/1/id"));
}

#[test]
fn rejects_unknown_role() {
    let issues = validate_invalid("bad-role.yaml");
    assert!(issues
        .iter()
        .any(|i| i.rule == Rule::Schema && i.pointer == "/steps/0/role"));
}

#[test]
fn rejects_fanout_max_above_3_and_missing_nested_step() {
    let issues = validate_invalid("fanout.yaml");
    assert!(issues
        .iter()
        .any(|i| i.rule == Rule::FanoutMaxExceeded && i.pointer == "/steps/0/fanout/max"));
    assert!(issues
        .iter()
        .any(|i| i.rule == Rule::Schema && i.pointer == "/steps/0"));
}

#[test]
fn rejects_when_bad_syntax_and_forward_reference() {
    let issues = validate_invalid("when.yaml");
    assert!(issues
        .iter()
        .any(|i| i.rule == Rule::UnknownStepRef && i.pointer == "/steps/0/when"));
    assert!(issues
        .iter()
        .any(|i| i.rule == Rule::WhenSyntax && i.pointer == "/steps/1/when"));
}

#[test]
fn rejects_on_fail_unknown_retry_with_and_max_above_3() {
    let issues = validate_invalid("on-fail.yaml");
    assert!(issues
        .iter()
        .any(|i| i.rule == Rule::UnknownStepRef && i.pointer == "/steps/0/on_fail/retry_with"));
    assert!(issues
        .iter()
        .any(|i| i.rule == Rule::Schema && i.pointer == "/steps/0/on_fail/max"));
}

#[test]
fn rejects_budget_zero() {
    let issues = validate_invalid("budget-zero.yaml");
    assert!(issues
        .iter()
        .any(|i| i.rule == Rule::Schema && i.pointer == "/steps/0/budget/tokens"));
}

#[test]
fn rejects_idempotency_on_non_run_step() {
    let issues = validate_invalid("idempotency.yaml");
    assert!(issues
        .iter()
        .any(|i| i.rule == Rule::IdempotencyNotOnRun && i.pointer == "/steps/0/idempotency"));
}

#[test]
fn rejects_mcp_on_run_step_and_not_allowlisted() {
    let issues = validate_invalid("mcp.yaml");
    assert!(issues
        .iter()
        .any(|i| i.rule == Rule::McpOnNonLlmStep && i.pointer == "/steps/0/mcp"));
    assert!(issues
        .iter()
        .any(|i| i.rule == Rule::McpNotAllowed && i.pointer == "/steps/1/mcp/0"));
}

#[test]
fn rejects_run_binary_not_allowlisted() {
    let issues = validate_invalid("binary.yaml");
    assert!(issues
        .iter()
        .any(|i| i.rule == Rule::BinaryNotAllowed && i.pointer == "/steps/0/run"));
}

#[test]
fn rejects_context_ref_to_unknown_artifact() {
    let issues = validate_invalid("context.yaml");
    assert!(issues
        .iter()
        .any(|i| i.rule == Rule::ContextRefUnknown && i.pointer == "/steps/0/context/0"));
}

#[test]
fn accepts_builtin_context_refs() {
    let (guard, allowed_dirs) = personal_guard();
    let ctx = ValidationContext {
        guard: &guard,
        allowed_dirs: &allowed_dirs,
    };
    let path = fixtures_dir().join("valid/builtin-context.yaml");
    let validated = load_workflow(&path, &ctx).expect("builtin-context.yaml must be valid");
    assert_eq!(validated.workflow().steps.len(), 3);
}

#[test]
fn rejects_acceptance_not_ending_in_question_mark_or_blank() {
    let issues = validate_invalid("acceptance.yaml");
    assert!(issues
        .iter()
        .any(|i| i.rule == Rule::AcceptanceNotYesNo && i.pointer == "/acceptance/0"));
    assert!(issues
        .iter()
        .any(|i| i.rule == Rule::AcceptanceNotYesNo && i.pointer == "/acceptance/1"));
    assert!(issues
        .iter()
        .any(|i| i.rule == Rule::AcceptanceNotYesNo && i.pointer == "/steps/0/acceptance/0"));
}

#[test]
fn rejects_workflow_of_other_profile() {
    let issues = validate_invalid("other-profile.yaml");
    assert!(issues
        .iter()
        .any(|i| i.rule == Rule::ProfileMismatch && i.pointer == "/profile"));
}

#[test]
fn collects_all_issues_with_json_pointers() {
    let issues = validate_invalid("many.yaml");
    let rules: Vec<Rule> = issues.iter().map(|i| i.rule).collect();
    assert!(rules.contains(&Rule::ProfileMismatch));
    assert!(rules.contains(&Rule::AcceptanceNotYesNo));
    assert!(rules.contains(&Rule::BinaryNotAllowed));
    assert!(rules.contains(&Rule::McpOnNonLlmStep));
    assert!(rules.contains(&Rule::DuplicateStepId));
    assert!(rules.contains(&Rule::WhenSyntax));
    assert!(rules.contains(&Rule::IdempotencyNotOnRun));
    assert!(rules.contains(&Rule::ContextRefUnknown));
    assert!(issues.iter().all(|i| i.pointer.starts_with('/')));
}
