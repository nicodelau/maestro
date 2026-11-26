use std::path::{Path, PathBuf};

use maestro_core::{Allowlist, JobStatus, Profile, ProfileGuard};
use maestro_engine::{load_workflow, transition, CmpOp, Literal, ValidationContext, WhenExpr};

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .canonicalize()
        .expect("fixtures dir should canonicalize")
}

#[test]
fn plan_keeps_declaration_order_and_parsed_when() {
    let dir = fixtures_dir();
    let allowlist = Allowlist {
        profile: Profile::Personal,
        binaries: vec!["git".to_owned()],
        mcp: vec![],
        repos: vec!["~/Projects/*".to_owned()],
        workflow_dirs: vec![dir.join("valid").to_string_lossy().into_owned()],
    };
    let guard = ProfileGuard::new(Profile::Personal, allowlist).unwrap();
    let allowed_dirs = vec![dir.join("valid")];
    let ctx = ValidationContext {
        guard: &guard,
        allowed_dirs: &allowed_dirs,
    };

    let validated = load_workflow(&dir.join("valid/builtin-context.yaml"), &ctx)
        .expect("builtin-context.yaml should validate");
    let plan = validated.plan();

    assert_eq!(plan.steps.len(), 3);
    assert_eq!(plan.steps[0].id.as_str(), "prep");
    assert_eq!(plan.steps[0].index, 0);
    assert!(plan.steps[0].when.is_none());

    assert_eq!(plan.steps[1].id.as_str(), "review-diff");
    assert_eq!(plan.steps[1].index, 1);
    assert_eq!(
        plan.steps[1].when,
        Some(WhenExpr::Cmp {
            path: vec!["prep".to_owned(), "exit_code".to_owned()],
            op: CmpOp::Eq,
            literal: Literal::Int(0),
        })
    );

    assert_eq!(plan.steps[2].id.as_str(), "finish");
    assert_eq!(plan.steps[2].index, 2);
    assert_eq!(
        plan.steps[2].when,
        Some(WhenExpr::Cmp {
            path: vec!["review-diff".to_owned(), "approved".to_owned()],
            op: CmpOp::Ne,
            literal: Literal::Bool(false),
        })
    );
}

#[test]
fn transition_table_matches_spec() {
    use JobStatus::*;

    let allowed = [
        (Queued, Running),
        (Running, WaitingApproval),
        (Running, Verifying),
        (Running, Done),
        (Running, Blocked),
        (Running, Cancelled),
        (WaitingApproval, Running),
        (WaitingApproval, Blocked),
        (WaitingApproval, Cancelled),
        (Verifying, Done),
        (Verifying, Blocked),
        (Verifying, Running),
        (Blocked, Queued),
        (Blocked, Cancelled),
    ];

    let all = [
        Queued,
        Running,
        WaitingApproval,
        Verifying,
        Done,
        Blocked,
        Cancelled,
    ];

    for from in all {
        for to in all {
            let expected_ok = allowed.contains(&(from, to));
            let res = transition(from, to);
            assert_eq!(
                res.is_ok(),
                expected_ok,
                "transition {from} -> {to} expected ok={expected_ok}"
            );
        }
    }
}
