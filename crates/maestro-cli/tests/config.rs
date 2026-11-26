#[allow(dead_code)]
#[path = "../src/paths.rs"]
mod paths;

#[allow(dead_code)]
#[path = "../src/config_loader.rs"]
mod config_loader;

use std::fs;
use std::path::{Path, PathBuf};

use maestro_core::{ErrorCode, Profile, ProjectId};
use tempfile::tempdir;

use crate::config_loader::{load_profile, load_project_file, load_projects};
use crate::paths::{resolve_maestro_home_from, resolve_workflow_path_from, ConfigPaths};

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
fn paths_are_profile_scoped_under_xdg() {
    let dir = tempdir().unwrap();
    let cfg = dir.path().join("cfg");
    let state = dir.path().join("state");
    let home = dir.path().join("home");

    let work = ConfigPaths::from_xdg(Some(&cfg), Some(&state), Some(&home), Profile::Work).unwrap();
    let personal =
        ConfigPaths::from_xdg(Some(&cfg), Some(&state), Some(&home), Profile::Personal).unwrap();

    assert_eq!(work.config_root, cfg.join("maestro/work"));
    assert_eq!(work.state_root, state.join("maestro/work"));
    assert_eq!(personal.config_root, cfg.join("maestro/personal"));
    assert_eq!(personal.state_root, state.join("maestro/personal"));
    assert_ne!(work.config_root, personal.config_root);
    assert_ne!(work.state_root, personal.state_root);

    let proj = ProjectId::new("demo").unwrap();
    assert_eq!(
        personal.project_file(&proj),
        cfg.join("maestro/personal/projects/demo.yaml")
    );
    assert_eq!(
        personal.sqlite_db(),
        state.join("maestro/personal/maestro.sqlite")
    );
    assert_eq!(
        personal.session_json(),
        state.join("maestro/personal/session.json")
    );

    let fallback = ConfigPaths::from_xdg(None, None, Some(&home), Profile::Personal).unwrap();
    assert_eq!(fallback.config_root, home.join(".config/maestro/personal"));
    assert_eq!(
        fallback.state_root,
        home.join(".local/state/maestro/personal")
    );
}

#[test]
fn config_loads_embedded_profile_defaults() {
    let dir = tempdir().unwrap();

    let work_paths = isolated_paths(dir.path(), Profile::Work);
    let work = load_profile(Profile::Work, &work_paths).unwrap();
    assert_eq!(work.profile.name, Profile::Work);
    assert_eq!(work.profile.accent, "amber");
    assert_eq!(work.profile.agy.max_procs, 3);
    assert_eq!(work.profile.agy.max_agy_per_project, 2);
    assert_eq!(work.profile.claude.max_procs, 1);
    assert_eq!(work.theme.accent, "#F5A623");
    assert_eq!(work.guard.allowlist().mcp, ["context7"]);
    assert_eq!(work.router.resolve_model("claude.top").unwrap(), "opus");
    assert_eq!(
        work.router.resolve_model("agy.neon").unwrap(),
        "gemini-4-neon-xhigh"
    );
    assert_eq!(work.router.fallback_on, [ErrorCode::QuotaExhausted]);

    let personal_paths = isolated_paths(dir.path(), Profile::Personal);
    let personal = load_profile(Profile::Personal, &personal_paths).unwrap();
    assert_eq!(personal.profile.name, Profile::Personal);
    assert_eq!(personal.profile.accent, "teal");
    assert_eq!(personal.theme.accent, "#2EC4B6");
    assert_eq!(personal.guard.allowlist().mcp, ["context7", "mem0"]);
    assert_eq!(
        personal.router.resolve_model("claude.cheap").unwrap(),
        "haiku"
    );
}

