#[allow(dead_code)]
#[path = "../src/args.rs"]
mod args;

#[allow(dead_code)]
#[path = "../src/paths.rs"]
mod paths;

#[allow(dead_code)]
#[path = "../src/config_loader.rs"]
mod config_loader;

#[allow(dead_code)]
#[path = "../src/validate_cmd.rs"]
mod validate_cmd;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use clap::Parser;
use maestro_core::Profile;
use tempfile::tempdir;

use crate::args::{resolve_profile_from, Cli, Command as CliCommand, ProjectCommand};
use crate::config_loader::load_profile;
use crate::paths::ConfigPaths;
use crate::validate_cmd::run_validate;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root should canonicalize")
}

fn isolated_paths(root: &Path, profile: Profile) -> ConfigPaths {
    ConfigPaths::from_xdg(
        Some(&root.join("xdg-config")),
        Some(&root.join("xdg-state")),
        Some(&root.join("home")),
        profile,
    )
    .expect("isolated XDG paths should resolve")
}

#[test]
fn cli_requires_profile_flag() {
    let bare = Cli::try_parse_from(["maestro"]).unwrap();
    assert!(bare.profile.is_none());
    assert!(resolve_profile_from(bare.profile, None).is_err());

    let val = Cli::try_parse_from(["maestro", "validate", "wf.yaml"]).unwrap();
    assert!(resolve_profile_from(val.profile, None).is_err());

    let plist = Cli::try_parse_from(["maestro", "project", "list"]).unwrap();
    assert!(resolve_profile_from(plist.profile, None).is_err());

    assert!(Cli::try_parse_from(["maestro", "--profile", "staging"]).is_err());

    let parsed = Cli::try_parse_from(["maestro", "--profile", "personal", "--demo"]).unwrap();
    assert_eq!(parsed.profile, Some(Profile::Personal));
    assert!(parsed.demo);
    assert!(parsed.command.is_none());

    let parsed_new = Cli::try_parse_from([
        "maestro",
        "--profile",
        "work",
        "project",
        "new",
        "work-example",
        "--repo",
        "~/code/work-example",
    ])
    .unwrap();
    assert_eq!(parsed_new.profile, Some(Profile::Work));
    assert!(matches!(
        parsed_new.command,
        Some(CliCommand::Project {
            action: ProjectCommand::New { .. }
        })
    ));

    let dir = tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_maestro"))
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path().join("cfg"))
        .env("XDG_STATE_HOME", dir.path().join("state"))
        .env_remove("MAESTRO_PROFILE")
        .output()
        .expect("maestro binary should execute");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--profile"),
        "expected --profile error, got: {stderr}"
    );
}

#[test]
fn repo_workflows_validate_against_real_allowlists() {
    let root = repo_root();
    let dir = tempdir().unwrap();

    let work_paths = isolated_paths(dir.path(), Profile::Work);
    let work_loaded = load_profile(Profile::Work, &work_paths).unwrap();
    let work_wf = root.join("workflows/work/ticket-to-pr.yaml");
    let work_out = run_validate(&work_wf, &work_loaded, &work_paths, Some(&root), false);
    assert_eq!(
        work_out.exit_code, 0,
        "work workflow invalid: {}",
        work_out.stderr
    );
    assert!(
        work_out.stderr.contains("warning:"),
        "missing agy warning: {}",
        work_out.stderr
    );

    let personal_paths = isolated_paths(dir.path(), Profile::Personal);
    let personal_loaded = load_profile(Profile::Personal, &personal_paths).unwrap();
    let personal_wf = root.join("workflows/personal/side-project-feature.yaml");
    let personal_out = run_validate(
        &personal_wf,
        &personal_loaded,
        &personal_paths,
        Some(&root),
        false,
    );
    assert_eq!(
        personal_out.exit_code, 0,
        "personal workflow invalid: {}",
        personal_out.stderr
    );

    let bin_out = Command::new(env!("CARGO_BIN_EXE_maestro"))
        .current_dir(&root)
        .env("HOME", dir.path().join("home"))
        .env("XDG_CONFIG_HOME", dir.path().join("xdg-config"))
        .env("XDG_STATE_HOME", dir.path().join("xdg-state"))
        .args([
            "--profile",
            "personal",
            "validate",
            "workflows/personal/side-project-feature.yaml",
        ])
        .output()
        .expect("maestro validate should run");
    assert_eq!(bin_out.status.code(), Some(0));
}

