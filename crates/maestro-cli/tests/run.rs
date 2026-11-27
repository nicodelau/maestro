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
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use maestro_core::{ErrorCode, JobStatus, Profile, ProjectId};
use maestro_engine::RunInputs;
use maestro_notify::RecordingTransport;
use maestro_store::Store;
use maestro_supervisor::{FakeExecutor, ScriptedCall, ScriptedExecutor};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

use crate::approve_cmd::run_approval_decision;
use crate::args::{Cli, Command as CliCommand};
use crate::config_loader::load_profile;
use crate::jobs_cmd::run_jobs;
use crate::paths::ConfigPaths;
use crate::project_cmd::{create_project, RepoInput};
use crate::run_cmd::{
    execute_run_with, resolve_project_with_home, resolve_workflow_spec, RunOptions,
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

    let commit = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=Maestro Test",
            "-c",
            "user.email=maestro@test.local",
            "commit",
            "--allow-empty",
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

fn register_personal_project(
    paths: &ConfigPaths,
    home: &Path,
    id: &str,
    repo_spec: &str,
) -> ProjectId {
    let mut loaded = load_profile(Profile::Personal, paths).expect("load personal profile");
    loaded.guard = loaded.guard.with_home(home);
    let project_id = ProjectId::new(id).expect("valid project id");
    create_project(
        &loaded,
        paths,
        project_id.clone(),
        None,
        vec![RepoInput {
            name: None,
            path: repo_spec.to_owned(),
            primary: true,
            check: None,
        }],
    )
    .expect("create project yaml");
    project_id
}

#[test]
fn run_resolves_project_by_flag_or_repo_cwd() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);

    let repo_alpha = home.join("Projects/alpha");
    let nested_alpha = repo_alpha.join("src/nested");
    fs::create_dir_all(&nested_alpha).unwrap();
    fs::create_dir_all(repo_alpha.join(".git")).unwrap();

    let repo_beta = home.join("Projects/beta");
    fs::create_dir_all(repo_beta.join(".git")).unwrap();

    let repo_unregistered = home.join("Projects/gamma");
    fs::create_dir_all(repo_unregistered.join(".git")).unwrap();

    let not_a_repo = dir.path().join("outside-git");
    fs::create_dir_all(&not_a_repo).unwrap();

    let alpha_id = register_personal_project(&paths, &home, "alpha", "~/Projects/alpha");
    let beta_id = register_personal_project(&paths, &home, "beta", "~/Projects/beta");
    let loaded = load_profile(Profile::Personal, &paths).unwrap();

    // Explicit --project flag takes precedence over cwd git root.
    let (cfg_flag, root_flag) =
        resolve_project_with_home(Some(&beta_id), &nested_alpha, Some(&home), &loaded, &paths)
            .unwrap();
    assert_eq!(cfg_flag.id, beta_id);
    assert_eq!(root_flag, repo_beta.canonicalize().unwrap());

    // Without --project, resolves by matching the nearest git root of cwd.
    let (cfg_cwd, root_cwd) =
        resolve_project_with_home(None, &nested_alpha, Some(&home), &loaded, &paths).unwrap();
    assert_eq!(cfg_cwd.id, alpha_id);
    assert_eq!(root_cwd, repo_alpha.canonicalize().unwrap());

    // Non-git cwd without --project -> CONFIG_INVALID.
    let err_no_git =
        resolve_project_with_home(None, &not_a_repo, Some(&home), &loaded, &paths).unwrap_err();
    assert_eq!(err_no_git.code, ErrorCode::ConfigInvalid);

    // Git repo not registered in profile -> CONFIG_INVALID.
    let err_unreg =
        resolve_project_with_home(None, &repo_unregistered, Some(&home), &loaded, &paths)
            .unwrap_err();
    assert_eq!(err_unreg.code, ErrorCode::ConfigInvalid);

    // Unknown explicit --project -> CONFIG_INVALID.
    let unknown = ProjectId::new("missing-proj").unwrap();
    let err_unknown =
        resolve_project_with_home(Some(&unknown), &repo_alpha, Some(&home), &loaded, &paths)
            .unwrap_err();
    assert_eq!(err_unknown.code, ErrorCode::ConfigInvalid);

    // Bare workflow name resolves inside profile workflow_dirs.
    let resolved_wf =
        resolve_workflow_spec("hello-e2e", &loaded, &paths, &repo_alpha, Some(&home)).unwrap();
    assert_eq!(
        resolved_wf.canonicalize().unwrap(),
        repo_root().join("workflows/personal/hello-e2e.yaml")
    );
}

