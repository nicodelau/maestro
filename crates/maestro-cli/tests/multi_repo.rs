#[allow(dead_code)]
#[path = "../src/paths.rs"]
mod paths;

#[allow(dead_code)]
#[path = "../src/args.rs"]
mod args;

#[allow(dead_code)]
#[path = "../src/config_loader.rs"]
mod config_loader;

#[allow(dead_code)]
#[path = "../src/project_cmd.rs"]
mod project_cmd;

#[allow(dead_code)]
#[path = "../src/validate_cmd.rs"]
mod validate_cmd;

#[allow(dead_code)]
#[path = "../src/wiring.rs"]
mod wiring;

#[allow(dead_code)]
#[path = "../src/signals.rs"]
mod signals;

#[allow(dead_code)]
#[path = "../src/run_cmd.rs"]
mod run_cmd;

#[allow(dead_code)]
#[path = "../src/approve_cmd.rs"]
mod approve_cmd;

#[allow(dead_code)]
#[path = "../src/jobs_cmd.rs"]
mod jobs_cmd;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use maestro_core::{
    now_ms, ErrorCode, Event, EventEnvelope, EventSink, JobId, JobStatus, Profile, ProjectConfig,
    ProjectId,
};
use maestro_notify::RecordingTransport;
use maestro_store::Store;
use maestro_supervisor::{FakeExecutor, ScriptedCall, ScriptedExecutor};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

use crate::approve_cmd::run_approval_decision;
use crate::config_loader::{load_profile, load_project_file};
use crate::jobs_cmd::run_jobs_filtered;
use crate::paths::ConfigPaths;
use crate::project_cmd::{create_project, update_project_repos, RepoInput};
use crate::run_cmd::{
    execute_run_with, fetch_ticket_request, resolve_project_with_home, RunOptions,
};
use crate::wiring::{build_shell_executor, ActiveGroups, JobBackends};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root should canonicalize")
}

fn fixtures_root() -> PathBuf {
    repo_root().join("tests/fixtures")
}

fn isolated_paths(root: &Path, profile: Profile) -> ConfigPaths {
    ConfigPaths::from_xdg(
        Some(&root.join("xdg-config")),
        Some(&root.join("xdg-state")),
        Some(&root.join("home")),
        profile,
    )
    .expect("isolated XDG paths should resolve")
    .with_maestro_home(repo_root())
}

fn init_git_repo(dir: &Path) {
    fs::create_dir_all(dir).expect("create repo dir");
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.name", "Maestro Test"],
        vec!["config", "user.email", "maestro@test.local"],
    ] {
        let out = Command::new("git")
            .current_dir(dir)
            .args(&args)
            .output()
            .expect("git init/config");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    fs::write(dir.join("README.md"), "# repo\n").expect("write README");
    let add = Command::new("git")
        .current_dir(dir)
        .args(["add", "README.md"])
        .output()
        .expect("git add");
    assert!(add.status.success());
    let commit = Command::new("git")
        .current_dir(dir)
        .args(["commit", "-q", "-m", "init"])
        .output()
        .expect("git commit");
    assert!(commit.status.success());
}

fn run_maestro_cli(root: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_maestro"))
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("xdg-config"))
        .env("XDG_STATE_HOME", root.join("xdg-state"))
        .env("MAESTRO_HOME", repo_root())
        .args(args)
        .output()
        .expect("maestro CLI should execute")
}

