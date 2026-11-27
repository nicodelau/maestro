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

use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use clap::Parser;
use maestro_adapters::{Adapter, AgyAdapter, CommandSpec};
use maestro_core::{
    sha256_hex, AgentKind, ErrorCode, Event, ExitStatusInfo, JobStatus, Profile, ProjectConfig,
    ProjectId, Result, SkipReason,
};
use maestro_engine::exec::approval::format_permission_approval_summary;
use maestro_engine::{preflight, RunInputs};
use maestro_notify::RecordingTransport;
use maestro_store::Store;
use maestro_supervisor::{Executor, FakeExecutor, RunningProcess, ScriptedCall, ScriptedExecutor};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

use crate::approve_cmd::run_approval_decision;
use crate::args::{resolve_profile_from, Cli, Command as CliCommand, ProjectCommand};
use crate::config_loader::{load_profile, load_project_file};
use crate::paths::ConfigPaths;
use crate::project_cmd::{create_project, RepoInput};
use crate::run_cmd::{
    execute_run_with, execute_run_with_request_file, RunOptions, REQUEST_FILE_MAX_BYTES,
};
use crate::validate_cmd::{run_validate, validate_workflow};
use crate::wiring::{build_shell_executor, ActiveGroups, JobBackends};

struct RecordingShellExecutor {
    specs: Arc<Mutex<Vec<CommandSpec>>>,
    inner: FakeExecutor,
}

impl RecordingShellExecutor {
    fn new(lines: Vec<String>, exit_code: i32) -> (Self, Arc<Mutex<Vec<CommandSpec>>>) {
        let specs = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                specs: Arc::clone(&specs),
                inner: FakeExecutor::from_lines(lines, exit_code),
            },
            specs,
        )
    }
}

#[async_trait]
impl Executor for RecordingShellExecutor {
    async fn spawn(&self, spec: &CommandSpec) -> Result<Box<dyn RunningProcess>> {
        self.specs.lock().unwrap().push(spec.clone());
        self.inner.spawn(spec).await
    }
}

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

fn single_repo(path: &str, check: Option<Vec<String>>) -> Vec<RepoInput> {
    vec![RepoInput {
        name: None,
        path: path.to_owned(),
        primary: true,
        check,
    }]
}

fn write_private_request_file(paths: &ConfigPaths, name: &str, body: &str) -> PathBuf {
    let req_dir = paths.state_root.join("requests");
    fs::create_dir_all(&req_dir).unwrap();
    fs::set_permissions(&req_dir, fs::Permissions::from_mode(0o700)).unwrap();
    let req_file = req_dir.join(name);
    fs::write(&req_file, body).unwrap();
    fs::set_permissions(&req_file, fs::Permissions::from_mode(0o600)).unwrap();
    req_file
}

fn init_git_repo(dir: &Path) {
    fs::create_dir_all(dir).expect("create repo dir");
    let init = Command::new("git")
        .current_dir(dir)
        .args(["init", "-q"])
        .output()
        .expect("git init should run");
    assert!(
        init.status.success(),
        "git init failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    fs::write(dir.join("README.md"), "# scratch\n").expect("write README.md");
    let add = Command::new("git")
        .current_dir(dir)
        .args(["add", "README.md"])
        .output()
        .expect("git add should run");
    assert!(
        add.status.success(),
        "git add failed: {}",
        String::from_utf8_lossy(&add.stderr)
    );

    let commit = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=Maestro Test",
            "-c",
            "user.email=maestro@test.local",
            "commit",
            "-q",
            "-m",
            "init",
        ])
        .output()
        .expect("git commit should run");
    assert!(
        commit.status.success(),
        "git commit failed: {}",
        String::from_utf8_lossy(&commit.stderr)
    );
}