#[test]
fn validate_cmd_exits_2_and_lists_issues() {
    let root = repo_root();
    let dir = tempdir().unwrap();
    let invalid_wf = root.join("crates/maestro-engine/tests/fixtures/invalid/many.yaml");

    let work_paths = isolated_paths(dir.path(), Profile::Work);
    let work_loaded = load_profile(Profile::Work, &work_paths).unwrap();

    let text_out = run_validate(&invalid_wf, &work_loaded, &work_paths, Some(&root), false);
    assert_eq!(text_out.exit_code, 2);
    assert!(text_out.stderr.contains("/acceptance/0"));
    assert!(text_out.stderr.contains("/steps/0/run"));
    assert!(text_out.stderr.contains("/steps/0/mcp"));
    assert!(text_out.stderr.contains("/steps/1/id"));
    assert!(text_out.stderr.contains("/steps/1/when"));

    let json_out = run_validate(&invalid_wf, &work_loaded, &work_paths, Some(&root), true);
    assert_eq!(json_out.exit_code, 2);
    let parsed: serde_json::Value =
        serde_json::from_str(&json_out.stderr).expect("invalid --json output should parse");
    assert_eq!(parsed["valid"], serde_json::Value::Bool(false));
    let issues = parsed["issues"].as_array().expect("issues must be array");
    assert!(
        issues.len() >= 5,
        "expected multiple issues, got {issues:?}"
    );

    let bin_out = Command::new(env!("CARGO_BIN_EXE_maestro"))
        .current_dir(&root)
        .env("HOME", dir.path().join("home"))
        .env("XDG_CONFIG_HOME", dir.path().join("xdg-config"))
        .env("XDG_STATE_HOME", dir.path().join("xdg-state"))
        .args([
            "--profile",
            "work",
            "validate",
            "crates/maestro-engine/tests/fixtures/invalid/many.yaml",
        ])
        .output()
        .expect("maestro validate should run");
    assert_eq!(bin_out.status.code(), Some(2));
    let bin_stderr = String::from_utf8_lossy(&bin_out.stderr);
    assert!(bin_stderr.contains("/acceptance/0"));
    assert!(bin_stderr.contains("/steps/0/run"));
}

#[test]
fn validate_works_from_another_directory_with_maestro_home() {
    let root = repo_root();
    let dir = tempdir().unwrap();
    let other_cwd = dir.path().join("elsewhere");
    fs::create_dir_all(&other_cwd).unwrap();

    let bin_out = Command::new(env!("CARGO_BIN_EXE_maestro"))
        .current_dir(&other_cwd)
        .env("HOME", dir.path().join("home"))
        .env("XDG_CONFIG_HOME", dir.path().join("xdg-config"))
        .env("XDG_STATE_HOME", dir.path().join("xdg-state"))
        .env("MAESTRO_HOME", &root)
        .args([
            "--profile",
            "personal",
            "validate",
            "workflows/personal/side-project-feature.yaml",
        ])
        .output()
        .expect("maestro validate should run from another directory");
    assert_eq!(
        bin_out.status.code(),
        Some(0),
        "expected exit 0, stderr: {}",
        String::from_utf8_lossy(&bin_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&bin_out.stdout);
    assert!(
        stdout.contains("valid: side-project-feature"),
        "unexpected stdout: {stdout}"
    );

    let flag_out = Command::new(env!("CARGO_BIN_EXE_maestro"))
        .current_dir(&other_cwd)
        .env("HOME", dir.path().join("home"))
        .env("XDG_CONFIG_HOME", dir.path().join("xdg-config"))
        .env("XDG_STATE_HOME", dir.path().join("xdg-state"))
        .env_remove("MAESTRO_HOME")
        .args([
            "--profile",
            "work",
            "--repo",
            root.to_str().expect("repo root should be valid UTF-8"),
            "validate",
            "workflows/work/ticket-to-pr.yaml",
        ])
        .output()
        .expect("maestro validate --repo should run from another directory");
    assert_eq!(
        flag_out.status.code(),
        Some(0),
        "expected exit 0, stderr: {}",
        String::from_utf8_lossy(&flag_out.stderr)
    );
}
