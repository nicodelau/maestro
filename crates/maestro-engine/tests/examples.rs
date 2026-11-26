use std::path::{Path, PathBuf};

use maestro_core::{Allowlist, Profile, ProfileGuard};
use maestro_engine::{
    is_schema_valid_draft_2020_12, load_workflow, parse_and_validate, ValidationContext,
    WORKFLOW_SCHEMA_JSON,
};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root should canonicalize")
}

fn personal_allowlist() -> Allowlist {
    Allowlist {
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
            "crates/maestro-engine/tests/fixtures/valid".to_owned(),
        ],
    }
}

fn work_allowlist() -> Allowlist {
    Allowlist {
        profile: Profile::Work,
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
        mcp: vec!["context7".to_owned()],
        repos: vec!["~/code/*".to_owned()],
        workflow_dirs: vec!["workflows/work".to_owned()],
    }
}

#[test]
fn schema_file_is_valid_draft_2020_12() {
    let root = repo_root();
    let on_disk = std::fs::read_to_string(root.join("schemas/workflow.schema.json"))
        .expect("schemas/workflow.schema.json should exist");
    assert_eq!(on_disk, WORKFLOW_SCHEMA_JSON);

    let val: serde_json::Value =
        serde_json::from_str(&on_disk).expect("schema should be valid JSON");
    assert_eq!(
        val.get("$schema").and_then(|v| v.as_str()),
        Some("https://json-schema.org/draft/2020-12/schema")
    );
    assert!(
        is_schema_valid_draft_2020_12(),
        "schema must be valid Draft 2020-12"
    );
}

#[test]
fn minimal_workflow_is_valid() {
    let root = repo_root();
    let guard = ProfileGuard::new(Profile::Personal, personal_allowlist())
        .unwrap()
        .with_base_dir(&root);
    let path = root.join("crates/maestro-engine/tests/fixtures/valid/minimal.yaml");
    let ctx = ValidationContext {
        guard: &guard,
        allowed_dirs: &[],
    };
    let validated = load_workflow(&path, &ctx).expect("minimal.yaml must be valid");
    assert_eq!(validated.workflow().name, "minimal");
    assert_eq!(validated.workflow().steps.len(), 2);
}

#[test]
fn repo_example_workflows_are_valid() {
    let root = repo_root();

    let work_guard = ProfileGuard::new(Profile::Work, work_allowlist())
        .unwrap()
        .with_base_dir(&root);
    let work_ctx = ValidationContext {
        guard: &work_guard,
        allowed_dirs: &[],
    };
    let work_path = root.join("workflows/work/ticket-to-pr.yaml");
    let work_yaml =
        std::fs::read_to_string(&work_path).expect("ticket-to-pr.yaml should be readable");
    let work_wf = parse_and_validate(&work_yaml, &work_path, &work_ctx)
        .expect("workflows/work/ticket-to-pr.yaml must be valid");
    assert_eq!(work_wf.workflow().name, "ticket-to-pr");

    let personal_guard = ProfileGuard::new(Profile::Personal, personal_allowlist())
        .unwrap()
        .with_base_dir(&root);
    let personal_ctx = ValidationContext {
        guard: &personal_guard,
        allowed_dirs: &[],
    };
    let personal_path = root.join("workflows/personal/side-project-feature.yaml");
    let personal_yaml = std::fs::read_to_string(&personal_path)
        .expect("side-project-feature.yaml should be readable");
    let personal_wf = parse_and_validate(&personal_yaml, &personal_path, &personal_ctx)
        .expect("workflows/personal/side-project-feature.yaml must be valid");
    assert_eq!(personal_wf.workflow().name, "side-project-feature");
}