#[test]
fn project_add_alias_creates_yaml() {
    let parsed = Cli::try_parse_from([
        "maestro",
        "--profile",
        "personal",
        "project",
        "add",
        "mi-app",
        "~/Projects/mi-app",
    ])
    .unwrap();
    assert_eq!(parsed.profile, Some(Profile::Personal));
    match parsed.command {
        Some(CliCommand::Project {
            action:
                ProjectCommand::Add {
                    id,
                    path,
                    repos,
                    primary,
                    name,
                    check,
                },
        }) => {
            assert_eq!(id.as_str(), "mi-app");
            assert_eq!(path.as_deref(), Some("~/Projects/mi-app"));
            assert!(repos.is_empty());
            assert!(primary.is_none());
            assert!(name.is_none());
            assert!(check.is_none());
        }
        other => panic!("expected ProjectCommand::Add, got {other:?}"),
    }

    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let xdg_cfg = dir.path().join("xdg-config");
    let xdg_state = dir.path().join("xdg-state");
    let repo_dir = home.join("Projects/mi-app");
    fs::create_dir_all(repo_dir.join(".git")).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_maestro"))
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("MAESTRO_HOME", repo_root())
        .args([
            "--profile",
            "personal",
            "project",
            "add",
            "mi-app",
            "~/Projects/mi-app",
        ])
        .output()
        .expect("maestro project add should run");

    assert_eq!(
        out.status.code(),
        Some(0),
        "project add failed, stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("created"), "unexpected stdout: {stdout}");

    let yaml_path = xdg_cfg.join("maestro/personal/projects/mi-app.yaml");
    assert!(yaml_path.is_file(), "project YAML must exist");

    let raw = fs::read_to_string(&yaml_path).unwrap();
    let cfg = ProjectConfig::from_yaml(&raw).unwrap();
    assert_eq!(cfg.id.as_str(), "mi-app");
    assert_eq!(cfg.profile, Profile::Personal);
    assert_eq!(cfg.repo.as_deref(), Some("~/Projects/mi-app"));
    assert!(cfg.check.is_none());

    // Backwards-compatible optional `check` argv list parses cleanly when present.
    let with_check = format!("{raw}check:\n  - cargo\n  - test\n  - --workspace\n");
    let cfg_with_check = ProjectConfig::from_yaml(&with_check).unwrap();
    assert_eq!(
        cfg_with_check.check,
        Some(vec![
            "cargo".to_owned(),
            "test".to_owned(),
            "--workspace".to_owned(),
        ])
    );
}

#[test]
fn create_project_rejects_missing_nongit_and_duplicate() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let mut loaded = load_profile(Profile::Personal, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);

    // 1. Non-existent path (with ~ expansion) is rejected with ConfigInvalid in Spanish.
    let missing_id = ProjectId::new("missing-proj").unwrap();
    let err_missing = create_project(
        &loaded,
        &paths,
        missing_id.clone(),
        None,
        single_repo("~/Projects/no-existe", None),
    )
    .unwrap_err();
    assert_eq!(err_missing.code, ErrorCode::ConfigInvalid);
    assert!(
        err_missing.message.contains("no existe"),
        "expected Spanish missing-path error, got: {}",
        err_missing.message
    );
    assert!(!paths.project_file(&missing_id).exists());

    // 2. Existing directory without `.git` is rejected with ConfigInvalid in Spanish.
    let non_git = home.join("Projects/plain-dir");
    fs::create_dir_all(&non_git).unwrap();
    let nongit_id = ProjectId::new("plain-dir").unwrap();
    let err_nongit = create_project(
        &loaded,
        &paths,
        nongit_id.clone(),
        None,
        single_repo("~/Projects/plain-dir", None),
    )
    .unwrap_err();
    assert_eq!(err_nongit.code, ErrorCode::ConfigInvalid);
    assert!(
        err_nongit.message.contains(".git"),
        "expected Spanish non-git error, got: {}",
        err_nongit.message
    );
    assert!(!paths.project_file(&nongit_id).exists());

    // 3. Valid git repo root succeeds (expands ~).
    let valid_repo = home.join("Projects/valid-repo");
    fs::create_dir_all(valid_repo.join(".git")).unwrap();
    let valid_id = ProjectId::new("valid-repo").unwrap();
    let created = create_project(
        &loaded,
        &paths,
        valid_id.clone(),
        None,
        single_repo("~/Projects/valid-repo", None),
    )
    .unwrap();
    assert!(created.is_file());

    // 4. Duplicate id is rejected with ConfigInvalid in Spanish.
    let err_dup = create_project(
        &loaded,
        &paths,
        valid_id,
        None,
        single_repo("~/Projects/valid-repo", None),
    )
    .unwrap_err();
    assert_eq!(err_dup.code, ErrorCode::ConfigInvalid);
    assert!(
        err_dup.message.contains("ya existe"),
        "expected Spanish duplicate-id error, got: {}",
        err_dup.message
    );

    // 5. Git worktree root (`.git` as a file) is also accepted.
    let wt_repo = home.join("Projects/wt-repo");
    fs::create_dir_all(&wt_repo).unwrap();
    fs::write(wt_repo.join(".git"), "gitdir: /tmp/fake-gitdir\n").unwrap();
    let wt_id = ProjectId::new("wt-repo").unwrap();
    let created_wt = create_project(
        &loaded,
        &paths,
        wt_id,
        None,
        single_repo("~/Projects/wt-repo", None),
    )
    .unwrap();
    assert!(created_wt.is_file());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_request_file_not_in_events_or_argv() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let repo_dir = home.join("Projects/scratch");
    init_git_repo(&repo_dir);

    let mut loaded = load_profile(Profile::Personal, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);
    let project_id = ProjectId::new("scratch").unwrap();
    create_project(
        &loaded,
        &paths,
        project_id.clone(),
        None,
        single_repo("~/Projects/scratch", None),
    )
    .unwrap();

    let secret_request = "PEDIDO_SECRETO_UNICO_NO_LOGUEAR_987654321";
    let req_file = write_private_request_file(
        &paths,
        "20261126-scratch-aa01.md",
        &format!("{secret_request}\n"),
    );

    // Verify CLI parses `--request-file <path>` without putting request text in argv.
    let cli_parsed = Cli::try_parse_from([
        "maestro",
        "--profile",
        "personal",
        "run",
        "ask",
        "--project",
        "scratch",
        "--request-file",
        req_file.to_str().unwrap(),
    ])
    .unwrap();
    match cli_parsed.command {
        Some(CliCommand::Run {
            workflow,
            project,
            ticket,
            repos,
            request_file,
            inputs,
        }) => {
            assert_eq!(workflow, "ask");
            assert_eq!(project.as_ref().map(ProjectId::as_str), Some("scratch"));
            assert!(ticket.is_none());
            assert!(repos.is_none());
            assert_eq!(request_file.as_deref(), Some(req_file.as_path()));
            assert!(inputs.is_empty());
        }
        other => panic!("expected Run subcommand, got {other:?}"),
    }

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
    let transport = Arc::new(RecordingTransport::new());

    let db_path = paths.sqlite_db();
    let approver_project = project_id.clone();
    let approver = tokio::spawn(async move {
        for _ in 0..200 {
            if db_path.exists() {
                if let Ok(store) = Store::open(&db_path, Profile::Personal) {
                    if let Ok(pending) = store.pending_approvals(Some(&approver_project)) {
                        if let Some(apr) = pending.first() {
                            let res = run_approval_decision(&store, &apr.id, true);
                            assert_eq!(res.exit_code, 0, "approve stderr: {}", res.stderr);
                            return apr.id.clone();
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("timed out waiting for approve-plan pending approval");
    });

    let scripted_for_run = Arc::clone(&scripted);
    let transport_for_run = Arc::clone(&transport);
    let outcome = tokio::time::timeout(
        Duration::from_secs(15),
        execute_run_with_request_file(
            RunOptions {
                workflow: "ask",
                project: Some(&project_id),
                ticket: None,
                repos: None,
                inputs: &[],
                cwd: &repo_dir,
                home: Some(&home),
                install_signals: false,
                exit_on_second_signal: false,
            },
            Some(&req_file),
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
                    transport: transport_for_run,
                    active_groups,
                }
            },
        ),
    )
    .await
    .expect("ask run should finish within timeout")
    .unwrap();

    let approved_id = approver.await.unwrap();
    assert!(approved_id.contains(".approve-plan."));
    assert_eq!(outcome.exit_code, 0, "stderr: {}", outcome.stderr);
    assert_eq!(
        outcome.report.as_ref().map(|r| r.status),
        Some(JobStatus::Done)
    );
    assert!(!outcome.stdout.contains(secret_request));
    assert!(!outcome.stderr.contains(secret_request));
    assert!(!req_file.exists(), "request file must be deleted on done");

    let job_id = outcome.job_id.as_ref().expect("job id");
    let job_art = repo_dir.join(".maestro").join(job_id.as_str());
    assert!(job_art.join("plan.md").is_file());
    assert!(job_art.join("handoff.md").is_file());
    assert!(job_art.join("status-scratch.txt").is_file());
    assert!(job_art.join("diff-scratch.patch").is_file());
    assert!(job_art.join("review.md").is_file());
    assert!(!job_art.join("checks.txt").exists());

    // Checkpoints must store sha256 only, never raw request text.
    let full_sha = sha256_hex(secret_request);
    let short_sha = &full_sha[..12];
    let ckpt_plan = fs::read_to_string(job_art.join("checkpoints/plan-1.json")).unwrap();
    assert!(!ckpt_plan.contains(secret_request));
    assert!(ckpt_plan.contains(&full_sha));

    // Claude receives prompt via stdin, never in argv.
    let spawned = scripted.spawned();
    assert_eq!(spawned.len(), 3);
    assert!(
        !spawned[0].args.iter().any(|a| a.contains(secret_request)),
        "claude argv leaked request"
    );

    // Event log must never contain request text, must record short sha256, and must skip `checks`.
    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    let events = store.events_for_project(&project_id, 0, 500).unwrap();
    let expected_sha_log = format!("request sha256:{short_sha}");
    let mut saw_short_sha = false;
    let mut saw_checks_skipped = false;
    for ev in &events {
        let json = serde_json::to_string(ev).unwrap();
        assert!(
            !json.contains(secret_request),
            "event log leaked request text: {json}"
        );
        if let Event::LogLine { text, .. } = &ev.event {
            if text.contains(&expected_sha_log) {
                saw_short_sha = true;
            }
        }
        if ev.step.as_ref().map(|s| s.as_str()) == Some("checks")
            && matches!(
                ev.event,
                Event::StepSkipped {
                    reason: SkipReason::WhenFalse
                }
            )
        {
            saw_checks_skipped = true;
        }
    }
    assert!(saw_short_sha, "expected short sha256 log entry in events");
    assert!(
        saw_checks_skipped,
        "expected checks step to be skipped when project.check is empty"
    );

    // Now set `check: ["test", "-f", "README.md"]` on the project YAML and verify `checks` runs.
    let proj_yaml = paths.project_file(&project_id);
    let existing = fs::read_to_string(&proj_yaml).unwrap();
    fs::write(
        &proj_yaml,
        format!("{existing}check:\n  - test\n  - -f\n  - README.md\n"),
    )
    .unwrap();
    let req_file2 = write_private_request_file(
        &paths,
        "20261126-scratch-aa02.md",
        &format!("{secret_request}\n"),
    );

    let scripted2 = Arc::new(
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
    let db_path2 = paths.sqlite_db();
    let approver_project2 = project_id.clone();
    let approver2 = tokio::spawn(async move {
        for _ in 0..200 {
            if let Ok(store) = Store::open(&db_path2, Profile::Personal) {
                if let Ok(pending) = store.pending_approvals(Some(&approver_project2)) {
                    if let Some(apr) = pending.first() {
                        let res = run_approval_decision(&store, &apr.id, true);
                        assert_eq!(res.exit_code, 0);
                        return;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("timed out waiting for second approve-plan");
    });

    let scripted2_run = Arc::clone(&scripted2);
    let outcome2 = tokio::time::timeout(
        Duration::from_secs(15),
        execute_run_with_request_file(
            RunOptions {
                workflow: "ask",
                project: Some(&project_id),
                ticket: None,
                repos: None,
                inputs: &[],
                cwd: &repo_dir,
                home: Some(&home),
                install_signals: false,
                exit_on_second_signal: false,
            },
            Some(&req_file2),
            &loaded,
            &paths,
            CancellationToken::new(),
            move |job_id, artifacts_dir| {
                let active_groups = ActiveGroups::new();
                let shell_executor =
                    active_groups.wrap_real_executor(build_shell_executor(job_id, artifacts_dir));
                JobBackends {
                    agent_executor: scripted2_run,
                    shell_executor,
                    transport: Arc::new(RecordingTransport::new()),
                    active_groups,
                }
            },
        ),
    )
    .await
    .expect("second ask run should finish")
    .unwrap();

    approver2.await.unwrap();
    assert_eq!(outcome2.exit_code, 0, "stderr: {}", outcome2.stderr);
    assert!(!req_file2.exists());
    let job_id2 = outcome2.job_id.as_ref().expect("job2 id");
    let checks_path = repo_dir
        .join(".maestro")
        .join(job_id2.as_str())
        .join("checks.txt");
    assert!(checks_path.is_file());
}

#[test]
fn ask_workflow_validates_in_both_profiles() {
    let root = repo_root();
    let dir = tempdir().unwrap();

    for (profile, rel_path) in [
        (Profile::Work, "workflows/work/ask.yaml"),
        (Profile::Personal, "workflows/personal/ask.yaml"),
    ] {
        let paths = isolated_paths(dir.path(), profile);
        let loaded = load_profile(profile, &paths).unwrap();
        let wf_path = root.join(rel_path);

        let out = run_validate(&wf_path, &loaded, &paths, Some(&root), false);
        assert_eq!(
            out.exit_code, 0,
            "{rel_path} failed validation: {}",
            out.stderr
        );
        assert!(
            out.stderr.is_empty(),
            "expected zero warnings for {rel_path}, got: {}",
            out.stderr
        );

        let (validated, warnings) =
            validate_workflow(&wf_path, &loaded, &paths, Some(&root)).unwrap();
        assert!(warnings.is_empty());

        let wf = validated.workflow();
        let step_ids: Vec<&str> = wf.steps.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            step_ids,
            vec![
                "plan",
                "approve-plan",
                "implement",
                "checks",
                "status",
                "diff",
                "review"
            ]
        );
        assert_eq!(
            wf.steps[0].budget.as_ref().and_then(|b| b.tokens),
            Some(300_000)
        );
        // 0003b: opus needs more than 10 turns on real repos (app-link, 27/11).
        assert_eq!(wf.steps[0].budget.as_ref().and_then(|b| b.turns), Some(40));
        assert_eq!(
            wf.steps[2].budget.as_ref().and_then(|b| b.tokens),
            Some(300_000)
        );
        assert_eq!(
            wf.steps[6].budget.as_ref().and_then(|b| b.tokens),
            Some(200_000)
        );

        // Preflight succeeds with empty check (skipped) and with allowlisted check argv list.
        let mut inputs_empty = RunInputs::default();
        inputs_empty.insert("request", "Agregar test");
        let (plan_empty, pf_warns) = preflight(&validated, inputs_empty, &loaded.guard).unwrap();
        assert!(pf_warns.is_empty());
        assert_eq!(
            plan_empty
                .resolved_inputs()
                .get("check")
                .map(String::as_str),
            Some("")
        );

        let mut inputs_check = RunInputs::default();
        inputs_check.insert("request", "Agregar test");
        inputs_check.insert_argv(
            "check",
            vec![
                "cargo".to_owned(),
                "test".to_owned(),
                "--workspace".to_owned(),
            ],
        );
        assert!(preflight(&validated, inputs_check, &loaded.guard).is_ok());

        // Preflight rejects non-allowlisted check command with PolicyDenied.
        let mut inputs_bad = RunInputs::default();
        inputs_bad.insert("request", "Agregar test");
        inputs_bad.insert_argv(
            "check",
            vec!["rm".to_owned(), "-rf".to_owned(), "/".to_owned()],
        );
        let issues = preflight(&validated, inputs_bad, &loaded.guard).unwrap_err();
        assert!(issues.iter().any(|i| i.code == ErrorCode::PolicyDenied));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agy_success_with_only_command_denials_continues_with_warning() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let repo_dir = home.join("Projects/scratch");
    init_git_repo(&repo_dir);

    // Overlay agy.neon -> gemini-4-hydrogen-medium so we replay the real captured fixture directly.
    fs::create_dir_all(&paths.config_root).unwrap();
    fs::write(
        paths.router_yaml(),
        "models:\n  agy.neon: gemini-4-hydrogen-medium\n",
    )
    .unwrap();

    let mut loaded = load_profile(Profile::Personal, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);
    let project_id = ProjectId::new("scratch").unwrap();
    // Under D8, a later active `checks` step with non-empty `check` enables the warning path.
    create_project(
        &loaded,
        &paths,
        project_id.clone(),
        None,
        single_repo(
            "~/Projects/scratch",
            Some(vec![
                "test".to_owned(),
                "-f".to_owned(),
                "README.md".to_owned(),
            ]),
        ),
    )
    .unwrap();

    fs::create_dir_all(paths.workflows_dir()).unwrap();
    fs::write(
        paths.workflows_dir().join("agy-cmd-warn.yaml"),
        concat!(
            "name: agy-cmd-warn\n",
            "profile: personal\n",
            "inputs:\n",
            "  check: { type: argv, default: \"\" }\n",
            "acceptance:\n",
            "  - \"¿Continúa sin bloquear?\"\n",
            "steps:\n",
            "  - id: implement\n",
            "    role: implement\n",
            "    out: handoff.md\n",
            "  - id: checks\n",
            "    when: ${inputs.check} != \"\"\n",
            "    run: ${check}\n",
            "    out: checks.txt\n",
            "  - id: review\n",
            "    role: review\n",
            "    context: [handoff.md]\n",
            "    mcp: []\n",
            "    out: review.md\n",
        ),
    )
    .unwrap();

    let scripted = Arc::new(
        ScriptedExecutor::new(
            &fixtures_root(),
            vec![
                ScriptedCall {
                    program: "agy".to_owned(),
                    fixture_id: "agy/permission-denied-command".to_owned(),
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
    let (shell_spy, recorded_specs) = RecordingShellExecutor::new(vec!["ok".to_owned()], 0);
    let shell_for_run = Arc::new(shell_spy);
    let scripted_for_run = Arc::clone(&scripted);

    let outcome = execute_run_with(
        RunOptions {
            workflow: "agy-cmd-warn",
            project: Some(&project_id),
            ticket: None,
            repos: None,
            inputs: &[],
            cwd: &repo_dir,
            home: Some(&home),
            install_signals: false,
            exit_on_second_signal: false,
        },
        &loaded,
        &paths,
        CancellationToken::new(),
        move |_job, _art| JobBackends {
            agent_executor: scripted_for_run,
            shell_executor: shell_for_run,
            transport: Arc::new(RecordingTransport::new()),
            active_groups: ActiveGroups::new(),
        },
    )
    .await
    .unwrap();

    assert_eq!(outcome.exit_code, 0, "stderr: {}", outcome.stderr);
    assert_eq!(
        outcome.report.as_ref().map(|r| r.status),
        Some(JobStatus::Done)
    );
    assert_eq!(scripted.spawned().len(), 2);

    // Only maestro's own `checks` step ran (`test -f README.md`), never agy's denied `cargo --version`.
    let specs = recorded_specs.lock().unwrap();
    assert_eq!(specs.len(), 1);
    assert!(specs[0].program.ends_with("/test"));
    assert_eq!(specs[0].args, vec!["-f", "README.md"]);

    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    assert!(store
        .pending_approvals(Some(&project_id))
        .unwrap()
        .is_empty());

    let events = store.events_for_project(&project_id, 0, 500).unwrap();
    assert!(
        events.iter().any(|ev| matches!(
            &ev.event,
            Event::Warning {
                code: ErrorCode::PolicyDenied,
                message,
            } if message
                == "agy pidió correr 1 comando(s); no se ejecutaron (los checks los corre maestro)"
        )),
        "expected agy command warning in events, got: {events:?}"
    );
    for ev in &events {
        let json = serde_json::to_string(ev).unwrap();
        assert!(
            !json.contains("cargo --version"),
            "denied command must never appear in events: {json}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agy_denied_command_summary_has_exact_command() {
    // 1. Parser extracts exact CommandLine from real captured agy fixture.
    let fixture_raw =
        fs::read_to_string(fixtures_root().join("agy/permission-denied-command.jsonl")).unwrap();
    let mut parser = AgyAdapter.new_parser("gemini-4-hydrogen-medium");
    for line in fixture_raw.lines() {
        let _ = parser.feed_line(line);
    }
    let parsed = parser.finish(ExitStatusInfo::exited(0), "", 100);
    assert_eq!(parsed.denied_tool_rules, vec!["cargo --version".to_owned()]);
    assert_eq!(
        format_permission_approval_summary(
            AgentKind::Agy,
            &parsed.permission_denials,
            &parsed.denied_tool_rules,
        ),
        "comando: cargo --version"
    );

    // Claude approval summary lists exact derived rules.
    assert_eq!(
        format_permission_approval_summary(
            AgentKind::Claude,
            &["Bash".to_owned(), "Write".to_owned()],
            &[
                "Bash(cargo test --workspace)".to_owned(),
                "Write(src/x.rs)".to_owned(),
            ],
        ),
        "permiso: Bash(cargo test --workspace), Write(src/x.rs)"
    );

    // Long command summary is capped at <= 200 chars.
    let huge_cmd = format!("cargo test {}", "a".repeat(250));
    let capped = format_permission_approval_summary(
        AgentKind::Agy,
        &["command (Bash)".to_owned()],
        &[huge_cmd],
    );
    assert!(capped.starts_with("comando: cargo test "));
    assert!(capped.chars().count() <= 200);

    // 2. End-to-end: when agy denies a command and requests approval (status != SUCCESS),
    //    `approvals.summary` holds `"comando: cargo --version"`, while `events` never leaks it.
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let repo_dir = home.join("Projects/scratch");
    init_git_repo(&repo_dir);

    let mut loaded = load_profile(Profile::Personal, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);
    let project_id = ProjectId::new("scratch").unwrap();
    create_project(
        &loaded,
        &paths,
        project_id.clone(),
        None,
        single_repo("~/Projects/scratch", None),
    )
    .unwrap();

    fs::create_dir_all(paths.workflows_dir()).unwrap();
    fs::write(
        paths.workflows_dir().join("agy-cmd-err.yaml"),
        concat!(
            "name: agy-cmd-err\n",
            "profile: personal\n",
            "acceptance:\n",
            "  - \"¿Muestra comando exacto?\"\n",
            "steps:\n",
            "  - id: implement\n",
            "    role: implement\n",
            "    out: handoff.md\n",
        ),
    )
    .unwrap();

    let agy_lines = vec![
        r#"{"event":"init","conversation_id":"conv-cmd-err","init":{"model":"gemini-4-neon-xhigh","permission_mode":"request-review"}}"#.to_owned(),
        r#"{"event":"step_update","step_update":{"conversation_id":"conv-cmd-err","step_index":1,"state":"ERROR","step_type":"tool","tool_name":"run_command","tool_info":{"name":"run_command","parameters":{"CommandLine":"cargo --version"},"error":{"type":"TOOL_ERROR","message":"user denied permission to run command"}}}}"#.to_owned(),
        r#"{"event":"result","result":{"conversation_id":"conv-cmd-err","status":"ERROR","response":"","num_turns":1,"usage":{"input_tokens":100,"output_tokens":10,"total_tokens":110},"denied_actions":[{"action":"command","display_name":"Bash"}]}}"#.to_owned(),
    ];
    let fake_agy = Arc::new(FakeExecutor::from_lines(agy_lines, 1));

    let db_path = paths.sqlite_db();
    let watch_project = project_id.clone();
    let watcher = tokio::spawn(async move {
        for _ in 0..200 {
            if db_path.exists() {
                if let Ok(store) = Store::open(&db_path, Profile::Personal) {
                    if let Ok(pending) = store.pending_approvals(Some(&watch_project)) {
                        if let Some(apr) = pending.first() {
                            let summary = apr.summary.clone();
                            let id = apr.id.clone();
                            let res = run_approval_decision(&store, &id, false);
                            assert_eq!(res.exit_code, 0);
                            return (id, summary);
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("timed out waiting for agy command approval");
    });

    let outcome = tokio::time::timeout(
        Duration::from_secs(15),
        execute_run_with(
            RunOptions {
                workflow: "agy-cmd-err",
                project: Some(&project_id),
                ticket: None,
                repos: None,
                inputs: &[],
                cwd: &repo_dir,
                home: Some(&home),
                install_signals: false,
                exit_on_second_signal: false,
            },
            &loaded,
            &paths,
            CancellationToken::new(),
            move |_job, _art| JobBackends {
                agent_executor: fake_agy,
                shell_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
                transport: Arc::new(RecordingTransport::new()),
                active_groups: ActiveGroups::new(),
            },
        ),
    )
    .await
    .expect("agy error approval test should complete")
    .unwrap();

    let (apr_id, observed_summary) = watcher.await.unwrap();
    assert_eq!(observed_summary, "[scratch] comando: cargo --version");
    assert!(observed_summary.chars().count() <= 200);
    assert_eq!(outcome.exit_code, 3);

    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    let stored_apr = store.approval(&apr_id).unwrap().expect("approval row");
    assert_eq!(stored_apr.summary, "[scratch] comando: cargo --version");

    let events = store.events_for_project(&project_id, 0, 500).unwrap();
    for ev in &events {
        let json = serde_json::to_string(ev).unwrap();
        assert!(
            !json.contains("cargo --version"),
            "exact command must never appear in events: {json}"
        );
    }
}

#[test]
fn maestro_profile_env_fallback_and_clear_error() {
    assert_eq!(
        resolve_profile_from(Some(Profile::Work), Some("personal")).unwrap(),
        Profile::Work
    );
    assert_eq!(
        resolve_profile_from(None, Some("personal")).unwrap(),
        Profile::Personal
    );
    assert_eq!(
        resolve_profile_from(None, Some("work")).unwrap(),
        Profile::Work
    );

    let err_missing = resolve_profile_from(None, None).unwrap_err();
    assert_eq!(err_missing.code, ErrorCode::ConfigInvalid);
    assert_eq!(
        err_missing.message,
        "falta --profile work|personal (o MAESTRO_PROFILE)"
    );

    let err_blank = resolve_profile_from(None, Some("   ")).unwrap_err();
    assert_eq!(
        err_blank.message,
        "falta --profile work|personal (o MAESTRO_PROFILE)"
    );

    let err_invalid = resolve_profile_from(None, Some("staging")).unwrap_err();
    assert_eq!(err_invalid.code, ErrorCode::ConfigInvalid);
    assert!(err_invalid.message.contains("MAESTRO_PROFILE"));

    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let xdg_cfg = dir.path().join("xdg-config");
    let xdg_state = dir.path().join("xdg-state");

    // 1. Missing both --profile and MAESTRO_PROFILE -> clear Spanish error (exit 2).
    let no_prof = Command::new(env!("CARGO_BIN_EXE_maestro"))
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("MAESTRO_HOME", repo_root())
        .env_remove("MAESTRO_PROFILE")
        .output()
        .expect("maestro without profile should run");
    assert_eq!(no_prof.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&no_prof.stderr);
    assert!(
        stderr.contains("falta --profile work|personal (o MAESTRO_PROFILE)"),
        "expected clear Spanish error, got: {stderr}"
    );

    // 2. MAESTRO_PROFILE=personal works when --profile is omitted.
    let env_ok = Command::new(env!("CARGO_BIN_EXE_maestro"))
        .current_dir(repo_root())
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("MAESTRO_HOME", repo_root())
        .env("MAESTRO_PROFILE", "personal")
        .args(["validate", "workflows/personal/ask.yaml"])
        .output()
        .expect("maestro validate via MAESTRO_PROFILE should run");
    assert_eq!(
        env_ok.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&env_ok.stderr)
    );
    assert!(String::from_utf8_lossy(&env_ok.stdout).contains("valid: ask"));

    // 3. Explicit --profile work overrides MAESTRO_PROFILE=personal.
    let flag_wins = Command::new(env!("CARGO_BIN_EXE_maestro"))
        .current_dir(repo_root())
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("MAESTRO_HOME", repo_root())
        .env("MAESTRO_PROFILE", "personal")
        .args(["--profile", "work", "validate", "workflows/work/ask.yaml"])
        .output()
        .expect("maestro validate with flag override should run");
    assert_eq!(
        flag_wins.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&flag_wins.stderr)
    );
    assert!(String::from_utf8_lossy(&flag_wins.stdout).contains("valid: ask"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn check_argv_validated_against_allowlist_and_not_resplit() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let repo_dir = home.join("Projects/argv-repo");
    init_git_repo(&repo_dir);

    let mut loaded = load_profile(Profile::Personal, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);

    // 1. Disallowed binaries / path-qualified / variable interpolation / tmux are rejected at create.
    for bad_check in [
        vec!["sh".to_owned(), "-c".to_owned(), "echo hi".to_owned()],
        vec!["rm".to_owned(), "-rf".to_owned(), ".".to_owned()],
        vec!["/usr/bin/cargo".to_owned(), "test".to_owned()],
        vec!["${bin}".to_owned(), "test".to_owned()],
        vec!["tmux".to_owned(), "ls".to_owned()],
        vec!["cargo test".to_owned()],
    ] {
        let bad_id = ProjectId::new("bad-check").unwrap();
        let err = create_project(
            &loaded,
            &paths,
            bad_id,
            None,
            single_repo("~/Projects/argv-repo", Some(bad_check.clone())),
        )
        .unwrap_err();
        assert_eq!(
            err.code,
            ErrorCode::PolicyDenied,
            "expected PolicyDenied for {bad_check:?}, got {err:?}"
        );
    }

    // 2. Valid allowlisted argv with space-containing arg and literal `${job}` persists as YAML list.
    let project_id = ProjectId::new("argv-repo").unwrap();
    let check_argv = vec![
        "git".to_owned(),
        "status".to_owned(),
        "--".to_owned(),
        "arg with spaces".to_owned(),
        "${job}".to_owned(),
    ];
    let created = create_project(
        &loaded,
        &paths,
        project_id.clone(),
        None,
        single_repo("~/Projects/argv-repo", Some(check_argv.clone())),
    )
    .unwrap();

    let reloaded = load_project_file(&created, &loaded.profile, &loaded.guard).unwrap();
    assert_eq!(reloaded.check, Some(check_argv));

    // 3. Tampering with project YAML on disk to use a disallowed binary is rejected at project load.
    let bad_yaml_path = paths.projects_dir().join("tampered.yaml");
    fs::write(
        &bad_yaml_path,
        concat!(
            "id: tampered\n",
            "name: tampered\n",
            "profile: personal\n",
            "repo: ~/Projects/argv-repo\n",
            "check:\n",
            "  - curl\n",
            "  - https://example.com\n",
        ),
    )
    .unwrap();
    let load_err = load_project_file(&bad_yaml_path, &loaded.profile, &loaded.guard).unwrap_err();
    assert_eq!(load_err.code, ErrorCode::PolicyDenied);

    // 4. Executing `checks` step runs the exact argv verbatim (no re-splitting, no substitution).
    fs::create_dir_all(paths.workflows_dir()).unwrap();
    fs::write(
        paths.workflows_dir().join("only-checks.yaml"),
        concat!(
            "name: only-checks\n",
            "profile: personal\n",
            "inputs:\n",
            "  check: { type: argv, default: \"\" }\n",
            "acceptance:\n",
            "  - \"¿Ejecuta argv tal cual?\"\n",
            "steps:\n",
            "  - id: checks\n",
            "    when: ${inputs.check} != \"\"\n",
            "    run: ${check}\n",
            "    out: checks.txt\n",
        ),
    )
    .unwrap();

    let (shell_spy, recorded_specs) = RecordingShellExecutor::new(vec!["clean".to_owned()], 0);
    let shell_for_run = Arc::new(shell_spy);

    let outcome = execute_run_with(
        RunOptions {
            workflow: "only-checks",
            project: Some(&project_id),
            ticket: None,
            repos: None,
            inputs: &[],
            cwd: &repo_dir,
            home: Some(&home),
            install_signals: false,
            exit_on_second_signal: false,
        },
        &loaded,
        &paths,
        CancellationToken::new(),
        move |_job, _art| JobBackends {
            agent_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
            shell_executor: shell_for_run,
            transport: Arc::new(RecordingTransport::new()),
            active_groups: ActiveGroups::new(),
        },
    )
    .await
    .unwrap();

    assert_eq!(outcome.exit_code, 0, "stderr: {}", outcome.stderr);
    let specs = recorded_specs.lock().unwrap();
    assert_eq!(specs.len(), 1);
    assert!(specs[0].program.ends_with("/git"));
    assert_eq!(
        specs[0].args,
        vec![
            "status".to_owned(),
            "--".to_owned(),
            "arg with spaces".to_owned(),
            "${job}".to_owned(),
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agy_command_denials_without_check_wait_for_approval() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let repo_dir = home.join("Projects/no-check");
    init_git_repo(&repo_dir);

    fs::create_dir_all(&paths.config_root).unwrap();
    fs::write(
        paths.router_yaml(),
        "models:\n  agy.neon: gemini-4-hydrogen-medium\n",
    )
    .unwrap();

    let mut loaded = load_profile(Profile::Personal, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);
    let project_id = ProjectId::new("no-check").unwrap();
    // Project has NO `check` configured.
    create_project(
        &loaded,
        &paths,
        project_id.clone(),
        None,
        single_repo("~/Projects/no-check", None),
    )
    .unwrap();

    fs::create_dir_all(paths.workflows_dir()).unwrap();
    fs::write(
        paths.workflows_dir().join("agy-no-check.yaml"),
        concat!(
            "name: agy-no-check\n",
            "profile: personal\n",
            "inputs:\n",
            "  check: { type: argv, default: \"\" }\n",
            "acceptance:\n",
            "  - \"¿Pide aprobación si no hay check?\"\n",
            "steps:\n",
            "  - id: implement\n",
            "    role: implement\n",
            "    out: handoff.md\n",
            "  - id: checks\n",
            "    when: ${inputs.check} != \"\"\n",
            "    run: ${check}\n",
            "    out: checks.txt\n",
        ),
    )
    .unwrap();

    let scripted = Arc::new(
        ScriptedExecutor::new(
            &fixtures_root(),
            vec![
                ScriptedCall {
                    program: "agy".to_owned(),
                    fixture_id: "agy/permission-denied-command".to_owned(),
                    exit_code: None,
                    on_spawn: None,
                },
                ScriptedCall {
                    program: "agy".to_owned(),
                    fixture_id: "agy/permission-denied-command".to_owned(),
                    exit_code: None,
                    on_spawn: None,
                },
            ],
        )
        .unwrap(),
    );

    let db_path = paths.sqlite_db();
    let watch_project = project_id.clone();
    let approver = tokio::spawn(async move {
        for _ in 0..200 {
            if db_path.exists() {
                if let Ok(store) = Store::open(&db_path, Profile::Personal) {
                    if let Ok(pending) = store.pending_approvals(Some(&watch_project)) {
                        if let Some(apr) = pending.first() {
                            let summary = apr.summary.clone();
                            let res = run_approval_decision(&store, &apr.id, true);
                            assert_eq!(res.exit_code, 0);
                            return summary;
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("timed out waiting for agy approval when project has no check");
    });

    let scripted_for_run = Arc::clone(&scripted);
    let outcome = tokio::time::timeout(
        Duration::from_secs(15),
        execute_run_with(
            RunOptions {
                workflow: "agy-no-check",
                project: Some(&project_id),
                ticket: None,
                repos: None,
                inputs: &[],
                cwd: &repo_dir,
                home: Some(&home),
                install_signals: false,
                exit_on_second_signal: false,
            },
            &loaded,
            &paths,
            CancellationToken::new(),
            move |_job, _art| JobBackends {
                agent_executor: scripted_for_run,
                shell_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
                transport: Arc::new(RecordingTransport::new()),
                active_groups: ActiveGroups::new(),
            },
        ),
    )
    .await
    .expect("agy no-check test should finish")
    .unwrap();

    let summary = approver.await.unwrap();
    assert_eq!(summary, "[no-check] comando: cargo --version");
    assert_eq!(outcome.exit_code, 3);
    assert_eq!(
        outcome.report.as_ref().map(|r| r.status),
        Some(JobStatus::Blocked)
    );
    // Initial attempt + single retry after approval -> blocked (0002 flow).
    assert_eq!(scripted.spawned().len(), 2);

    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    let events = store.events_for_project(&project_id, 0, 500).unwrap();
    assert!(
        !events.iter().any(|ev| matches!(
            &ev.event,
            Event::Warning { message, .. } if message.contains("agy pidió correr")
        )),
        "must not emit D8 continue warning when check is absent"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agy_mixed_denials_follow_0002() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let repo_dir = home.join("Projects/mixed-deny");
    init_git_repo(&repo_dir);

    let mut loaded = load_profile(Profile::Personal, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);
    let project_id = ProjectId::new("mixed-deny").unwrap();
    // Even WITH a non-empty `check`, mixed denials (`command` + `write`) and non-SUCCESS follow 0002.
    create_project(
        &loaded,
        &paths,
        project_id.clone(),
        None,
        single_repo(
            "~/Projects/mixed-deny",
            Some(vec![
                "test".to_owned(),
                "-f".to_owned(),
                "README.md".to_owned(),
            ]),
        ),
    )
    .unwrap();

    fs::create_dir_all(paths.workflows_dir()).unwrap();
    fs::write(
        paths.workflows_dir().join("agy-mixed.yaml"),
        concat!(
            "name: agy-mixed\n",
            "profile: personal\n",
            "inputs:\n",
            "  check: { type: argv, default: \"\" }\n",
            "acceptance:\n",
            "  - \"¿Sigue 0002 en denegación mixta?\"\n",
            "steps:\n",
            "  - id: implement\n",
            "    role: implement\n",
            "    out: handoff.md\n",
            "  - id: checks\n",
            "    when: ${inputs.check} != \"\"\n",
            "    run: ${check}\n",
            "    out: checks.txt\n",
        ),
    )
    .unwrap();

    // Case 1: SUCCESS with mixed denials (`command` + `write`) -> waiting_approval -> 1 retry -> blocked.
    let mixed_lines = vec![
        r#"{"event":"init","conversation_id":"conv-mixed","init":{"model":"gemini-4-neon-xhigh","permission_mode":"request-review"}}"#.to_owned(),
        r#"{"event":"step_update","step_update":{"conversation_id":"conv-mixed","step_index":1,"state":"ERROR","step_type":"tool","tool_name":"run_command","tool_info":{"name":"run_command","parameters":{"CommandLine":"cargo --version"},"error":{"type":"TOOL_ERROR","message":"user denied permission to run command"}}}}"#.to_owned(),
        r#"{"event":"result","result":{"conversation_id":"conv-mixed","status":"SUCCESS","response":"partial","num_turns":1,"usage":{"input_tokens":100,"output_tokens":10,"total_tokens":110},"denied_actions":[{"action":"command","display_name":"Bash"},{"action":"write","display_name":"Write"}]}}"#.to_owned(),
    ];
    let fake_mixed = Arc::new(FakeExecutor::from_lines(mixed_lines, 0));
    let shell_spy = Arc::new(FakeExecutor::from_lines(Vec::new(), 0));

    let db_path = paths.sqlite_db();
    let watch_project = project_id.clone();
    let approver = tokio::spawn(async move {
        for _ in 0..200 {
            if db_path.exists() {
                if let Ok(store) = Store::open(&db_path, Profile::Personal) {
                    if let Ok(pending) = store.pending_approvals(Some(&watch_project)) {
                        if let Some(apr) = pending.first() {
                            let summary = apr.summary.clone();
                            let res = run_approval_decision(&store, &apr.id, true);
                            assert_eq!(res.exit_code, 0);
                            return summary;
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("timed out waiting for mixed-denial approval");
    });

    let fake_mixed_run = Arc::clone(&fake_mixed);
    let shell_for_run = Arc::clone(&shell_spy);
    let outcome = tokio::time::timeout(
        Duration::from_secs(15),
        execute_run_with(
            RunOptions {
                workflow: "agy-mixed",
                project: Some(&project_id),
                ticket: None,
                repos: None,
                inputs: &[],
                cwd: &repo_dir,
                home: Some(&home),
                install_signals: false,
                exit_on_second_signal: false,
            },
            &loaded,
            &paths,
            CancellationToken::new(),
            move |_job, _art| JobBackends {
                agent_executor: fake_mixed_run,
                shell_executor: shell_for_run,
                transport: Arc::new(RecordingTransport::new()),
                active_groups: ActiveGroups::new(),
            },
        ),
    )
    .await
    .expect("mixed denial test should finish")
    .unwrap();

    let summary = approver.await.unwrap();
    assert!(summary.contains("comando: cargo --version"));
    assert!(summary.contains("Write"));
    assert_eq!(outcome.exit_code, 3);
    assert_eq!(
        outcome.report.as_ref().map(|r| r.status),
        Some(JobStatus::Blocked)
    );
    assert_eq!(fake_mixed.spawn_count(), 2);
    assert_eq!(shell_spy.spawn_count(), 0);

    // Case 2: non-SUCCESS (`ERROR`) with only `command` denial + active check -> still 0002 flow.
    let err_lines = vec![
        r#"{"event":"init","conversation_id":"conv-err2","init":{"model":"gemini-4-neon-xhigh","permission_mode":"request-review"}}"#.to_owned(),
        r#"{"event":"step_update","step_update":{"conversation_id":"conv-err2","step_index":1,"state":"ERROR","step_type":"tool","tool_name":"run_command","tool_info":{"name":"run_command","parameters":{"CommandLine":"cargo --version"},"error":{"type":"TOOL_ERROR","message":"user denied permission to run command"}}}}"#.to_owned(),
        r#"{"event":"result","result":{"conversation_id":"conv-err2","status":"ERROR","response":"","num_turns":1,"usage":{"input_tokens":100,"output_tokens":10,"total_tokens":110},"denied_actions":[{"action":"command","display_name":"Bash"}]}}"#.to_owned(),
    ];
    let fake_err = Arc::new(FakeExecutor::from_lines(err_lines, 1));
    let db_path2 = paths.sqlite_db();
    let watch_project2 = project_id.clone();
    let approver2 = tokio::spawn(async move {
        for _ in 0..200 {
            if let Ok(store) = Store::open(&db_path2, Profile::Personal) {
                if let Ok(pending) = store.pending_approvals(Some(&watch_project2)) {
                    if let Some(apr) = pending.first() {
                        let res = run_approval_decision(&store, &apr.id, true);
                        assert_eq!(res.exit_code, 0);
                        return;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("timed out waiting for non-SUCCESS approval");
    });

    let fake_err_run = Arc::clone(&fake_err);
    let outcome2 = tokio::time::timeout(
        Duration::from_secs(15),
        execute_run_with(
            RunOptions {
                workflow: "agy-mixed",
                project: Some(&project_id),
                ticket: None,
                repos: None,
                inputs: &[],
                cwd: &repo_dir,
                home: Some(&home),
                install_signals: false,
                exit_on_second_signal: false,
            },
            &loaded,
            &paths,
            CancellationToken::new(),
            move |_job, _art| JobBackends {
                agent_executor: fake_err_run,
                shell_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
                transport: Arc::new(RecordingTransport::new()),
                active_groups: ActiveGroups::new(),
            },
        ),
    )
    .await
    .expect("non-SUCCESS test should finish")
    .unwrap();

    approver2.await.unwrap();
    assert_eq!(outcome2.exit_code, 3);
    assert_eq!(fake_err.spawn_count(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn request_file_outside_requests_dir_or_bad_mode_exits_2() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let repo_dir = home.join("Projects/req-sec");
    init_git_repo(&repo_dir);

    let mut loaded = load_profile(Profile::Personal, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);
    let project_id = ProjectId::new("req-sec").unwrap();
    create_project(
        &loaded,
        &paths,
        project_id.clone(),
        None,
        single_repo("~/Projects/req-sec", None),
    )
    .unwrap();

    let req_dir = paths.state_root.join("requests");
    fs::create_dir_all(&req_dir).unwrap();
    fs::set_permissions(&req_dir, fs::Permissions::from_mode(0o700)).unwrap();

    // 1. Outside <state_root>/requests/ (even with mode 0600) -> exit 2.
    let outside = dir.path().join("outside.md");
    fs::write(&outside, "pedido fuera\n").unwrap();
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o600)).unwrap();

    // 2. Symlink inside <state_root>/requests/ pointing outside -> exit 2.
    let link_req = req_dir.join("symlink.md");
    symlink(&outside, &link_req).unwrap();

    // 3. Inside <state_root>/requests/ with mode 0644 (not 0600) -> exit 2.
    let bad_mode = req_dir.join("world-readable.md");
    fs::write(&bad_mode, "pedido 0644\n").unwrap();
    fs::set_permissions(&bad_mode, fs::Permissions::from_mode(0o644)).unwrap();

    // 4. Inside <state_root>/requests/ with mode 0600 but > 128 KiB -> exit 2.
    let too_big = req_dir.join("too-big.md");
    let oversized = "x".repeat(usize::try_from(REQUEST_FILE_MAX_BYTES).unwrap() + 1);
    fs::write(&too_big, oversized).unwrap();
    fs::set_permissions(&too_big, fs::Permissions::from_mode(0o600)).unwrap();

    for bad_path in [&outside, &link_req, &bad_mode, &too_big] {
        let agent_spy = Arc::new(FakeExecutor::from_lines(Vec::new(), 0));
        let agent_for_run = Arc::clone(&agent_spy);
        let outcome = execute_run_with_request_file(
            RunOptions {
                workflow: "ask",
                project: Some(&project_id),
                ticket: None,
                repos: None,
                inputs: &[],
                cwd: &repo_dir,
                home: Some(&home),
                install_signals: false,
                exit_on_second_signal: false,
            },
            Some(bad_path),
            &loaded,
            &paths,
            CancellationToken::new(),
            move |_job, _art| JobBackends {
                agent_executor: agent_for_run,
                shell_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
                transport: Arc::new(RecordingTransport::new()),
                active_groups: ActiveGroups::new(),
            },
        )
        .await
        .unwrap();

        assert_eq!(
            outcome.exit_code,
            2,
            "expected exit 2 for {}, got stderr: {}",
            bad_path.display(),
            outcome.stderr
        );
        assert_eq!(agent_spy.spawn_count(), 0);
        assert!(
            fs::symlink_metadata(bad_path).is_ok(),
            "rejected request file {} must not be deleted",
            bad_path.display()
        );
    }

    // Verify the real CLI binary also exits 2 on bad mode and outside path.
    let bin_out = Command::new(env!("CARGO_BIN_EXE_maestro"))
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", dir.path().join("xdg-config"))
        .env("XDG_STATE_HOME", dir.path().join("xdg-state"))
        .env("MAESTRO_HOME", repo_root())
        .args([
            "--profile",
            "personal",
            "run",
            "ask",
            "--project",
            "req-sec",
            "--request-file",
            outside.to_str().unwrap(),
        ])
        .output()
        .expect("maestro run with outside request-file should execute");
    assert_eq!(bin_out.status.code(), Some(2));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn request_file_deleted_when_job_ends() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let repo_dir = home.join("Projects/req-del");
    init_git_repo(&repo_dir);

    let mut loaded = load_profile(Profile::Personal, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);
    let project_id = ProjectId::new("req-del").unwrap();
    create_project(
        &loaded,
        &paths,
        project_id.clone(),
        None,
        single_repo("~/Projects/req-del", None),
    )
    .unwrap();

    // 1. Blocked (approve-plan rejected) -> request file deleted.
    let req_blocked = write_private_request_file(&paths, "blocked-req.md", "pedido bloqueado\n");
    let scripted_blocked = Arc::new(
        ScriptedExecutor::new(
            &fixtures_root(),
            vec![ScriptedCall {
                program: "claude".to_owned(),
                fixture_id: "claude/ok".to_owned(),
                exit_code: None,
                on_spawn: None,
            }],
        )
        .unwrap(),
    );
    let db_path = paths.sqlite_db();
    let proj_reject = project_id.clone();
    let rejecter = tokio::spawn(async move {
        for _ in 0..200 {
            if db_path.exists() {
                if let Ok(store) = Store::open(&db_path, Profile::Personal) {
                    if let Ok(pending) = store.pending_approvals(Some(&proj_reject)) {
                        if let Some(apr) = pending.first() {
                            let res = run_approval_decision(&store, &apr.id, false);
                            assert_eq!(res.exit_code, 0);
                            return;
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("timed out waiting for approve-plan to reject");
    });

    let blocked_out = tokio::time::timeout(
        Duration::from_secs(15),
        execute_run_with_request_file(
            RunOptions {
                workflow: "ask",
                project: Some(&project_id),
                ticket: None,
                repos: None,
                inputs: &[],
                cwd: &repo_dir,
                home: Some(&home),
                install_signals: false,
                exit_on_second_signal: false,
            },
            Some(&req_blocked),
            &loaded,
            &paths,
            CancellationToken::new(),
            move |_job, _art| JobBackends {
                agent_executor: scripted_blocked,
                shell_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
                transport: Arc::new(RecordingTransport::new()),
                active_groups: ActiveGroups::new(),
            },
        ),
    )
    .await
    .expect("blocked ask run should finish")
    .unwrap();

    rejecter.await.unwrap();
    assert_eq!(
        blocked_out.report.as_ref().map(|r| r.status),
        Some(JobStatus::Blocked)
    );
    assert!(
        !req_blocked.exists(),
        "request file must be deleted when job blocks"
    );

    // 2. Cancelled -> request file deleted.
    let req_cancel = write_private_request_file(&paths, "cancel-req.md", "pedido cancelado\n");
    let cancel_token = CancellationToken::new();
    cancel_token.cancel();
    let cancel_out = execute_run_with_request_file(
        RunOptions {
            workflow: "ask",
            project: Some(&project_id),
            ticket: None,
            repos: None,
            inputs: &[],
            cwd: &repo_dir,
            home: Some(&home),
            install_signals: false,
            exit_on_second_signal: false,
        },
        Some(&req_cancel),
        &loaded,
        &paths,
        cancel_token,
        move |_job, _art| JobBackends {
            agent_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
            shell_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
            transport: Arc::new(RecordingTransport::new()),
            active_groups: ActiveGroups::new(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        cancel_out.report.as_ref().map(|r| r.status),
        Some(JobStatus::Cancelled)
    );
    assert!(
        !req_cancel.exists(),
        "request file must be deleted when job is cancelled"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ask_workflow_has_diff_before_review() {
    let root = repo_root();
    let dir = tempdir().unwrap();

    // 1. Structural check on both profiles' ask.yaml.
    for (profile, rel_path) in [
        (Profile::Work, "workflows/work/ask.yaml"),
        (Profile::Personal, "workflows/personal/ask.yaml"),
    ] {
        let paths = isolated_paths(dir.path(), profile);
        let loaded = load_profile(profile, &paths).unwrap();
        let (validated, _) =
            validate_workflow(&root.join(rel_path), &loaded, &paths, Some(&root)).unwrap();
        let wf = validated.workflow();

        let status_idx = wf
            .steps
            .iter()
            .position(|s| s.id.as_str() == "status")
            .expect("status step must exist");
        let diff_idx = wf
            .steps
            .iter()
            .position(|s| s.id.as_str() == "diff")
            .expect("diff step must exist");
        let review_idx = wf
            .steps
            .iter()
            .position(|s| s.id.as_str() == "review")
            .expect("review step must exist");
        assert!(status_idx < review_idx, "status must precede review");
        assert_eq!(
            diff_idx + 1,
            review_idx,
            "diff must immediately precede review"
        );
        assert_eq!(
            wf.steps[status_idx].run.as_deref(),
            Some("git status --porcelain --untracked-files=all")
        );
        assert_eq!(
            wf.steps[status_idx].out.as_deref(),
            Some("status-${repo}.txt")
        );
        assert_eq!(wf.steps[diff_idx].run.as_deref(), Some("git diff HEAD"));
        assert_eq!(
            wf.steps[diff_idx].out.as_deref(),
            Some("diff-${repo}.patch")
        );
        assert!(wf.steps[review_idx]
            .context
            .iter()
            .any(|c| c == "status-${repo}.txt"));
        assert!(wf.steps[review_idx]
            .context
            .iter()
            .any(|c| c == "diff-${repo}.patch"));
    }

    // 2. End-to-end: `status` captures untracked files and `diff` captures `git diff HEAD`,
    //    feeding both into `review` without touching the git index.
    let home = dir.path().join("home-e2e");
    let paths = isolated_paths(&dir.path().join("e2e"), Profile::Personal);
    let repo_dir = home.join("Projects/diff-proj");
    init_git_repo(&repo_dir);
    fs::write(
        repo_dir.join("README.md"),
        "# scratch\nDIFF_MARKER_LINE_42\n",
    )
    .unwrap();
    fs::write(
        repo_dir.join("new_untracked_file.txt"),
        "archivo nuevo creado por implement\n",
    )
    .unwrap();

    let mut loaded = load_profile(Profile::Personal, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);
    let project_id = ProjectId::new("diff-proj").unwrap();
    create_project(
        &loaded,
        &paths,
        project_id.clone(),
        None,
        single_repo("~/Projects/diff-proj", None),
    )
    .unwrap();

    let req_file = write_private_request_file(&paths, "diff-req.md", "Revisar cambio\n");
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
    let watch_project = project_id.clone();
    let approver = tokio::spawn(async move {
        for _ in 0..200 {
            if db_path.exists() {
                if let Ok(store) = Store::open(&db_path, Profile::Personal) {
                    if let Ok(pending) = store.pending_approvals(Some(&watch_project)) {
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
        execute_run_with_request_file(
            RunOptions {
                workflow: "ask",
                project: Some(&project_id),
                ticket: None,
                repos: None,
                inputs: &[],
                cwd: &repo_dir,
                home: Some(&home),
                install_signals: false,
                exit_on_second_signal: false,
            },
            Some(&req_file),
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
    .expect("ask diff test should finish")
    .unwrap();

    approver.await.unwrap();
    assert_eq!(outcome.exit_code, 0, "stderr: {}", outcome.stderr);

    let job_id = outcome.job_id.as_ref().expect("job id");
    let job_art = repo_dir.join(".maestro").join(job_id.as_str());
    let status_out = fs::read_to_string(job_art.join("status-diff-proj.txt")).unwrap();
    assert!(
        status_out.contains("?? new_untracked_file.txt"),
        "status-diff-proj.txt missing untracked file: {status_out}"
    );
    let patch = fs::read_to_string(job_art.join("diff-diff-proj.patch")).unwrap();
    assert!(
        patch.contains("DIFF_MARKER_LINE_42"),
        "diff-diff-proj.patch missing diff: {patch}"
    );

    let review_ckpt = fs::read_to_string(job_art.join("checkpoints/review-1.json")).unwrap();
    assert!(review_ckpt.contains("status-diff-proj.txt"));
    assert!(review_ckpt.contains("diff-diff-proj.patch"));

    // Review Claude stdin includes both status-diff-proj.txt and diff-diff-proj.patch context items.
    let spawned = scripted.spawned();
    assert_eq!(spawned.len(), 3);
    let review_stdin = spawned[2].stdin.as_deref().unwrap_or("");
    assert!(review_stdin.contains("status-diff-proj.txt"));
    assert!(review_stdin.contains("new_untracked_file.txt"));
    assert!(review_stdin.contains("diff-diff-proj.patch"));
    assert!(review_stdin.contains("DIFF_MARKER_LINE_42"));
}

#[test]
fn maestro_profile_invalid_exits_2() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let xdg_cfg = dir.path().join("xdg-config");
    let xdg_state = dir.path().join("xdg-state");

    let out = Command::new(env!("CARGO_BIN_EXE_maestro"))
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("MAESTRO_HOME", repo_root())
        .env("MAESTRO_PROFILE", "staging")
        .args(["project", "list"])
        .output()
        .expect("maestro with invalid MAESTRO_PROFILE should execute");

    assert_eq!(
        out.status.code(),
        Some(2),
        "expected exit 2, got {:?}, stderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("MAESTRO_PROFILE") && stderr.contains("staging"),
        "expected clear Spanish error naming invalid MAESTRO_PROFILE, got: {stderr}"
    );
}

#[test]
fn project_yaml_mode_0600_and_sensitive_repo_rejected() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);
    fs::create_dir_all(home.join("Projects")).unwrap();

    // 1. Valid project YAML created by create_project has mode 0600.
    let ok_repo = home.join("Projects/good-repo");
    fs::create_dir_all(ok_repo.join(".git")).unwrap();

    let mut loaded = load_profile(Profile::Personal, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);
    let ok_id = ProjectId::new("good-repo").unwrap();
    let created = create_project(
        &loaded,
        &paths,
        ok_id,
        None,
        single_repo("~/Projects/good-repo", None),
    )
    .unwrap();
    let mode = fs::metadata(&created).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        mode, 0o600,
        "project YAML must be mode 0600, got {mode:04o}"
    );

    // 2. Symlinks to sensitive directories (~/.ssh, ~/.gnupg, ~/.aws, /etc, /) are rejected even
    //    if they live under ~/Projects/ and even if fake .git exists inside them.
    let fake_ssh = home.join(".ssh");
    let fake_gnupg = home.join(".gnupg");
    let fake_aws = home.join(".aws");
    fs::create_dir_all(fake_ssh.join(".git")).unwrap();
    fs::create_dir_all(fake_gnupg.join(".git")).unwrap();
    fs::create_dir_all(fake_aws.join(".git")).unwrap();

    let ssh_link = home.join("Projects/ssh-link");
    let gnupg_link = home.join("Projects/gnupg-link");
    let aws_link = home.join("Projects/aws-link");
    let etc_link = home.join("Projects/etc-link");
    let root_link = home.join("Projects/root-link");
    symlink(&fake_ssh, &ssh_link).unwrap();
    symlink(&fake_gnupg, &gnupg_link).unwrap();
    symlink(&fake_aws, &aws_link).unwrap();
    symlink(Path::new("/etc"), &etc_link).unwrap();
    symlink(Path::new("/"), &root_link).unwrap();

    for (slug, repo_arg) in [
        ("sens-ssh-link", "~/Projects/ssh-link"),
        ("sens-gnupg-link", "~/Projects/gnupg-link"),
        ("sens-aws-link", "~/Projects/aws-link"),
        ("sens-etc-link", "~/Projects/etc-link"),
        ("sens-root-link", "~/Projects/root-link"),
        ("sens-ssh-direct", "~/.ssh"),
        ("sens-etc-direct", "/etc"),
        ("sens-root-direct", "/"),
    ] {
        let id = ProjectId::new(slug).unwrap();
        let err = create_project(
            &loaded,
            &paths,
            id.clone(),
            None,
            single_repo(repo_arg, None),
        )
        .unwrap_err();
        assert_eq!(
            err.code,
            ErrorCode::PolicyDenied,
            "expected PolicyDenied for {repo_arg}, got {err:?}"
        );
        assert!(
            !paths.project_file(&id).exists(),
            "YAML must not be written for sensitive repo {repo_arg}"
        );
    }

    // 3. Even if a YAML file on disk points to a symlink to ~/.ssh, load_project_file rejects it.
    let rogue_yaml = paths.projects_dir().join("rogue-ssh.yaml");
    fs::write(
        &rogue_yaml,
        concat!(
            "id: rogue-ssh\n",
            "name: rogue-ssh\n",
            "profile: personal\n",
            "repo: ~/Projects/ssh-link\n",
        ),
    )
    .unwrap();
    let err_load = load_project_file(&rogue_yaml, &loaded.profile, &loaded.guard).unwrap_err();
    assert_eq!(err_load.code, ErrorCode::PolicyDenied);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn request_file_deleted_on_early_exit() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let repo_dir = home.join("Projects/req-early");
    init_git_repo(&repo_dir);

    let mut loaded = load_profile(Profile::Personal, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);
    let project_id = ProjectId::new("req-early").unwrap();
    create_project(
        &loaded,
        &paths,
        project_id.clone(),
        None,
        single_repo("~/Projects/req-early", None),
    )
    .unwrap();

    fs::create_dir_all(paths.workflows_dir()).unwrap();
    fs::write(
        paths.workflows_dir().join("bad-schema.yaml"),
        "name: bad-schema\nprofile: personal\nsteps: []\n",
    )
    .unwrap();
    fs::write(
        paths.workflows_dir().join("needs-extra.yaml"),
        concat!(
            "name: needs-extra\n",
            "profile: personal\n",
            "inputs:\n",
            "  request: { type: string, required: true }\n",
            "  ticket: { type: string, required: true }\n",
            "acceptance:\n",
            "  - \"¿Termina bien?\"\n",
            "steps:\n",
            "  - id: status\n",
            "    run: git status\n",
        ),
    )
    .unwrap();

    let unknown_project = ProjectId::new("unknown-proj").unwrap();
    let dup_inputs = vec!["request=duplicado".to_owned()];

    let cases: Vec<(&str, Option<&ProjectId>, &[String], &str)> = vec![
        ("nonexistent-wf", Some(&project_id), &[], "missing-wf.md"),
        ("bad-schema", Some(&project_id), &[], "invalid-wf.md"),
        ("needs-extra", Some(&project_id), &[], "preflight-fail.md"),
        ("ask", Some(&unknown_project), &[], "unknown-proj.md"),
        ("ask", Some(&project_id), &dup_inputs, "dup-request.md"),
    ];

    for (workflow, target_proj, inputs, file_name) in cases {
        let req_file = write_private_request_file(&paths, file_name, "pedido sensible temporal\n");
        let agent_spy = Arc::new(FakeExecutor::from_lines(Vec::new(), 0));
        let agent_for_run = Arc::clone(&agent_spy);

        let outcome = execute_run_with_request_file(
            RunOptions {
                workflow,
                project: target_proj,
                ticket: None,
                repos: None,
                inputs,
                cwd: &repo_dir,
                home: Some(&home),
                install_signals: false,
                exit_on_second_signal: false,
            },
            Some(&req_file),
            &loaded,
            &paths,
            CancellationToken::new(),
            move |_job, _art| JobBackends {
                agent_executor: agent_for_run,
                shell_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
                transport: Arc::new(RecordingTransport::new()),
                active_groups: ActiveGroups::new(),
            },
        )
        .await
        .unwrap();

        assert_eq!(
            outcome.exit_code, 2,
            "expected exit 2 for case {file_name}, stderr: {}",
            outcome.stderr
        );
        assert!(outcome.job_id.is_none());
        assert_eq!(agent_spy.spawn_count(), 0);
        assert!(
            !req_file.exists(),
            "request file {file_name} must be deleted on early exit"
        );
    }
}

#[test]
fn project_add_and_new_errors_exit_2() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let xdg_cfg = dir.path().join("xdg-config");
    let xdg_state = dir.path().join("xdg-state");
    let plain_dir = home.join("Projects/plain-dir");
    let valid_repo = home.join("Projects/valid-repo");
    fs::create_dir_all(&plain_dir).unwrap();
    fs::create_dir_all(valid_repo.join(".git")).unwrap();

    let run_cli = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_maestro"))
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &xdg_cfg)
            .env("XDG_STATE_HOME", &xdg_state)
            .env("MAESTRO_HOME", repo_root())
            .args(args)
            .output()
            .expect("maestro project command should execute")
    };

    // 1. Missing path -> exit 2.
    let missing = run_cli(&[
        "--profile",
        "personal",
        "project",
        "add",
        "missing-proj",
        "~/Projects/no-existe",
    ]);
    assert_eq!(
        missing.status.code(),
        Some(2),
        "stderr: {}",
        String::from_utf8_lossy(&missing.stderr)
    );

    // 2. Non-git directory -> exit 2.
    let nongit = run_cli(&[
        "--profile",
        "personal",
        "project",
        "add",
        "plain-dir",
        "~/Projects/plain-dir",
    ]);
    assert_eq!(
        nongit.status.code(),
        Some(2),
        "stderr: {}",
        String::from_utf8_lossy(&nongit.stderr)
    );

    // 3. Valid `project new` succeeds (0), then duplicate `new` and `add` both exit 2.
    let ok = run_cli(&[
        "--profile",
        "personal",
        "project",
        "new",
        "valid-repo",
        "--repo",
        "~/Projects/valid-repo",
    ]);
    assert_eq!(
        ok.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&ok.stderr)
    );

    let dup_new = run_cli(&[
        "--profile",
        "personal",
        "project",
        "new",
        "valid-repo",
        "--repo",
        "~/Projects/valid-repo",
    ]);
    assert_eq!(
        dup_new.status.code(),
        Some(2),
        "stderr: {}",
        String::from_utf8_lossy(&dup_new.stderr)
    );

    let dup_add = run_cli(&[
        "--profile",
        "personal",
        "project",
        "add",
        "valid-repo",
        "~/Projects/valid-repo",
    ]);
    assert_eq!(
        dup_add.status.code(),
        Some(2),
        "stderr: {}",
        String::from_utf8_lossy(&dup_add.stderr)
    );

    // 4. Sensitive path and disallowed check binary (PolicyDenied) -> exit 2.
    let sens = run_cli(&[
        "--profile",
        "personal",
        "project",
        "add",
        "bad-ssh",
        "~/.ssh",
    ]);
    assert_eq!(
        sens.status.code(),
        Some(2),
        "stderr: {}",
        String::from_utf8_lossy(&sens.stderr)
    );

    let bad_check = run_cli(&[
        "--profile",
        "personal",
        "project",
        "new",
        "other-repo",
        "--repo",
        "~/Projects/valid-repo",
        "--check",
        "rm -rf /",
    ]);
    assert_eq!(
        bad_check.status.code(),
        Some(2),
        "stderr: {}",
        String::from_utf8_lossy(&bad_check.stderr)
    );
}