#[test]
fn cli_project_add_multi_repo_and_repo_subcommands_with_f5_lock_guard() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Work);

    let back_dir = home.join("code/tienda-api");
    let front_dir = home.join("code/tienda-web");
    let shared_dir = home.join("code/tienda-shared");
    init_git_repo(&back_dir);
    init_git_repo(&front_dir);
    init_git_repo(&shared_dir);

    // Criterion 4: failure in a single repo blocks creating the project and writes nothing.
    let bad_one = run_maestro_cli(
        dir.path(),
        &[
            "--profile",
            "work",
            "project",
            "add",
            "bad-multi",
            "--repo",
            "back=~/code/tienda-api",
            "--repo",
            "bad=~/code/does-not-exist",
        ],
    );
    assert_eq!(bad_one.status.code(), Some(2));
    assert!(!paths
        .project_file(&ProjectId::new("bad-multi").unwrap())
        .exists());

    // Reject mixing positional path and --repo, neither, or unknown --primary.
    for bad_args in [
        vec![
            "--profile",
            "work",
            "project",
            "add",
            "p1",
            "~/code/tienda-api",
            "--repo",
            "front=~/code/tienda-web",
        ],
        vec!["--profile", "work", "project", "add", "p2"],
        vec![
            "--profile",
            "work",
            "project",
            "add",
            "p3",
            "--repo",
            "back=~/code/tienda-api",
            "--primary",
            "missing",
        ],
    ] {
        let out = run_maestro_cli(dir.path(), &bad_args);
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected exit 2 for {bad_args:?}, stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // Criterion 14: `project add` with repeatable `--repo name=path` and `--primary`.
    let add_out = run_maestro_cli(
        dir.path(),
        &[
            "--profile",
            "work",
            "project",
            "add",
            "tienda",
            "--repo",
            "back=~/code/tienda-api",
            "--repo",
            "front=~/code/tienda-web",
            "--primary",
            "front",
        ],
    );
    assert_eq!(
        add_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&add_out.stderr)
    );
    let tienda_id = ProjectId::new("tienda").unwrap();
    let yaml_path = paths.project_file(&tienda_id);
    assert_eq!(
        fs::metadata(&yaml_path).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let mut loaded = load_profile(Profile::Work, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);
    let cfg = load_project_file(&yaml_path, &loaded.profile, &loaded.guard).unwrap();
    assert_eq!(cfg.repos().len(), 2);
    assert_eq!(cfg.primary_repo().name, "front");

    // `project list` reports repo count and primary.
    let list_out = run_maestro_cli(dir.path(), &["--profile", "work", "project", "list"]);
    assert_eq!(list_out.status.code(), Some(0));
    let list_stdout = String::from_utf8_lossy(&list_out.stdout);
    assert!(
        list_stdout.contains("2 repos, primary=front"),
        "{list_stdout}"
    );

    // `project repo add` adds a 3rd repo with per-repo check atomically with mode 0600.
    let repo_add = run_maestro_cli(
        dir.path(),
        &[
            "--profile",
            "work",
            "project",
            "repo",
            "add",
            "tienda",
            "shared",
            "~/code/tienda-shared",
            "--check",
            "test -f README.md",
        ],
    );
    assert_eq!(
        repo_add.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&repo_add.stderr)
    );
    assert_eq!(
        fs::metadata(&yaml_path).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // `project repo list` displays all 3 repos.
    let repo_list = run_maestro_cli(
        dir.path(),
        &["--profile", "work", "project", "repo", "list", "tienda"],
    );
    assert_eq!(repo_list.status.code(), Some(0));
    let repo_list_stdout = String::from_utf8_lossy(&repo_list.stdout);
    assert!(repo_list_stdout.contains("back\t"));
    assert!(repo_list_stdout.contains("front\t"));
    assert!(repo_list_stdout.contains("shared\t"));
    assert!(repo_list_stdout.contains("check=test -f README.md"));

    // Reject removing primary without designating a replacement.
    let rm_primary = run_maestro_cli(
        dir.path(),
        &[
            "--profile",
            "work",
            "project",
            "repo",
            "rm",
            "tienda",
            "front",
        ],
    );
    assert_eq!(rm_primary.status.code(), Some(2));

    // F5: reject removing or renaming a repo with a live lock in the store.
    let store = Store::open(&paths.sqlite_db(), Profile::Work).unwrap();
    let live_job = JobId::new("j-lock-f5-1").unwrap();
    let shared_canon = fs::canonicalize(&shared_dir).unwrap();
    store
        .create_job_locked(
            &tienda_id,
            &live_job,
            "ask",
            9001,
            Some("PROJ-77"),
            &[("shared".to_owned(), shared_canon)],
            Some("shared"),
        )
        .unwrap();

    let rm_locked = run_maestro_cli(
        dir.path(),
        &[
            "--profile",
            "work",
            "project",
            "repo",
            "rm",
            "tienda",
            "shared",
        ],
    );
    assert_eq!(rm_locked.status.code(), Some(2));
    let rm_locked_err = String::from_utf8_lossy(&rm_locked.stderr);
    assert!(
        rm_locked_err.contains("j-lock-f5-1") && rm_locked_err.contains("PROJ-77"),
        "expected lock holder in stderr, got: {rm_locked_err}"
    );

    // Renaming a locked repo via `update_project_repos` is also rejected (F5).
    let rename_err = update_project_repos(
        &loaded,
        &paths,
        &tienda_id,
        vec![
            RepoInput {
                name: Some("back".to_owned()),
                path: "~/code/tienda-api".to_owned(),
                primary: false,
                check: None,
            },
            RepoInput {
                name: Some("front".to_owned()),
                path: "~/code/tienda-web".to_owned(),
                primary: true,
                check: None,
            },
            RepoInput {
                name: Some("shared-renamed".to_owned()),
                path: "~/code/tienda-shared".to_owned(),
                primary: false,
                check: None,
            },
        ],
    )
    .unwrap_err();
    assert_eq!(rename_err.code, ErrorCode::RepoLocked);

    // Releasing the lock allows removing `shared`, then `back`, but rejects removing last repo `front`.
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: Profile::Work,
            project: tienda_id.clone(),
            job: Some(live_job.clone()),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Queued,
                to: JobStatus::Running,
            },
        })
        .unwrap();
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: Profile::Work,
            project: tienda_id,
            job: Some(live_job),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Running,
                to: JobStatus::Done,
            },
        })
        .unwrap();

    let rm_shared_ok = run_maestro_cli(
        dir.path(),
        &[
            "--profile",
            "work",
            "project",
            "repo",
            "rm",
            "tienda",
            "shared",
        ],
    );
    assert_eq!(rm_shared_ok.status.code(), Some(0));

    let rm_back_ok = run_maestro_cli(
        dir.path(),
        &[
            "--profile",
            "work",
            "project",
            "repo",
            "rm",
            "tienda",
            "back",
        ],
    );
    assert_eq!(rm_back_ok.status.code(), Some(0));

    let rm_last = run_maestro_cli(
        dir.path(),
        &[
            "--profile",
            "work",
            "project",
            "repo",
            "rm",
            "tienda",
            "front",
        ],
    );
    assert_eq!(rm_last.status.code(), Some(2));
}

