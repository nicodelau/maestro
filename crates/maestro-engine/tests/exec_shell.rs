use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use maestro_core::{Allowlist, ErrorCode, Profile, ProfileGuard};
use maestro_engine::exec::shell::{
    build_segment_spec, check_arg_path_in_repo, parse_run_command, resolve_binary_in_path,
};
use tempfile::tempdir;

fn test_guard() -> ProfileGuard {
    let allowlist = Allowlist {
        profile: Profile::Personal,
        binaries: vec!["git".to_owned(), "test".to_owned(), "cargo".to_owned()],
        mcp: vec![],
        repos: vec!["~/Projects/*".to_owned()],
        workflow_dirs: vec!["workflows/personal".to_owned()],
    };
    ProfileGuard::new(Profile::Personal, allowlist).unwrap()
}

#[test]
fn shell_allows_and_and_rejects_pipes_redirects_semicolons_subshells() {
    let guard = test_guard();

    let ok = parse_run_command("git status --short && test -f hello.txt", &guard).unwrap();
    assert_eq!(ok.len(), 2);
    assert_eq!(ok[0].program, "git");
    assert_eq!(ok[1].program, "test");

    for bad in [
        "git status | cat",
        "git status || test -f a",
        "git status; test -f a",
        "git status &",
        "git status > out.txt",
        "git status < in.txt",
        "git status `whoami`",
        "git status $(whoami)",
        "git status\ntest -f a",
    ] {
        let err = parse_run_command(bad, &guard).unwrap_err();
        assert_eq!(
            err.0,
            ErrorCode::PolicyDenied,
            "expected PolicyDenied for '{bad}', got {err:?}"
        );
    }
}

#[test]
fn shell_substitution_never_resplits_tokens() {
    let guard = test_guard();
    let segs = parse_run_command("git commit -m ${msg}", &guard).unwrap();
    assert_eq!(segs.len(), 1);

    let tmp = tempdir().unwrap();
    let mut vars = BTreeMap::new();
    vars.insert("msg".to_owned(), "hello world; rm -rf / | cat".to_owned());

    let path_env = std::env::var("PATH").unwrap_or_default();
    let spec = build_segment_spec(
        &segs[0],
        &vars,
        tmp.path(),
        &path_env,
        None,
        Duration::from_secs(30),
    )
    .unwrap();

    assert_eq!(
        spec.args,
        vec![
            "commit".to_owned(),
            "-m".to_owned(),
            "hello world; rm -rf / | cat".to_owned()
        ]
    );
}

#[test]
fn shell_rejects_non_allowlisted_path_qualified_and_tmux() {
    let guard = test_guard();

    for cmd in [
        "rm -rf .",
        "/usr/bin/git status",
        "./git status",
        "tmux list-sessions",
        "${bin} status",
    ] {
        let err = parse_run_command(cmd, &guard).unwrap_err();
        assert_eq!(
            err.0,
            ErrorCode::PolicyDenied,
            "expected PolicyDenied for '{cmd}', got {err:?}"
        );
    }
}

#[test]
fn shell_rejects_path_args_outside_repo() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(repo.join("src")).unwrap();
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).unwrap();

    assert!(check_arg_path_in_repo(".", &repo, Some(&home)).is_ok());
    assert!(check_arg_path_in_repo("./src/main.rs", &repo, Some(&home)).is_ok());
    assert!(check_arg_path_in_repo("--short", &repo, Some(&home)).is_ok());

    for outside in [
        "/etc/passwd",
        "../secret.txt",
        "..",
        "~/secret.txt",
        "--file=../secret.txt",
    ] {
        let err = check_arg_path_in_repo(outside, &repo, Some(&home)).unwrap_err();
        assert_eq!(
            err.code,
            ErrorCode::PolicyDenied,
            "expected PolicyDenied for '{outside}'"
        );
    }
}

#[test]
fn shell_ignores_relative_and_in_repo_path_entries() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let repo_bin = repo.join("bin");
    let safe_bin = tmp.path().join("safe_bin");
    fs::create_dir_all(&repo_bin).unwrap();
    fs::create_dir_all(&safe_bin).unwrap();

    let fake_in_repo = repo_bin.join("mytool");
    let fake_safe = safe_bin.join("mytool");
    fs::write(&fake_in_repo, "#!/bin/sh\nexit 1\n").unwrap();
    fs::write(&fake_safe, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&fake_in_repo, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&fake_safe, fs::Permissions::from_mode(0o755)).unwrap();

    let path_env = format!("./bin:{}:{}", repo_bin.display(), safe_bin.display());
    let resolved = resolve_binary_in_path("mytool", &path_env, &repo).unwrap();
    assert_eq!(resolved, fake_safe);

    let only_bad_path = format!("relative/dir:{}", repo_bin.display());
    let err = resolve_binary_in_path("mytool", &only_bad_path, &repo).unwrap_err();
    assert_eq!(err.code, ErrorCode::PolicyDenied);
}

#[test]
fn shell_rejects_dotdot_inside_args() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(repo.join("src")).unwrap();
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).unwrap();

    for allowed in [
        "src/../src/main.rs",
        "-osrc/out.txt",
        "--opt=src/out.txt",
        "HEAD~1",
    ] {
        assert!(
            check_arg_path_in_repo(allowed, &repo, Some(&home)).is_ok(),
            "expected '{allowed}' to be allowed inside repo"
        );
    }

    for outside in [
        "src/../../x",
        "a/b/../../../escape.txt",
        "-o../x",
        "-osrc/../../x",
        "-o/etc/passwd",
        "-o~/secret",
        "-o..",
        "--opt=src/../../x",
        "--opt=../x",
        "--opt=~/secret",
        "OUT=../../x",
    ] {
        let err = check_arg_path_in_repo(outside, &repo, Some(&home)).unwrap_err();
        assert_eq!(
            err.code,
            ErrorCode::PolicyDenied,
            "expected PolicyDenied for '{outside}'"
        );
    }
}

#[test]
fn shell_rejects_dotdot_on_lhs_of_equals() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(repo.join("src")).unwrap();
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).unwrap();

    for allowed in [
        "src/a.txt=val",
        "src/../src/a.txt=val",
        "--opt=src/out.txt",
        "KEY=value",
    ] {
        assert!(
            check_arg_path_in_repo(allowed, &repo, Some(&home)).is_ok(),
            "expected '{allowed}' to be allowed inside repo"
        );
    }

    for outside in [
        "../x=1",
        "..=1",
        "src/../../x=1",
        "/etc/passwd=1",
        "~/secret=1",
        "-o../x=1",
        "a=b=../../x",
    ] {
        let err = check_arg_path_in_repo(outside, &repo, Some(&home)).unwrap_err();
        assert_eq!(
            err.code,
            ErrorCode::PolicyDenied,
            "expected PolicyDenied for '{outside}'"
        );
    }
}