#[tokio::test]
async fn run_parses_kv_inputs_rejects_duplicates() {
    let parsed = Cli::try_parse_from([
        "maestro",
        "--profile",
        "personal",
        "run",
        "hello-e2e",
        "--project",
        "scratch",
        "task=create hello.txt with a=b",
        "env=dev",
    ])
    .unwrap();
    assert_eq!(parsed.profile, Some(Profile::Personal));
    match parsed.command {
        Some(CliCommand::Run {
            workflow,
            project,
            ticket,
            repos,
            request_file,
            inputs,
        }) => {
            assert_eq!(workflow, "hello-e2e");
            assert_eq!(project.as_ref().map(ProjectId::as_str), Some("scratch"));
            assert!(ticket.is_none());
            assert!(repos.is_none());
            assert!(request_file.is_none());
            assert_eq!(inputs, vec!["task=create hello.txt with a=b", "env=dev"]);
        }
        other => panic!("expected Run subcommand, got {other:?}"),
    }

    let valid_kv = ["task=hola maestro".to_owned(), "expr=a=b=c".to_owned()];
    let ok_inputs = RunInputs::parse_kv(&valid_kv).unwrap();
    assert_eq!(ok_inputs.get("task"), Some("hola maestro"));
    assert_eq!(ok_inputs.get("expr"), Some("a=b=c"));

    let err_no_eq = RunInputs::parse_kv(&["missing-equals".to_owned()]).unwrap_err();
    assert_eq!(err_no_eq.code, ErrorCode::WorkflowInvalid);

    let err_empty_key = RunInputs::parse_kv(&["=value".to_owned()]).unwrap_err();
    assert_eq!(err_empty_key.code, ErrorCode::WorkflowInvalid);

    let err_dup = RunInputs::parse_kv(&["task=one".to_owned(), "task=two".to_owned()]).unwrap_err();
    assert_eq!(err_dup.code, ErrorCode::WorkflowInvalid);

    // execute_run_with returns exit code 2 on duplicate or malformed inputs and spawns nothing.
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let loaded = load_profile(Profile::Personal, &paths).unwrap();
    let backend_builds = Arc::new(AtomicUsize::new(0));

    let dup_inputs = vec!["task=first".to_owned(), "task=second".to_owned()];
    let builds_ref = Arc::clone(&backend_builds);
    let dup_out = execute_run_with(
        RunOptions {
            workflow: "hello-e2e",
            project: None,
            ticket: None,
            repos: None,
            inputs: &dup_inputs,
            cwd: dir.path(),
            home: Some(&home),
            install_signals: false,
            exit_on_second_signal: false,
        },
        &loaded,
        &paths,
        CancellationToken::new(),
        move |_job, _art| {
            builds_ref.fetch_add(1, Ordering::SeqCst);
            JobBackends {
                agent_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
                shell_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
                transport: Arc::new(RecordingTransport::new()),
                active_groups: ActiveGroups::new(),
            }
        },
    )
    .await
    .unwrap();
    assert_eq!(dup_out.exit_code, 2);
    assert!(dup_out.job_id.is_none());
    assert!(dup_out.report.is_none());
    assert!(dup_out.stderr.contains("duplicate"));
    assert_eq!(backend_builds.load(Ordering::SeqCst), 0);

    let bad_inputs = vec!["no_equals_here".to_owned()];
    let builds_ref2 = Arc::clone(&backend_builds);
    let bad_out = execute_run_with(
        RunOptions {
            workflow: "hello-e2e",
            project: None,
            ticket: None,
            repos: None,
            inputs: &bad_inputs,
            cwd: dir.path(),
            home: Some(&home),
            install_signals: false,
            exit_on_second_signal: false,
        },
        &loaded,
        &paths,
        CancellationToken::new(),
        move |_job, _art| {
            builds_ref2.fetch_add(1, Ordering::SeqCst);
            JobBackends {
                agent_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
                shell_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
                transport: Arc::new(RecordingTransport::new()),
                active_groups: ActiveGroups::new(),
            }
        },
    )
    .await
    .unwrap();
    assert_eq!(bad_out.exit_code, 2);
    assert!(bad_out.job_id.is_none());
    assert_eq!(backend_builds.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn run_invalid_workflow_exits_2_spawns_nothing() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let work_paths = isolated_paths(dir.path(), Profile::Work);
    let work_loaded = load_profile(Profile::Work, &work_paths).unwrap();
    let backend_builds = Arc::new(AtomicUsize::new(0));

    let builds_ref = Arc::clone(&backend_builds);
    let invalid_out = execute_run_with(
        RunOptions {
            workflow: "crates/maestro-engine/tests/fixtures/invalid/many.yaml",
            project: None,
            ticket: None,
            repos: None,
            inputs: &[],
            cwd: &repo_root(),
            home: Some(&home),
            install_signals: false,
            exit_on_second_signal: false,
        },
        &work_loaded,
        &work_paths,
        CancellationToken::new(),
        move |_job, _art| {
            builds_ref.fetch_add(1, Ordering::SeqCst);
            JobBackends {
                agent_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
                shell_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
                transport: Arc::new(RecordingTransport::new()),
                active_groups: ActiveGroups::new(),
            }
        },
    )
    .await
    .unwrap();

    assert_eq!(invalid_out.exit_code, 2);
    assert!(invalid_out.job_id.is_none());
    assert!(invalid_out.report.is_none());
    assert!(invalid_out.stderr.contains("/acceptance/0"));
    assert!(invalid_out.stderr.contains("/steps/0/run"));
    assert_eq!(backend_builds.load(Ordering::SeqCst), 0);

    // Preflight rejection (missing required input) also exits 2 and spawns nothing.
    let personal_paths = isolated_paths(dir.path(), Profile::Personal);
    let personal_loaded = load_profile(Profile::Personal, &personal_paths).unwrap();
    fs::create_dir_all(personal_paths.workflows_dir()).unwrap();
    let req_wf = personal_paths.workflows_dir().join("needs-input.yaml");
    fs::write(
        &req_wf,
        concat!(
            "name: needs-input\n",
            "profile: personal\n",
            "inputs:\n",
            "  ticket: { type: string, required: true }\n",
            "acceptance:\n",
            "  - \"¿Termina ok?\"\n",
            "steps:\n",
            "  - id: check\n",
            "    run: git status\n",
        ),
    )
    .unwrap();

    let builds_ref2 = Arc::clone(&backend_builds);
    let pf_out = execute_run_with(
        RunOptions {
            workflow: "needs-input",
            project: None,
            ticket: None,
            repos: None,
            inputs: &[],
            cwd: dir.path(),
            home: Some(&home),
            install_signals: false,
            exit_on_second_signal: false,
        },
        &personal_loaded,
        &personal_paths,
        CancellationToken::new(),
        move |_job, _art| {
            builds_ref2.fetch_add(1, Ordering::SeqCst);
            JobBackends {
                agent_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
                shell_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
                transport: Arc::new(RecordingTransport::new()),
                active_groups: ActiveGroups::new(),
            }
        },
    )
    .await
    .unwrap();

    assert_eq!(pf_out.exit_code, 2);
    assert!(pf_out.job_id.is_none());
    assert!(pf_out.stderr.contains("WORKFLOW_INVALID"));
    assert_eq!(backend_builds.load(Ordering::SeqCst), 0);

    // CLI binary invocation exits with status 2 on invalid workflow without creating DB.
    let bin_out = Command::new(env!("CARGO_BIN_EXE_maestro"))
        .current_dir(repo_root())
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", dir.path().join("bin-cfg"))
        .env("XDG_STATE_HOME", dir.path().join("bin-state"))
        .env("MAESTRO_HOME", repo_root())
        .args([
            "--profile",
            "work",
            "run",
            "crates/maestro-engine/tests/fixtures/invalid/many.yaml",
        ])
        .output()
        .expect("maestro run should execute");
    assert_eq!(bin_out.status.code(), Some(2));
    assert!(!dir
        .path()
        .join("bin-state/maestro/work/maestro.sqlite")
        .exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_hello_e2e_scripted_reaches_done() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let repo_dir = home.join("Projects/scratch");
    init_git_repo(&repo_dir);

    let project_id = register_personal_project(&paths, &home, "scratch", "~/Projects/scratch");
    let loaded = load_profile(Profile::Personal, &paths).unwrap();

    let hello_target = repo_dir.join("hello.txt");
    let on_agy_spawn = {
        let target = hello_target.clone();
        Arc::new(move |_spec: &maestro_adapters::CommandSpec| {
            fs::write(&target, "hola maestro\n").expect("scripted agy should write hello.txt");
        })
    };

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
                    on_spawn: Some(on_agy_spawn),
                },
            ],
        )
        .unwrap(),
    );
    let transport = Arc::new(RecordingTransport::new());

    // Approve from a concurrent task using the same SQLite DB path.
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
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("timed out waiting for approve-implement pending approval");
    });

    let scripted_for_run = Arc::clone(&scripted);
    let transport_for_run = Arc::clone(&transport);
    let outcome = tokio::time::timeout(
        Duration::from_secs(15),
        execute_run_with(
            RunOptions {
                workflow: "hello-e2e",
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
    .expect("hello-e2e run should complete within timeout")
    .unwrap();

    let approved_id = approver.await.expect("approver task should succeed");
    assert!(approved_id.contains(".approve-implement."));

    assert_eq!(outcome.exit_code, 0, "stderr: {}", outcome.stderr);
    let report = outcome.report.as_ref().expect("job report expected");
    assert_eq!(report.status, JobStatus::Done);
    assert!(report.failed_step.is_none());
    assert!(report.code.is_none());
    assert!(report.usage.total > 0);

    let job_id = outcome.job_id.as_ref().expect("job id expected");
    assert_eq!(fs::read_to_string(&hello_target).unwrap(), "hola maestro\n");
    assert!(repo_dir.join(".maestro/.gitignore").is_file());
    assert!(!repo_dir.join(".gitignore").exists());

    let job_art = repo_dir.join(".maestro").join(job_id.as_str());
    assert!(job_art.join("status.txt").is_file());
    assert!(job_art.join("summary.md").is_file());
    assert!(job_art.join("handoff.md").is_file());
    assert!(job_art.join("checkpoints/summarize-1.json").is_file());
    assert!(job_art.join("checkpoints/implement-1.json").is_file());

    let spawned = scripted.spawned();
    assert_eq!(spawned.len(), 2);
    assert_eq!(spawned[0].program, "claude");
    assert_eq!(spawned[1].program, "agy");

    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    let job_row = store.job(job_id).unwrap().expect("job row in store");
    assert_eq!(job_row.status, JobStatus::Done);
    let step_rows = store.step_rows(job_id).unwrap();
    assert_eq!(step_rows.len(), 5);
    assert!(step_rows.iter().all(|s| s.status == JobStatus::Done));
    assert!(store
        .pending_approvals(Some(&project_id))
        .unwrap()
        .is_empty());

    let reqs = transport.requests();
    assert!(
        reqs.iter().any(|r| r.body.contains("aprobación pendiente")),
        "expected WaitingApproval notification, got: {reqs:?}"
    );
    assert!(
        reqs.iter().any(|r| r.body.contains("terminado")),
        "expected JobDone notification, got: {reqs:?}"
    );

    let jobs_out = run_jobs(&store, Some(&project_id), 20).unwrap();
    assert!(jobs_out.stdout.contains(job_id.as_str()));
    assert!(jobs_out.stdout.contains("done"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_exit_codes_blocked_3_cancelled_4() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let repo_dir = home.join("Projects/scratch");
    fs::create_dir_all(repo_dir.join(".git")).unwrap();

    let project_id = register_personal_project(&paths, &home, "scratch", "~/Projects/scratch");
    let loaded = load_profile(Profile::Personal, &paths).unwrap();

    fs::create_dir_all(paths.workflows_dir()).unwrap();
    fs::write(
        paths.workflows_dir().join("badmodel.yaml"),
        concat!(
            "name: badmodel-test\n",
            "profile: personal\n",
            "acceptance:\n",
            "  - \"¿Termina ok?\"\n",
            "steps:\n",
            "  - id: implement\n",
            "    role: implement\n",
            "    out: handoff.md\n",
        ),
    )
    .unwrap();

    // 1. Blocked job (agy/badmodel -> ADAPTER_UNSUPPORTED) returns exit code 3.
    let blocked_exec = Arc::new(
        ScriptedExecutor::new(
            &fixtures_root(),
            vec![ScriptedCall {
                program: "agy".to_owned(),
                fixture_id: "agy/badmodel".to_owned(),
                exit_code: None,
                on_spawn: None,
            }],
        )
        .unwrap(),
    );
    let blocked_transport = Arc::new(RecordingTransport::new());
    let blocked_transport_ref = Arc::clone(&blocked_transport);

    let blocked_out = execute_run_with(
        RunOptions {
            workflow: "badmodel",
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
        move |_job_id, _art| JobBackends {
            agent_executor: blocked_exec,
            shell_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
            transport: blocked_transport_ref,
            active_groups: ActiveGroups::new(),
        },
    )
    .await
    .unwrap();

    assert_eq!(blocked_out.exit_code, 3, "stderr: {}", blocked_out.stderr);
    let blocked_report = blocked_out.report.as_ref().expect("blocked report");
    assert_eq!(blocked_report.status, JobStatus::Blocked);
    assert_eq!(blocked_report.code, Some(ErrorCode::AdapterUnsupported));
    assert!(
        blocked_transport
            .requests()
            .iter()
            .any(|r| r.body.contains("bloqueado")),
        "expected JobBlocked ntfy"
    );

    // 2. Cancelled job returns exit code 4.
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    let cancel_exec = Arc::new(
        ScriptedExecutor::new(
            &fixtures_root(),
            vec![ScriptedCall {
                program: "agy".to_owned(),
                fixture_id: "agy/neon-xhigh-ok".to_owned(),
                exit_code: None,
                on_spawn: Some(Arc::new(move |_spec| {
                    trigger.cancel();
                })),
            }],
        )
        .unwrap()
        .with_line_delay(Duration::from_secs(5)),
    );
    let cancel_transport = Arc::new(RecordingTransport::new());

    let cancel_out = execute_run_with(
        RunOptions {
            workflow: "badmodel",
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
        cancel,
        move |_job_id, _art| JobBackends {
            agent_executor: cancel_exec,
            shell_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
            transport: cancel_transport,
            active_groups: ActiveGroups::new(),
        },
    )
    .await
    .unwrap();

    assert_eq!(cancel_out.exit_code, 4, "stderr: {}", cancel_out.stderr);
    let cancel_report = cancel_out.report.as_ref().expect("cancelled report");
    assert_eq!(cancel_report.status, JobStatus::Cancelled);
    assert_eq!(cancel_report.code, Some(ErrorCode::Cancelled));
}

#[tokio::test]
async fn run_unknown_project_exits_2() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let not_a_repo = dir.path().join("outside-git");
    fs::create_dir_all(&not_a_repo).unwrap();

    let paths = isolated_paths(dir.path(), Profile::Personal);
    let loaded = load_profile(Profile::Personal, &paths).unwrap();
    let backend_builds = Arc::new(AtomicUsize::new(0));

    // 1. Unknown --project flag exits with 2 and spawns nothing.
    let missing_project = ProjectId::new("missing-project").unwrap();
    let builds_ref = Arc::clone(&backend_builds);
    let unknown_out = execute_run_with(
        RunOptions {
            workflow: "hello-e2e",
            project: Some(&missing_project),
            ticket: None,
            repos: None,
            inputs: &[],
            cwd: &not_a_repo,
            home: Some(&home),
            install_signals: false,
            exit_on_second_signal: false,
        },
        &loaded,
        &paths,
        CancellationToken::new(),
        move |_job, _art| {
            builds_ref.fetch_add(1, Ordering::SeqCst);
            JobBackends {
                agent_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
                shell_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
                transport: Arc::new(RecordingTransport::new()),
                active_groups: ActiveGroups::new(),
            }
        },
    )
    .await
    .unwrap();
    assert_eq!(unknown_out.exit_code, 2);
    assert!(unknown_out.job_id.is_none());
    assert!(unknown_out.report.is_none());
    assert!(unknown_out.stderr.contains("missing-project"));
    assert_eq!(backend_builds.load(Ordering::SeqCst), 0);
    assert!(!paths.sqlite_db().exists());

    // 2. Running outside a git repository without --project also exits with 2.
    let builds_ref2 = Arc::clone(&backend_builds);
    let outside_out = execute_run_with(
        RunOptions {
            workflow: "hello-e2e",
            project: None,
            ticket: None,
            repos: None,
            inputs: &[],
            cwd: &not_a_repo,
            home: Some(&home),
            install_signals: false,
            exit_on_second_signal: false,
        },
        &loaded,
        &paths,
        CancellationToken::new(),
        move |_job, _art| {
            builds_ref2.fetch_add(1, Ordering::SeqCst);
            JobBackends {
                agent_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
                shell_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
                transport: Arc::new(RecordingTransport::new()),
                active_groups: ActiveGroups::new(),
            }
        },
    )
    .await
    .unwrap();
    assert_eq!(outside_out.exit_code, 2);
    assert!(outside_out.job_id.is_none());
    assert_eq!(backend_builds.load(Ordering::SeqCst), 0);
    assert!(!paths.sqlite_db().exists());

    // 3. CLI binary invocation exits with status 2 for unknown --project.
    let bin_out = Command::new(env!("CARGO_BIN_EXE_maestro"))
        .current_dir(&not_a_repo)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", dir.path().join("bin-cfg"))
        .env("XDG_STATE_HOME", dir.path().join("bin-state"))
        .env("MAESTRO_HOME", repo_root())
        .args([
            "--profile",
            "personal",
            "run",
            "hello-e2e",
            "--project",
            "missing-project",
        ])
        .output()
        .expect("maestro run should execute");
    assert_eq!(bin_out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bin_out.stderr).contains("missing-project"));
    assert!(!dir
        .path()
        .join("bin-state/maestro/personal/maestro.sqlite")
        .exists());
}