#[tokio::test]
async fn run_project_resolution_any_repo_and_ambiguous_exit_2() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Work);

    let back_dir = home.join("code/tienda-api");
    let front_dir = home.join("code/tienda-web");
    let other_dir = home.join("code/other-api");
    init_git_repo(&back_dir);
    init_git_repo(&front_dir);
    init_git_repo(&other_dir);
    fs::create_dir_all(front_dir.join("src/nested")).unwrap();

    let mut loaded = load_profile(Profile::Work, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);

    let tienda_id = ProjectId::new("tienda").unwrap();
    create_project(
        &loaded,
        &paths,
        tienda_id.clone(),
        None,
        vec![
            RepoInput {
                name: Some("back".to_owned()),
                path: "~/code/tienda-api".to_owned(),
                primary: true,
                check: None,
            },
            RepoInput {
                name: Some("front".to_owned()),
                path: "~/code/tienda-web".to_owned(),
                primary: false,
                check: None,
            },
        ],
    )
    .unwrap();

    // Criterion 16: running without `--project` from a non-primary repo finds `tienda` (and returns primary root).
    let (resolved, primary_root) = resolve_project_with_home(
        None,
        &front_dir.join("src/nested"),
        Some(&home),
        &loaded,
        &paths,
    )
    .unwrap();
    assert_eq!(resolved.id, tienda_id);
    assert_eq!(primary_root, fs::canonicalize(&back_dir).unwrap());

    // E17 / Criterion 45: adding a second project referencing `tienda-web` makes cwd ambiguous (exit 2).
    let other_id = ProjectId::new("other-proj").unwrap();
    create_project(
        &loaded,
        &paths,
        other_id,
        None,
        vec![
            RepoInput {
                name: Some("other".to_owned()),
                path: "~/code/other-api".to_owned(),
                primary: true,
                check: None,
            },
            RepoInput {
                name: Some("web".to_owned()),
                path: "~/code/tienda-web".to_owned(),
                primary: false,
                check: None,
            },
        ],
    )
    .unwrap();

    let err =
        resolve_project_with_home(None, &front_dir, Some(&home), &loaded, &paths).unwrap_err();
    assert_eq!(err.code, ErrorCode::ConfigInvalid);
    assert!(
        err.message.contains("ambiguo, usá --project"),
        "expected ambiguous error, got: {}",
        err.message
    );

    let req_inputs = vec!["request=hola".to_owned()];
    let out = execute_run_with(
        RunOptions {
            workflow: "ask",
            project: None,
            ticket: None,
            repos: None,
            inputs: &req_inputs,
            cwd: &front_dir,
            home: Some(&home),
            install_signals: false,
            exit_on_second_signal: false,
        },
        &loaded,
        &paths,
        CancellationToken::new(),
        |_job, _art| JobBackends {
            agent_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
            shell_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
            transport: Arc::new(RecordingTransport::new()),
            active_groups: ActiveGroups::new(),
        },
    )
    .await
    .unwrap();
    assert_eq!(out.exit_code, 2);
    assert!(out.stderr.contains("ambiguo"), "stderr: {}", out.stderr);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_repos_validation_cwd_selection_ticket_warning_and_jobs_filter() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Work);

    let back_dir = home.join("code/tienda-api");
    let front_dir = home.join("code/tienda-web");
    let shared_dir = home.join("code/tienda-shared");
    init_git_repo(&back_dir);
    init_git_repo(&front_dir);
    init_git_repo(&shared_dir);

    fs::write(front_dir.join("README.md"), "# front changed\n").unwrap();
    fs::write(shared_dir.join("README.md"), "# shared changed\n").unwrap();

    let mut loaded = load_profile(Profile::Work, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);
    let tienda_id = ProjectId::new("tienda").unwrap();
    create_project(
        &loaded,
        &paths,
        tienda_id.clone(),
        None,
        vec![
            RepoInput {
                name: Some("back".to_owned()),
                path: "~/code/tienda-api".to_owned(),
                primary: true,
                check: Some(vec![
                    "test".to_owned(),
                    "-f".to_owned(),
                    "README.md".to_owned(),
                ]),
            },
            RepoInput {
                name: Some("front".to_owned()),
                path: "~/code/tienda-web".to_owned(),
                primary: false,
                check: Some(vec![
                    "test".to_owned(),
                    "-f".to_owned(),
                    "README.md".to_owned(),
                ]),
            },
            RepoInput {
                name: Some("shared".to_owned()),
                path: "~/code/tienda-shared".to_owned(),
                primary: false,
                check: None,
            },
        ],
    )
    .unwrap();

    // Hook returns None when Jira crate is not integrated.
    assert_eq!(
        fetch_ticket_request(Profile::Work, "PROJ-123", &paths),
        None
    );

    // Criterion 61 (F8): empty, trailing comma, duplicate, or nonexistent `--repos` -> exit 2.
    let req_inputs = vec!["request=cambiar front y shared".to_owned()];
    for bad_repos in ["", "   ", "front,", ",shared", "front,front", "nope"] {
        let out = execute_run_with(
            RunOptions {
                workflow: "ask",
                project: Some(&tienda_id),
                ticket: None,
                repos: Some(bad_repos),
                inputs: &req_inputs,
                cwd: &back_dir,
                home: Some(&home),
                install_signals: false,
                exit_on_second_signal: false,
            },
            &loaded,
            &paths,
            CancellationToken::new(),
            |_job, _art| JobBackends {
                agent_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
                shell_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
                transport: Arc::new(RecordingTransport::new()),
                active_groups: ActiveGroups::new(),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            out.exit_code, 2,
            "expected exit 2 for --repos='{bad_repos}', stderr: {}",
            out.stderr
        );
        assert!(out.job_id.is_none());
    }

    // Invalid `--ticket` format -> exit 2.
    let bad_ticket_out = execute_run_with(
        RunOptions {
            workflow: "ask",
            project: Some(&tienda_id),
            ticket: Some("proj-bad"),
            repos: Some("front"),
            inputs: &req_inputs,
            cwd: &back_dir,
            home: Some(&home),
            install_signals: false,
            exit_on_second_signal: false,
        },
        &loaded,
        &paths,
        CancellationToken::new(),
        |_job, _art| JobBackends {
            agent_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
            shell_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
            transport: Arc::new(RecordingTransport::new()),
            active_groups: ActiveGroups::new(),
        },
    )
    .await
    .unwrap();
    assert_eq!(bad_ticket_out.exit_code, 2);
    assert!(bad_ticket_out.job_id.is_none());

    // Criteria 5, 52, 54, 56, 58: `--repos front,shared` (primary `back` NOT in job) + `--ticket PROJ-123`.
    let scripted = Arc::new(
        ScriptedExecutor::new(
            &fixtures_root(),
            vec![
                ScriptedCall {
                    program: "claude".to_owned(),
                    fixture_id: "claude/ok".to_owned(),
                    exit_code: None,
                    on_spawn: None,
                },
                ScriptedCall {
                    program: "agy".to_owned(),
                    fixture_id: "agy/neon-xhigh-ok".to_owned(),
                    exit_code: None,
                    on_spawn: None,
                },
                ScriptedCall {
                    program: "claude".to_owned(),
                    fixture_id: "claude/ok".to_owned(),
                    exit_code: None,
                    on_spawn: None,
                },
            ],
        )
        .unwrap(),
    );

    let db_path = paths.sqlite_db();
    let watch_proj = tienda_id.clone();
    let approver = tokio::spawn(async move {
        for _ in 0..200 {
            if db_path.exists() {
                if let Ok(store) = Store::open(&db_path, Profile::Work) {
                    if let Ok(pending) = store.pending_approvals(Some(&watch_proj)) {
                        if let Some(apr) = pending.first() {
                            let res = run_approval_decision(&store, &apr.id, true);
                            assert_eq!(res.exit_code, 0);
                            return;
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("timed out waiting for approve-plan");
    });

    let scripted_for_run = Arc::clone(&scripted);
    let outcome = tokio::time::timeout(
        Duration::from_secs(15),
        execute_run_with(
            RunOptions {
                workflow: "ask",
                project: Some(&tienda_id),
                ticket: Some("PROJ-123"),
                repos: Some("front,shared"),
                inputs: &req_inputs,
                cwd: &back_dir,
                home: Some(&home),
                install_signals: false,
                exit_on_second_signal: false,
            },
            &loaded,
            &paths,
            CancellationToken::new(),
            move |job_id, artifacts_dir| {
                let active_groups = ActiveGroups::new();
                let shell_executor =
                    active_groups.wrap_real_executor(build_shell_executor(job_id, artifacts_dir));
                JobBackends {
                    agent_executor: scripted_for_run,
                    shell_executor,
                    transport: Arc::new(RecordingTransport::new()),
                    active_groups,
                }
            },
        ),
    )
    .await
    .expect("ask run should finish")
    .unwrap();

    approver.await.unwrap();
    assert_eq!(outcome.exit_code, 0, "stderr: {}", outcome.stderr);
    assert!(
        outcome
            .stderr
            .contains("ticket sin contenido: Jira no configurado"),
        "expected Jira not configured warning, got: {}",
        outcome.stderr
    );

    let job_id = outcome.job_id.as_ref().expect("job id");
    let back_canon = fs::canonicalize(&back_dir).unwrap();
    let front_canon = fs::canonicalize(&front_dir).unwrap();
    let shared_canon = fs::canonicalize(&shared_dir).unwrap();

    // Criterion 5 & 54: `.maestro/<job>/` lives ONLY in `front` (first job repo, since primary `back` is excluded).
    let art_dir = front_canon.join(".maestro").join(job_id.as_str());
    assert!(art_dir.join("plan.md").is_file());
    assert!(art_dir.join("checks.txt").is_file());
    assert!(art_dir.join("status-front.txt").is_file());
    assert!(art_dir.join("status-shared.txt").is_file());
    assert!(art_dir.join("diff-front.patch").is_file());
    assert!(art_dir.join("diff-shared.patch").is_file());
    assert!(!art_dir.join("status-back.txt").exists());
    assert!(!back_canon.join(".maestro").exists());
    assert!(!shared_canon.join(".maestro").exists());

    // Spawned Claude and agy specs use cwd = front, --add-dir = shared, and Claude disallows back.
    let spawned = scripted.spawned();
    assert_eq!(spawned.len(), 3);
    assert_eq!(spawned[0].cwd, front_canon);
    assert_eq!(spawned[1].cwd, front_canon);
    let claude_add_dirs: Vec<&str> = spawned[0]
        .args
        .windows(2)
        .filter(|w| w[0] == "--add-dir")
        .map(|w| w[1].as_str())
        .collect();
    assert_eq!(
        claude_add_dirs,
        vec![shared_canon.to_string_lossy().as_ref()]
    );
    let back_stripped = back_canon
        .to_string_lossy()
        .trim_start_matches('/')
        .to_owned();
    assert!(spawned[0]
        .args
        .contains(&format!("Edit(//{back_stripped}/**)")));
    let agy_add_dirs: Vec<&str> = spawned[1]
        .args
        .windows(2)
        .filter(|w| w[0] == "--add-dir")
        .map(|w| w[1].as_str())
        .collect();
    assert_eq!(agy_add_dirs, vec![shared_canon.to_string_lossy().as_ref()]);

    // Store persisted ticket, repos, cwd_repo, and `jobs --ticket PROJ-123` finds it.
    let store = Store::open(&paths.sqlite_db(), Profile::Work).unwrap();
    let row = store.job(job_id).unwrap().expect("job row");
    assert_eq!(row.ticket_key.as_deref(), Some("PROJ-123"));
    assert_eq!(row.cwd_repo.as_deref(), Some("front"));
    assert_eq!(row.repos, vec!["front".to_owned(), "shared".to_owned()]);
    assert!(store.repo_locks().unwrap().is_empty());

    let jobs_out = run_jobs_filtered(&store, None, Some("PROJ-123"), 20).unwrap();
    assert!(jobs_out.stdout.contains("PROJ-123"));
    assert!(jobs_out.stdout.contains(job_id.as_str()));
    let jobs_other = run_jobs_filtered(&store, None, Some("PROJ-999"), 20).unwrap();
    assert!(jobs_other.stdout.contains("(no jobs)"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_repo_locks_ticket_busy_and_f7_dirty_warning() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Work);

    let back_dir = home.join("code/tienda-api");
    let front_dir = home.join("code/tienda-web");
    init_git_repo(&back_dir);
    init_git_repo(&front_dir);

    let mut loaded = load_profile(Profile::Work, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);
    let tienda_id = ProjectId::new("tienda").unwrap();
    create_project(
        &loaded,
        &paths,
        tienda_id.clone(),
        None,
        vec![
            RepoInput {
                name: Some("back".to_owned()),
                path: "~/code/tienda-api".to_owned(),
                primary: true,
                check: None,
            },
            RepoInput {
                name: Some("front".to_owned()),
                path: "~/code/tienda-web".to_owned(),
                primary: false,
                check: None,
            },
        ],
    )
    .unwrap();

    fs::create_dir_all(paths.workflows_dir()).unwrap();
    fs::write(
        paths.workflows_dir().join("quick-status.yaml"),
        concat!(
            "name: quick-status\n",
            "profile: work\n",
            "acceptance:\n",
            "  - \"¿Termina bien?\"\n",
            "steps:\n",
            "  - id: status\n",
            "    for_each_repo: job\n",
            "    run: git status --porcelain\n",
            "    out: status-${repo}.txt\n",
        ),
    )
    .unwrap();

    let back_canon = fs::canonicalize(&back_dir).unwrap();
    let store = Store::open(&paths.sqlite_db(), Profile::Work).unwrap();
    let holder_job = JobId::new("j-live-holder").unwrap();
    store
        .create_job_locked(
            &tienda_id,
            &holder_job,
            "ask",
            std::process::id(),
            Some("PROJ-50"),
            &[("back".to_owned(), back_canon.clone())],
            Some("back"),
        )
        .unwrap();

    // Criterion 49: overlapping repo rejected with exit 2 naming job and ticket.
    let conflict_out = execute_run_with(
        RunOptions {
            workflow: "quick-status",
            project: Some(&tienda_id),
            ticket: Some("PROJ-51"),
            repos: Some("back"),
            inputs: &[],
            cwd: &back_dir,
            home: Some(&home),
            install_signals: false,
            exit_on_second_signal: false,
        },
        &loaded,
        &paths,
        CancellationToken::new(),
        |_job, _art| JobBackends {
            agent_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
            shell_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
            transport: Arc::new(RecordingTransport::new()),
            active_groups: ActiveGroups::new(),
        },
    )
    .await
    .unwrap();
    assert_eq!(conflict_out.exit_code, 2);
    assert!(
        conflict_out
            .stderr
            .contains("repo back en uso por j-live-holder (PROJ-50)"),
        "stderr: {}",
        conflict_out.stderr
    );

    // Criterion 51: duplicate live ticket rejected even on disjoint repo `front`.
    let busy_ticket_out = execute_run_with(
        RunOptions {
            workflow: "quick-status",
            project: Some(&tienda_id),
            ticket: Some("PROJ-50"),
            repos: Some("front"),
            inputs: &[],
            cwd: &front_dir,
            home: Some(&home),
            install_signals: false,
            exit_on_second_signal: false,
        },
        &loaded,
        &paths,
        CancellationToken::new(),
        |_job, _art| JobBackends {
            agent_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
            shell_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
            transport: Arc::new(RecordingTransport::new()),
            active_groups: ActiveGroups::new(),
        },
    )
    .await
    .unwrap();
    assert_eq!(busy_ticket_out.exit_code, 2);
    assert!(
        busy_ticket_out
            .stderr
            .contains("ya hay un job vivo para PROJ-50"),
        "stderr: {}",
        busy_ticket_out.stderr
    );

    // Criterion 48: disjoint repo `front` + distinct ticket succeeds concurrently while `back` is locked.
    let disjoint_out = execute_run_with(
        RunOptions {
            workflow: "quick-status",
            project: Some(&tienda_id),
            ticket: Some("PROJ-51"),
            repos: Some("front"),
            inputs: &[],
            cwd: &front_dir,
            home: Some(&home),
            install_signals: false,
            exit_on_second_signal: false,
        },
        &loaded,
        &paths,
        CancellationToken::new(),
        |job_id, artifacts_dir| {
            let active_groups = ActiveGroups::new();
            let shell_executor =
                active_groups.wrap_real_executor(build_shell_executor(job_id, artifacts_dir));
            JobBackends {
                agent_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
                shell_executor,
                transport: Arc::new(RecordingTransport::new()),
                active_groups,
            }
        },
    )
    .await
    .unwrap();
    assert_eq!(disjoint_out.exit_code, 0, "stderr: {}", disjoint_out.stderr);
    assert!(store.is_repo_locked(&back_canon).unwrap().is_some());
    assert!(store
        .is_repo_locked(&fs::canonicalize(&front_dir).unwrap())
        .unwrap()
        .is_none());

    // Criterion 50 + F7: mark holder_job Blocked (releases `back`), leave dirty file in `back`,
    // then relaunch on `back` -> succeeds with F7 dirty-repo warning.
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: Profile::Work,
            project: tienda_id.clone(),
            job: Some(holder_job.clone()),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Queued,
                to: JobStatus::Running,
            },
        })
        .unwrap();
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: Profile::Work,
            project: tienda_id.clone(),
            job: Some(holder_job.clone()),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Running,
                to: JobStatus::Blocked,
            },
        })
        .unwrap();

    fs::write(back_dir.join("dirty.txt"), "leftover from blocked job\n").unwrap();

    let relaunch_out = execute_run_with(
        RunOptions {
            workflow: "quick-status",
            project: Some(&tienda_id),
            ticket: None,
            repos: Some("back"),
            inputs: &[],
            cwd: &back_dir,
            home: Some(&home),
            install_signals: false,
            exit_on_second_signal: false,
        },
        &loaded,
        &paths,
        CancellationToken::new(),
        |job_id, artifacts_dir| {
            let active_groups = ActiveGroups::new();
            let shell_executor =
                active_groups.wrap_real_executor(build_shell_executor(job_id, artifacts_dir));
            JobBackends {
                agent_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
                shell_executor,
                transport: Arc::new(RecordingTransport::new()),
                active_groups,
            }
        },
    )
    .await
    .unwrap();
    assert_eq!(relaunch_out.exit_code, 0, "stderr: {}", relaunch_out.stderr);
    assert!(
        relaunch_out
            .stderr
            .contains("repo back tiene cambios sin commitear (j-live-holder)"),
        "expected F7 dirty warning in stderr, got: {}",
        relaunch_out.stderr
    );
    let events = store.events_for_project(&tienda_id, 0, 500).unwrap();
    assert!(events.iter().any(|ev| matches!(
        &ev.event,
        Event::Warning { message, .. }
            if message.contains("repo back tiene cambios sin commitear (j-live-holder)")
    )));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_single_repo_yaml_runs_ask_with_check_and_releases_lock() {
    // Criteria 1 & 59: 0003 legacy `repo:` + `check:` YAML loads and runs `ask` identically.
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let repo_dir = home.join("Projects/legacy-app");
    init_git_repo(&repo_dir);

    fs::create_dir_all(paths.projects_dir()).unwrap();
    let legacy_id = ProjectId::new("legacy-app").unwrap();
    fs::write(
        paths.project_file(&legacy_id),
        concat!(
            "id: legacy-app\n",
            "name: Legacy App\n",
            "profile: personal\n",
            "repo: ~/Projects/legacy-app\n",
            "check: [\"test\", \"-f\", \"README.md\"]\n",
        ),
    )
    .unwrap();

    let mut loaded = load_profile(Profile::Personal, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);
    let parsed = load_project_file(
        &paths.project_file(&legacy_id),
        &loaded.profile,
        &loaded.guard,
    )
    .unwrap();
    assert_eq!(parsed.repo.as_deref(), Some("~/Projects/legacy-app"));
    assert!(parsed.repos.is_none());
    assert_eq!(
        parsed.primary_repo().check,
        Some(vec![
            "test".to_owned(),
            "-f".to_owned(),
            "README.md".to_owned()
        ])
    );

    let scripted = Arc::new(
        ScriptedExecutor::new(
            &fixtures_root(),
            vec![
                ScriptedCall {
                    program: "claude".to_owned(),
                    fixture_id: "claude/ok".to_owned(),
                    exit_code: None,
                    on_spawn: None,
                },
                ScriptedCall {
                    program: "agy".to_owned(),
                    fixture_id: "agy/neon-xhigh-ok".to_owned(),
                    exit_code: None,
                    on_spawn: None,
                },
                ScriptedCall {
                    program: "claude".to_owned(),
                    fixture_id: "claude/ok".to_owned(),
                    exit_code: None,
                    on_spawn: None,
                },
            ],
        )
        .unwrap(),
    );

    let db_path = paths.sqlite_db();
    let watch_proj = legacy_id.clone();
    let approver = tokio::spawn(async move {
        for _ in 0..200 {
            if db_path.exists() {
                if let Ok(store) = Store::open(&db_path, Profile::Personal) {
                    if let Ok(pending) = store.pending_approvals(Some(&watch_proj)) {
                        if let Some(apr) = pending.first() {
                            let res = run_approval_decision(&store, &apr.id, true);
                            assert_eq!(res.exit_code, 0);
                            return;
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("timed out waiting for approve-plan");
    });

    let req_inputs = vec!["request=verificar compatibilidad 0003".to_owned()];
    let scripted_for_run = Arc::clone(&scripted);
    let out = tokio::time::timeout(
        Duration::from_secs(15),
        execute_run_with(
            RunOptions {
                workflow: "ask",
                project: Some(&legacy_id),
                ticket: None,
                repos: None,
                inputs: &req_inputs,
                cwd: &repo_dir,
                home: Some(&home),
                install_signals: false,
                exit_on_second_signal: false,
            },
            &loaded,
            &paths,
            CancellationToken::new(),
            move |job_id, artifacts_dir| {
                let active_groups = ActiveGroups::new();
                let shell_executor =
                    active_groups.wrap_real_executor(build_shell_executor(job_id, artifacts_dir));
                JobBackends {
                    agent_executor: scripted_for_run,
                    shell_executor,
                    transport: Arc::new(RecordingTransport::new()),
                    active_groups,
                }
            },
        ),
    )
    .await
    .expect("legacy ask should finish")
    .unwrap();

    approver.await.unwrap();
    assert_eq!(out.exit_code, 0, "stderr: {}", out.stderr);
    let job_id = out.job_id.as_ref().expect("job id");
    let art_dir = repo_dir.join(".maestro").join(job_id.as_str());
    assert!(art_dir.join("checks.txt").is_file());
    assert!(art_dir.join("status-legacy-app.txt").is_file());
    assert!(art_dir.join("diff-legacy-app.patch").is_file());
    assert!(art_dir.join("review.md").is_file());

    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    assert!(store.repo_locks().unwrap().is_empty());

    // Sanity-check ProjectConfig::from_yaml still preserves legacy format.
    let raw = fs::read_to_string(paths.project_file(&legacy_id)).unwrap();
    let cfg = ProjectConfig::from_yaml(&raw).unwrap();
    assert_eq!(cfg.primary_repo().name, "legacy-app");
}