#[test]
fn user_overlay_deep_merges_router_models() {
    let dir = tempdir().unwrap();
    let paths = isolated_paths(dir.path(), Profile::Personal);
    fs::create_dir_all(&paths.config_root).unwrap();

    fs::write(
        paths.router_yaml(),
        "models:\n  claude.top: claude-opus-custom\n",
    )
    .unwrap();
    fs::write(paths.allowlist_toml(), "mcp = [\"context7\"]\n").unwrap();

    let loaded = load_profile(Profile::Personal, &paths).unwrap();
    assert_eq!(
        loaded.router.resolve_model("claude.top").unwrap(),
        "claude-opus-custom"
    );
    assert_eq!(
        loaded.router.resolve_model("claude.cheap").unwrap(),
        "haiku"
    );
    assert_eq!(
        loaded.router.resolve_model("agy.neon").unwrap(),
        "gemini-4-neon-xhigh"
    );
    assert_eq!(
        loaded.router.resolve_model("agy.hydrogen").unwrap(),
        "gemini-4-hydrogen-medium"
    );
    assert_eq!(loaded.router.fallback_on, [ErrorCode::QuotaExhausted]);
    assert_eq!(loaded.guard.allowlist().mcp, ["context7"]);
}

#[test]
fn overlay_cannot_change_profile_name() {
    let dir = tempdir().unwrap();

    let personal_paths = isolated_paths(dir.path(), Profile::Personal);
    fs::create_dir_all(&personal_paths.config_root).unwrap();
    fs::write(personal_paths.profile_toml(), "name = \"work\"\n").unwrap();

    let err = load_profile(Profile::Personal, &personal_paths).unwrap_err();
    assert_eq!(err.code, ErrorCode::ProfileMismatch);

    let work_paths = isolated_paths(dir.path(), Profile::Work);
    fs::create_dir_all(&work_paths.config_root).unwrap();
    fs::write(work_paths.allowlist_toml(), "profile = \"personal\"\n").unwrap();

    let err = load_profile(Profile::Work, &work_paths).unwrap_err();
    assert_eq!(err.code, ErrorCode::ProfileMismatch);
}

#[test]
fn session_never_reads_other_profile_config_dir() {
    let dir = tempdir().unwrap();
    let work_paths = isolated_paths(dir.path(), Profile::Work);
    let personal_paths = isolated_paths(dir.path(), Profile::Personal);

    fs::create_dir_all(work_paths.projects_dir()).unwrap();
    fs::write(work_paths.profile_toml(), "{{{broken toml").unwrap();
    fs::write(work_paths.allowlist_toml(), "{{{broken toml").unwrap();
    fs::write(work_paths.theme_toml(), "{{{broken toml").unwrap();
    fs::write(work_paths.router_yaml(), ": : : [broken yaml").unwrap();
    fs::write(work_paths.mcp_json(), "{broken json").unwrap();
    fs::copy(
        repo_root().join("projects/examples/work-example.yaml"),
        work_paths.projects_dir().join("work-example.yaml"),
    )
    .unwrap();

    let personal = load_profile(Profile::Personal, &personal_paths).unwrap();
    assert_eq!(personal.profile.name, Profile::Personal);

    let (projects, errors) = load_projects(&personal_paths, &personal);
    assert!(projects.is_empty());
    assert!(errors.is_empty());
}

#[test]
fn project_of_other_profile_is_rejected() {
    let dir = tempdir().unwrap();
    let work_example = repo_root().join("projects/examples/work-example.yaml");

    let work_paths = isolated_paths(dir.path(), Profile::Work);
    let work = load_profile(Profile::Work, &work_paths).unwrap();
    let work_guard = work.guard.clone().with_home(dir.path());
    let loaded_work = load_project_file(&work_example, &work.profile, &work_guard).unwrap();
    assert_eq!(loaded_work.id.as_str(), "work-example");
    assert_eq!(loaded_work.profile, Profile::Work);

    let personal_paths = isolated_paths(dir.path(), Profile::Personal);
    let personal = load_profile(Profile::Personal, &personal_paths).unwrap();
    let personal_guard = personal.guard.clone().with_home(dir.path());
    let err = load_project_file(&work_example, &personal.profile, &personal_guard).unwrap_err();
    assert_eq!(err.code, ErrorCode::ProfileMismatch);

    fs::create_dir_all(personal_paths.projects_dir()).unwrap();
    let dst = personal_paths.projects_dir().join("work-example.yaml");
    fs::copy(&work_example, dst).unwrap();
    let (projects, errors) = load_projects(&personal_paths, &personal);
    assert!(projects.is_empty());
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].1.code, ErrorCode::ProfileMismatch);
}

