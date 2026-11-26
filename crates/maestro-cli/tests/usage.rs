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
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use maestro_adapters::{Adapter, AgyAdapter};
use maestro_core::{
    sha256_hex, AgentKind, ErrorCode, Event, ExitStatusInfo, JobStatus, Profile, ProjectConfig,
    ProjectId, SkipReason,
};
use maestro_engine::exec::approval::format_permission_approval_summary;
use maestro_engine::{preflight, RunInputs};
use maestro_notify::RecordingTransport;
use maestro_store::Store;
use maestro_supervisor::{FakeExecutor, ScriptedCall, ScriptedExecutor};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

use crate::approve_cmd::run_approval_decision;
use crate::args::{resolve_profile_from, Cli, Command as CliCommand, ProjectCommand};
use crate::config_loader::load_profile;
use crate::paths::ConfigPaths;
use crate::project_cmd::create_project;
use crate::run_cmd::{execute_run_with, execute_run_with_request_file, RunOptions};
use crate::validate_cmd::{run_validate, validate_workflow};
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
            action: ProjectCommand::Add { id, path, name },
        }) => {
            assert_eq!(id.as_str(), "mi-app");
            assert_eq!(path, "~/Projects/mi-app");
            assert!(name.is_none());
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
    assert_eq!(cfg.repo, "~/Projects/mi-app");
    assert!(cfg.check.is_none());

    // Backwards-compatible optional `check` field parses cleanly when present.
    let with_check = format!("{raw}check: \"cargo test --workspace\"\n");
    let cfg_with_check = ProjectConfig::from_yaml(&with_check).unwrap();
    assert_eq!(
        cfg_with_check.check.as_deref(),
        Some("cargo test --workspace")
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
        "~/Projects/no-existe",
        None,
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
        "~/Projects/plain-dir",
        None,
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
        "~/Projects/valid-repo",
        None,
    )
    .unwrap();
    assert!(created.is_file());

    // 4. Duplicate id is rejected with ConfigInvalid in Spanish.
    let err_dup =
        create_project(&loaded, &paths, valid_id, "~/Projects/valid-repo", None).unwrap_err();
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
    let created_wt = create_project(&loaded, &paths, wt_id, "~/Projects/wt-repo", None).unwrap();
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
        "~/Projects/scratch",
        None,
    )
    .unwrap();

    let secret_request = "PEDIDO_SECRETO_UNICO_NO_LOGUEAR_987654321";
    let req_dir = paths.state_root.join("requests");
    fs::create_dir_all(&req_dir).unwrap();
    let req_file = req_dir.join("20261126-scratch.md");
    fs::write(&req_file, format!("{secret_request}\n")).unwrap();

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
            request_file,
            inputs,
        }) => {
            assert_eq!(workflow, "ask");
            assert_eq!(project.as_ref().map(ProjectId::as_str), Some("scratch"));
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

    let job_id = outcome.job_id.as_ref().expect("job id");
    let job_art = repo_dir.join(".maestro").join(job_id.as_str());
    assert!(job_art.join("plan.md").is_file());
    assert!(job_art.join("handoff.md").is_file());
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

    // Now set `check: "test -f README.md"` on the project YAML and verify `checks` runs.
    let proj_yaml = paths.project_file(&project_id);
    let existing = fs::read_to_string(&proj_yaml).unwrap();
    fs::write(
        &proj_yaml,
        format!("{existing}check: \"test -f README.md\"\n"),
    )
    .unwrap();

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
            vec!["plan", "approve-plan", "implement", "checks", "review"]
        );
        assert_eq!(
            wf.steps[0].budget.as_ref().and_then(|b| b.tokens),
            Some(60_000)
        );
        assert_eq!(
            wf.steps[2].budget.as_ref().and_then(|b| b.tokens),
            Some(300_000)
        );
        assert_eq!(
            wf.steps[4].budget.as_ref().and_then(|b| b.tokens),
            Some(80_000)
        );

        // Preflight succeeds with empty check (skipped) and with allowlisted check command.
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
        inputs_check.insert("check", "cargo test --workspace");
        assert!(preflight(&validated, inputs_check, &loaded.guard).is_ok());

        // Preflight rejects non-allowlisted check command with PolicyDenied.
        let mut inputs_bad = RunInputs::default();
        inputs_bad.insert("request", "Agregar test");
        inputs_bad.insert("check", "rm -rf /");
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
    create_project(
        &loaded,
        &paths,
        project_id.clone(),
        "~/Projects/scratch",
        None,
    )
    .unwrap();

    fs::create_dir_all(paths.workflows_dir()).unwrap();
    fs::write(
        paths.workflows_dir().join("agy-cmd-warn.yaml"),
        concat!(
            "name: agy-cmd-warn\n",
            "profile: personal\n",
            "acceptance:\n",
            "  - \"¿Continúa sin bloquear?\"\n",
            "steps:\n",
            "  - id: implement\n",
            "    role: implement\n",
            "    out: handoff.md\n",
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
    let shell_spy = Arc::new(FakeExecutor::from_lines(Vec::new(), 0));
    let shell_for_run = Arc::clone(&shell_spy);
    let scripted_for_run = Arc::clone(&scripted);

    let outcome = execute_run_with(
        RunOptions {
            workflow: "agy-cmd-warn",
            project: Some(&project_id),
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
    assert_eq!(
        shell_spy.spawn_count(),
        0,
        "must never execute denied agy commands"
    );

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
        "~/Projects/scratch",
        None,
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
    assert_eq!(observed_summary, "comando: cargo --version");
    assert!(observed_summary.chars().count() <= 200);
    assert_eq!(outcome.exit_code, 3);

    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    let stored_apr = store.approval(&apr_id).unwrap().expect("approval row");
    assert_eq!(stored_apr.summary, "comando: cargo --version");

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

    // 1. Missing both --profile and MAESTRO_PROFILE -> clear Spanish error.
    let no_prof = Command::new(env!("CARGO_BIN_EXE_maestro"))
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("MAESTRO_HOME", repo_root())
        .env_remove("MAESTRO_PROFILE")
        .output()
        .expect("maestro without profile should run");
    assert!(!no_prof.status.success());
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
