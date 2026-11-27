use std::path::Path;

use maestro_core::{Allowlist, ErrorCode, Profile, ProfileGuard, ProjectConfig, ProjectId};
use tempfile::TempDir;

fn personal_allowlist() -> Allowlist {
    Allowlist {
        profile: Profile::Personal,
        binaries: vec![
            "claude".to_owned(),
            "agy".to_owned(),
            "git".to_owned(),
            "cargo".to_owned(),
        ],
        mcp: vec!["context7".to_owned(), "mem0".to_owned()],
        repos: vec!["~/Projects/*".to_owned()],
        workflow_dirs: vec![
            "workflows/personal".to_owned(),
            "~/.config/maestro/personal/workflows".to_owned(),
        ],
    }
}

fn work_allowlist() -> Allowlist {
    Allowlist {
        profile: Profile::Work,
        binaries: vec!["claude".to_owned(), "agy".to_owned(), "git".to_owned()],
        mcp: vec!["context7".to_owned()],
        repos: vec!["~/code/*".to_owned()],
        workflow_dirs: vec![
            "workflows/work".to_owned(),
            "~/.config/maestro/work/workflows".to_owned(),
        ],
    }
}

fn make_project(profile: Profile, repo: &str, mcp: &[&str]) -> ProjectConfig {
    ProjectConfig {
        id: ProjectId::new("maestro").expect("valid project id"),
        name: "maestro".to_owned(),
        profile,
        repo: Some(repo.to_owned()),
        repos: None,
        default_branch: "main".to_owned(),
        workflows: vec!["side-project-feature".to_owned()],
        router: None,
        mcp: mcp.iter().map(|s| (*s).to_owned()).collect(),
        budget: None,
        layout: "default".to_owned(),
        memory: None,
        notify: None,
        check: None,
    }
}

#[test]
fn guard_rejects_allowlist_of_other_profile() {
    let err = ProfileGuard::new(Profile::Personal, work_allowlist())
        .expect_err("personal guard must reject work allowlist");
    assert_eq!(err.code, ErrorCode::ProfileMismatch);

    let err_rev = ProfileGuard::new(Profile::Work, personal_allowlist())
        .expect_err("work guard must reject personal allowlist");
    assert_eq!(err_rev.code, ErrorCode::ProfileMismatch);

    let guard =
        ProfileGuard::new(Profile::Personal, personal_allowlist()).expect("matching allowlist");
    assert_eq!(guard.profile(), Profile::Personal);
}

#[test]
fn guard_rejects_project_of_other_profile() {
    let fake_home = TempDir::new().expect("temp home");
    let guard = ProfileGuard::new(Profile::Personal, personal_allowlist())
        .expect("personal guard")
        .with_home(fake_home.path());

    let work_project = make_project(Profile::Work, "~/Projects/maestro", &["context7"]);
    let err = guard
        .check_project(&work_project)
        .expect_err("personal guard must reject work project");
    assert_eq!(err.code, ErrorCode::ProfileMismatch);

    let valid_project = make_project(Profile::Personal, "~/Projects/maestro", &["context7"]);
    guard
        .check_project(&valid_project)
        .expect("matching personal project should pass");

    let outside_repo = make_project(Profile::Personal, "~/code/other", &["context7"]);
    assert_eq!(
        guard
            .check_project(&outside_repo)
            .expect_err("repo outside allowlist")
            .code,
        ErrorCode::PolicyDenied
    );

    let traversal_repo = make_project(
        Profile::Personal,
        "~/Projects/../code/other",
        &["context7"],
    );
    assert_eq!(
        guard
            .check_project(&traversal_repo)
            .expect_err("path traversal repo")
            .code,
        ErrorCode::PolicyDenied
    );

    let bad_mcp = make_project(Profile::Personal, "~/Projects/maestro", &["forbidden-mcp"]);
    assert_eq!(
        guard
            .check_project(&bad_mcp)
            .expect_err("disallowed mcp")
            .code,
        ErrorCode::PolicyDenied
    );
}

#[test]
fn guard_rejects_workflow_path_outside_profile_dirs() {
    let fake_home = TempDir::new().expect("temp home");
    let fake_repo = TempDir::new().expect("temp repo");
    let guard = ProfileGuard::new(Profile::Personal, personal_allowlist())
        .expect("personal guard")
        .with_home(fake_home.path())
        .with_base_dir(fake_repo.path());

    guard
        .check_workflow(
            Profile::Personal,
            Path::new("workflows/personal/side-project-feature.yaml"),
        )
        .expect("relative personal workflow path");

    guard
        .check_workflow(
            Profile::Personal,
            Path::new("~/.config/maestro/personal/workflows/custom.yaml"),
        )
        .expect("home-relative personal workflow path");

    let wrong_profile = guard
        .check_workflow(
            Profile::Work,
            Path::new("workflows/personal/side-project-feature.yaml"),
        )
        .expect_err("declared profile mismatch");
    assert_eq!(wrong_profile.code, ErrorCode::ProfileMismatch);

    for bad_path in [
        "workflows/work/ticket-to-pr.yaml",
        "workflows/personal/../work/ticket-to-pr.yaml",
        "workflows/personal-extra/sneaky.yaml",
        "~/.config/maestro/work/workflows/ticket-to-pr.yaml",
        "/etc/passwd",
    ] {
        let err = guard
            .check_workflow(Profile::Personal, Path::new(bad_path))
            .expect_err("workflow outside profile dirs must fail");
        assert_eq!(
            err.code,
            ErrorCode::PolicyDenied,
            "expected POLICY_DENIED for {bad_path}"
        );
    }
}

#[test]
fn guard_rejects_binary_and_mcp_not_allowlisted_and_always_tmux() {
    let mut allowlist = work_allowlist();
    allowlist.binaries.push("tmux".to_owned());

    let guard = ProfileGuard::new(Profile::Work, allowlist).expect("work guard");

    guard.check_binary("git").expect("git allowlisted");
    guard
        .check_binary("/usr/bin/git")
        .expect("absolute git resolves basename");
    guard.check_mcp("context7").expect("context7 allowlisted");

    for denied_bin in ["curl", "/usr/bin/rm", "tmux", "/usr/bin/tmux", "TMUX", ""] {
        let err = guard
            .check_binary(denied_bin)
            .expect_err("denied binary must fail");
        assert_eq!(
            err.code,
            ErrorCode::PolicyDenied,
            "expected POLICY_DENIED for binary '{denied_bin}'"
        );
    }

    for denied_mcp in ["mem0", "unknown-server", ""] {
        let err = guard
            .check_mcp(denied_mcp)
            .expect_err("denied mcp must fail");
        assert_eq!(
            err.code,
            ErrorCode::PolicyDenied,
            "expected POLICY_DENIED for mcp '{denied_mcp}'"
        );
    }
}