fn make_fake_maestro_home(root: &Path) {
    fs::create_dir_all(root.join("profiles")).unwrap();
    fs::create_dir_all(root.join("schemas")).unwrap();
    fs::write(root.join("schemas/workflow.schema.json"), "{}").unwrap();
}

#[test]
fn maestro_home_flag_wins_over_env() {
    let dir = tempdir().unwrap();
    let flag = dir.path().join("flag");
    let env = dir.path().join("env");
    let cwd = dir.path().join("cwd");
    make_fake_maestro_home(&flag);
    make_fake_maestro_home(&env);
    make_fake_maestro_home(&cwd);

    let root = repo_root();
    let resolved =
        resolve_maestro_home_from(Some(&flag), Some(&env), Some(&cwd), Some(&root)).unwrap();
    assert_eq!(resolved, flag.canonicalize().unwrap());
}

#[test]
fn maestro_home_env_used_when_no_flag() {
    let dir = tempdir().unwrap();
    let env_home = dir.path().join("from-env");
    let cwd_home = dir.path().join("from-cwd");
    make_fake_maestro_home(&env_home);
    make_fake_maestro_home(&cwd_home);

    let root = repo_root();
    let resolved =
        resolve_maestro_home_from(None, Some(&env_home), Some(&cwd_home), Some(&root)).unwrap();
    assert_eq!(resolved, env_home.canonicalize().unwrap());
}

#[test]
fn maestro_home_found_from_subdirectory() {
    let dir = tempdir().unwrap();
    let fake_repo = dir.path().join("maestro-repo");
    make_fake_maestro_home(&fake_repo);
    let nested = fake_repo.join("crates/maestro-cli/src");
    fs::create_dir_all(&nested).unwrap();

    let resolved = resolve_maestro_home_from(None, None, Some(&nested), None).unwrap();
    assert_eq!(resolved, fake_repo.canonicalize().unwrap());

    let empty_dir = dir.path().join("unrelated");
    fs::create_dir_all(&empty_dir).unwrap();
    let root = repo_root();
    let fallback = resolve_maestro_home_from(None, None, Some(&empty_dir), Some(&root)).unwrap();
    assert_eq!(fallback, root);

    let miss = dir.path().join("missing-source");
    let err = resolve_maestro_home_from(None, None, Some(&empty_dir), Some(&miss)).unwrap_err();
    assert_eq!(err.code, ErrorCode::ConfigInvalid);
    assert!(err.message.contains("--repo"));
    assert!(err.message.contains("MAESTRO_HOME"));

    let wf_rel = Path::new("workflows/personal/demo.yaml");
    let home_wf = fake_repo.join(wf_rel);
    fs::create_dir_all(home_wf.parent().unwrap()).unwrap();
    fs::write(&home_wf, "name: demo\n").unwrap();
    assert_eq!(
        resolve_workflow_path_from(wf_rel, Some(&empty_dir), &fake_repo),
        home_wf
    );

    let cwd_wf = empty_dir.join(wf_rel);
    fs::create_dir_all(cwd_wf.parent().unwrap()).unwrap();
    fs::write(&cwd_wf, "name: local\n").unwrap();
    assert_eq!(
        resolve_workflow_path_from(wf_rel, Some(&empty_dir), &fake_repo),
        cwd_wf
    );
}
