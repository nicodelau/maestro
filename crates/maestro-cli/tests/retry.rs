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
#[path = "../src/retry_cmd.rs"]
mod retry_cmd;

#[allow(dead_code)]
#[path = "../src/approve_cmd.rs"]
mod approve_cmd;

#[allow(dead_code)]
#[path = "../src/jobs_cmd.rs"]
mod jobs_cmd;

use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use maestro_core::{
    now_ms, ErrorCode, Event, EventEnvelope, EventSink, JobId, JobStatus, Outcome, Profile,
    ProjectId, StepId,
};
use maestro_notify::RecordingTransport;
use maestro_store::Store;
use maestro_supervisor::{FakeExecutor, ScriptedCall, ScriptedExecutor};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

use crate::approve_cmd::run_approval_decision;
use crate::args::{Cli, Command as CliCommand};
use crate::config_loader::load_profile;
use crate::jobs_cmd::run_jobs;
use crate::paths::{lookup_job_ref, write_job_ref, ConfigPaths, REQUEST_GONE_MSG};
use crate::project_cmd::create_project;
use crate::retry_cmd::{execute_retry_with, RetryOptions};
use crate::run_cmd::{execute_run_with_request_file, RunOptions};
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

fn write_private_request_file(paths: &ConfigPaths, name: &str, body: &str) -> PathBuf {
    let req_dir = paths.requests_dir();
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
    assert!(init.status.success());

    fs::write(dir.join("README.md"), "# retry-test\n").unwrap();
    let add = Command::new("git")
        .current_dir(dir)
        .args(["add", "README.md"])
        .output()
        .expect("git add should run");
    assert!(add.status.success());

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
    assert!(commit.status.success());
}

fn spawn_decision_watcher(
    db_path: PathBuf,
    project_id: ProjectId,
    approved: bool,
) -> tokio::task::JoinHandle<String> {
    tokio::spawn(async move {
        for _ in 0..200 {
            if db_path.exists() {
                if let Ok(store) = Store::open(&db_path, Profile::Personal) {
                    if let Ok(pending) = store.pending_approvals(Some(&project_id)) {
                        if let Some(apr) = pending.first() {
                            let res = run_approval_decision(&store, &apr.id, approved);
                            assert_eq!(res.exit_code, 0, "approval stderr: {}", res.stderr);
                            return apr.id.clone();
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("timed out waiting for pending approval");
    })
}

#[test]
fn jobs_cmd_shows_block_reason_for_blocked_jobs_only() {
    let dir = tempdir().unwrap();
    let paths = isolated_paths(dir.path(), Profile::Work);
    let store = Store::open(&paths.sqlite_db(), Profile::Work).unwrap();
    let project = ProjectId::new("app-link").unwrap();
    let step = StepId::new("plan").unwrap();
    let ts = now_ms();

    let job_turns = JobId::new("j20261127-121014-e25d").unwrap();
    let job_policy = JobId::new("j20261127-121015-a1b2").unwrap();
    let job_done = JobId::new("j20261127-121016-c3d4").unwrap();
    let job_stale = JobId::new("j20261127-121017-e5f6").unwrap();

    for (job, status, finish_ev) in [
        (
            &job_turns,
            JobStatus::Blocked,
            Some(Event::StepFinished {
                outcome: Outcome::Failure(ErrorCode::BudgetExceeded),
                exit_code: Some(1),
                detail: Some("step exceeded turns budget: 11 > 10".to_owned()),
            }),
        ),
        (
            &job_policy,
            JobStatus::Blocked,
            Some(Event::StepFinished {
                outcome: Outcome::Failure(ErrorCode::PolicyDenied),
                exit_code: Some(1),
                detail: Some("SECRET_AGENT_FREE_TEXT_NEVER_SHOWN".to_owned()),
            }),
        ),
        (
            &job_done,
            JobStatus::Done,
            Some(Event::StepFinished {
                outcome: Outcome::Success,
                exit_code: Some(0),
                detail: None,
            }),
        ),
        (&job_stale, JobStatus::Blocked, None),
    ] {
        store.create_job(&project, job, "ask").unwrap();
        store
            .append(EventEnvelope {
                seq: None,
                ts_ms: ts,
                profile: Profile::Work,
                project: project.clone(),
                job: Some(job.clone()),
                step: None,
                event: Event::JobStatusChanged {
                    from: JobStatus::Queued,
                    to: JobStatus::Running,
                },
            })
            .unwrap();
        if let Some(ev) = finish_ev {
            store
                .append(EventEnvelope {
                    seq: None,
                    ts_ms: ts + 10,
                    profile: Profile::Work,
                    project: project.clone(),
                    job: Some(job.clone()),
                    step: Some(step.clone()),
                    event: ev,
                })
                .unwrap();
        }
        store
            .append(EventEnvelope {
                seq: None,
                ts_ms: ts + 20,
                profile: Profile::Work,
                project: project.clone(),
                job: Some(job.clone()),
                step: None,
                event: Event::JobStatusChanged {
                    from: JobStatus::Running,
                    to: status,
                },
            })
            .unwrap();
    }

    let out = run_jobs(&store, Some(&project), 20).unwrap();
    let turns_line = out
        .stdout
        .lines()
        .find(|l| l.contains(job_turns.as_str()))
        .expect("turns blocked job line");
    assert!(
        turns_line.contains("blocked")
            && turns_line.contains("presupuesto excedido (turnos 11 > 10)"),
        "expected Spanish turns block reason, got: {turns_line}"
    );

    let policy_line = out
        .stdout
        .lines()
        .find(|l| l.contains(job_policy.as_str()))
        .expect("policy blocked job line");
    assert!(
        policy_line.contains("permiso denegado"),
        "expected Spanish policy block reason, got: {policy_line}"
    );
    assert!(
        !policy_line.contains("SECRET_AGENT_FREE_TEXT_NEVER_SHOWN"),
        "jobs output must never leak free agent text: {policy_line}"
    );
    for env in store.events_for_project(&project, 0, 100).unwrap() {
        let json = serde_json::to_string(&env).unwrap();
        assert!(
            !json.contains("SECRET_AGENT_FREE_TEXT_NEVER_SHOWN"),
            "store must strip free agent text from StepFinished.detail: {json}"
        );
    }

    let done_line = out
        .stdout
        .lines()
        .find(|l| l.contains(job_done.as_str()))
        .expect("done job line");
    assert!(done_line.contains("done"));
    assert!(!done_line.contains("presupuesto") && !done_line.contains("permiso"));

    let stale_line = out
        .stdout
        .lines()
        .find(|l| l.contains(job_stale.as_str()))
        .expect("stale blocked job line");
    assert!(stale_line.contains("blocked"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retry_happy_path_relaunches_blocked_job_and_deletes_request_on_done() {
    let parsed = Cli::try_parse_from([
        "maestro",
        "--profile",
        "work",
        "retry",
        "j20261127-121014-e25d",
    ])
    .unwrap();
    assert_eq!(parsed.profile, Some(Profile::Work));
    match parsed.command {
        Some(CliCommand::Retry { job_id }) => {
            assert_eq!(job_id.as_str(), "j20261127-121014-e25d");
        }
        other => panic!("expected Retry subcommand, got {other:?}"),
    }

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
        None,
    )
    .unwrap();

    let secret_req = "RETRY_SECRET_PEDIDO_0003B_4242";
    let req_file = write_private_request_file(&paths, "retry-happy.md", &format!("{secret_req}\n"));

    // 1. Initial run blocks at approve-plan (rejected) -> keeps 0600 request file & private `.ref`.
    let scripted_first = Arc::new(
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
    let rejecter = spawn_decision_watcher(paths.sqlite_db(), project_id.clone(), false);

    let first_out = tokio::time::timeout(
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
            move |_job, _art| JobBackends {
                agent_executor: scripted_first,
                shell_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
                transport: Arc::new(RecordingTransport::new()),
                active_groups: ActiveGroups::new(),
            },
        ),
    )
    .await
    .expect("first ask run should finish")
    .unwrap();

    rejecter.await.unwrap();
    assert_eq!(first_out.exit_code, 3, "stderr: {}", first_out.stderr);
    let job1 = first_out.job_id.as_ref().expect("blocked job1 id");
    assert!(req_file.is_file(), "blocked job must keep request file");
    assert_eq!(
        fs::metadata(&req_file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let ref1 = paths.request_ref_file(job1);
    assert!(ref1.is_file(), "blocked job must keep private .ref");
    assert_eq!(
        fs::metadata(&ref1).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // 2. Retry `job1` and block again -> `job1` is immediately cancelled and its `.ref` removed,
    //    so `job1` cannot be retried twice, while `job2` keeps the request file & its own `.ref`.
    let scripted_second = Arc::new(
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
    let rejecter2 = spawn_decision_watcher(paths.sqlite_db(), project_id.clone(), false);
    let second_out = tokio::time::timeout(
        Duration::from_secs(15),
        execute_retry_with(
            RetryOptions {
                job_id: job1,
                cwd: &repo_dir,
                home: Some(&home),
                install_signals: false,
                exit_on_second_signal: false,
            },
            &loaded,
            &paths,
            CancellationToken::new(),
            move |_job, _art| JobBackends {
                agent_executor: scripted_second,
                shell_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
                transport: Arc::new(RecordingTransport::new()),
                active_groups: ActiveGroups::new(),
            },
        ),
    )
    .await
    .expect("second retry run should finish")
    .unwrap();
    rejecter2.await.unwrap();
    assert_eq!(second_out.exit_code, 3, "stderr: {}", second_out.stderr);
    let job2 = second_out.job_id.as_ref().expect("blocked job2 id");
    assert_ne!(job2, job1, "retry must allocate a new job id");
    assert!(
        !ref1.exists(),
        "source job1 .ref must be removed on retry creation"
    );
    let ref2 = paths.request_ref_file(job2);
    assert!(ref2.is_file(), "re-blocked job2 must keep its own .ref");
    assert!(
        req_file.is_file(),
        "re-blocked job2 must preserve request file"
    );

    {
        let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
        assert_eq!(
            store.job(job1).unwrap().unwrap().status,
            JobStatus::Cancelled,
            "original blocked job must transition blocked->cancelled on retry"
        );
        let evs = store.events_for_project(&project_id, 0, 1000).unwrap();
        assert!(
            evs.iter().any(|e| {
                e.job.as_ref() == Some(job1)
                    && matches!(
                        e.event,
                        Event::JobStatusChanged {
                            from: JobStatus::Blocked,
                            to: JobStatus::Cancelled,
                        }
                    )
            }),
            "expected blocked->cancelled event for job1"
        );
    }

    // Attempting a second retry of `job1` exits 2 (now cancelled) and spawns nothing.
    let dup_builds = Arc::new(AtomicUsize::new(0));
    let dup_builds_run = Arc::clone(&dup_builds);
    let dup_out = execute_retry_with(
        RetryOptions {
            job_id: job1,
            cwd: &repo_dir,
            home: Some(&home),
            install_signals: false,
            exit_on_second_signal: false,
        },
        &loaded,
        &paths,
        CancellationToken::new(),
        move |_job, _art| {
            dup_builds_run.fetch_add(1, Ordering::SeqCst);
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
    assert!(
        dup_out.stderr.contains("cancelled"),
        "stderr: {}",
        dup_out.stderr
    );
    assert_eq!(dup_builds.load(Ordering::SeqCst), 0);

    // 3. Retry `job2` -> launches a NEW job (`job3`) that succeeds and deletes request + refs.
    let scripted_retry = Arc::new(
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
    let approver = spawn_decision_watcher(paths.sqlite_db(), project_id.clone(), true);

    let scripted_retry_run = Arc::clone(&scripted_retry);
    let retry_out = tokio::time::timeout(
        Duration::from_secs(15),
        execute_retry_with(
            RetryOptions {
                job_id: job2,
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
                    agent_executor: scripted_retry_run,
                    shell_executor,
                    transport: Arc::new(RecordingTransport::new()),
                    active_groups,
                }
            },
        ),
    )
    .await
    .expect("retry run should finish")
    .unwrap();

    approver.await.unwrap();
    assert_eq!(retry_out.exit_code, 0, "stderr: {}", retry_out.stderr);
    assert_eq!(
        retry_out.report.as_ref().map(|r| r.status),
        Some(JobStatus::Done)
    );
    let job3 = retry_out.job_id.as_ref().expect("retried job3 id");
    assert_ne!(job3, job2, "retry must allocate a new job id");
    assert_ne!(job3, job1);

    // First claude step in the retried job received the original request text via stdin (not argv).
    let spawned = scripted_retry.spawned();
    assert_eq!(spawned.len(), 3);
    assert!(
        spawned[0]
            .stdin
            .as_deref()
            .is_some_and(|s| s.contains(secret_req)),
        "retried plan step must receive original request"
    );
    assert!(
        !spawned[0].args.iter().any(|a| a.contains(secret_req)),
        "retried claude argv must never contain request text"
    );

    // After Done, the request file and all private `.ref` files are removed.
    assert!(
        !req_file.exists(),
        "request file must be deleted once retried job reaches Done"
    );
    assert!(!ref1.exists(), "source job1 .ref must stay deleted");
    assert!(!ref2.exists(), "source job2 .ref must be deleted on retry");
    assert!(
        !paths.request_ref_file(job3).exists(),
        "retried job3 .ref must be cleaned on Done"
    );

    // Event log never leaks the request text or `.ref` path.
    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    assert_eq!(
        store.job(job2).unwrap().unwrap().status,
        JobStatus::Cancelled
    );
    let events = store.events_for_project(&project_id, 0, 1000).unwrap();
    for env in &events {
        let json = serde_json::to_string(env).unwrap();
        assert!(!json.contains(secret_req), "events leaked request: {json}");
        assert!(!json.contains(".ref"), "events leaked ref file: {json}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retry_not_blocked_or_request_gone_or_live_ask_exits_2() {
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
        None,
    )
    .unwrap();

    let builds = Arc::new(AtomicUsize::new(0));
    let missing_job = JobId::new("j20261127-100000-0000").unwrap();

    // 1. Missing DB / unknown job -> exit 2, spawns nothing.
    let b1 = Arc::clone(&builds);
    let out_no_db = execute_retry_with(
        RetryOptions {
            job_id: &missing_job,
            cwd: &repo_dir,
            home: Some(&home),
            install_signals: false,
            exit_on_second_signal: false,
        },
        &loaded,
        &paths,
        CancellationToken::new(),
        move |_j, _a| {
            b1.fetch_add(1, Ordering::SeqCst);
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
    assert_eq!(out_no_db.exit_code, 2);
    assert!(!paths.sqlite_db().exists());

    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    let ts = now_ms();

    // Create Done, Running, and Cancelled jobs -> all must exit 2.
    let done_job = JobId::new("j20261127-100001-done").unwrap();
    let running_job = JobId::new("j20261127-100002-run0").unwrap();
    let cancelled_job = JobId::new("j20261127-100003-canc").unwrap();
    let blocked_no_ref = JobId::new("j20261127-100004-nore").unwrap();
    let blocked_with_ref = JobId::new("j20261127-100005-wref").unwrap();

    for (job, target) in [
        (&done_job, JobStatus::Done),
        (&running_job, JobStatus::Running),
        (&cancelled_job, JobStatus::Cancelled),
        (&blocked_no_ref, JobStatus::Blocked),
        (&blocked_with_ref, JobStatus::Blocked),
    ] {
        store.create_job(&project_id, job, "ask").unwrap();
        store
            .append(EventEnvelope {
                seq: None,
                ts_ms: ts,
                profile: Profile::Personal,
                project: project_id.clone(),
                job: Some(job.clone()),
                step: None,
                event: Event::JobStatusChanged {
                    from: JobStatus::Queued,
                    to: JobStatus::Running,
                },
            })
            .unwrap();
        if target != JobStatus::Running {
            store
                .append(EventEnvelope {
                    seq: None,
                    ts_ms: ts + 10,
                    profile: Profile::Personal,
                    project: project_id.clone(),
                    job: Some(job.clone()),
                    step: None,
                    event: Event::JobStatusChanged {
                        from: JobStatus::Running,
                        to: target,
                    },
                })
                .unwrap();
        }
    }

    for non_blocked in [&missing_job, &done_job, &running_job, &cancelled_job] {
        let b = Arc::clone(&builds);
        let out = execute_retry_with(
            RetryOptions {
                job_id: non_blocked,
                cwd: &repo_dir,
                home: Some(&home),
                install_signals: false,
                exit_on_second_signal: false,
            },
            &loaded,
            &paths,
            CancellationToken::new(),
            move |_j, _a| {
                b.fetch_add(1, Ordering::SeqCst);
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
        assert_eq!(
            out.exit_code, 2,
            "expected exit 2 for non-blocked job {non_blocked}, stderr: {}",
            out.stderr
        );
    }

    // 2. While `running_job` (ask) is live, retrying `blocked_with_ref` enforces one-live-ask rule.
    let saved_req = write_private_request_file(&paths, "saved-req.md", "pedido guardado\n");
    write_job_ref(&paths, &blocked_with_ref, Some(&saved_req), &[]).unwrap();
    let b_live = Arc::clone(&builds);
    let out_live = execute_retry_with(
        RetryOptions {
            job_id: &blocked_with_ref,
            cwd: &repo_dir,
            home: Some(&home),
            install_signals: false,
            exit_on_second_signal: false,
        },
        &loaded,
        &paths,
        CancellationToken::new(),
        move |_j, _a| {
            b_live.fetch_add(1, Ordering::SeqCst);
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
    assert_eq!(out_live.exit_code, 2);
    assert!(out_live.stderr.contains("ya hay un pedido corriendo en"));
    assert!(
        saved_req.is_file(),
        "rejected retry must keep saved request"
    );

    // Mark `running_job` Done so one-live-ask no longer blocks subsequent checks.
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: ts + 20,
            profile: Profile::Personal,
            project: project_id.clone(),
            job: Some(running_job.clone()),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Running,
                to: JobStatus::Done,
            },
        })
        .unwrap();
    drop(store);

    // 3. Request-file guard stays active: chmod 0644 on saved request -> exit 2, spawns nothing.
    fs::set_permissions(&saved_req, fs::Permissions::from_mode(0o644)).unwrap();
    let b_mode = Arc::clone(&builds);
    let out_mode = execute_retry_with(
        RetryOptions {
            job_id: &blocked_with_ref,
            cwd: &repo_dir,
            home: Some(&home),
            install_signals: false,
            exit_on_second_signal: false,
        },
        &loaded,
        &paths,
        CancellationToken::new(),
        move |_j, _a| {
            b_mode.fetch_add(1, Ordering::SeqCst);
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
    assert_eq!(out_mode.exit_code, 2);
    assert!(saved_req.is_file());

    // 4. Request file deleted on disk -> exit 2 with exact Spanish message.
    fs::remove_file(&saved_req).unwrap();
    let b_del = Arc::clone(&builds);
    let out_del = execute_retry_with(
        RetryOptions {
            job_id: &blocked_with_ref,
            cwd: &repo_dir,
            home: Some(&home),
            install_signals: false,
            exit_on_second_signal: false,
        },
        &loaded,
        &paths,
        CancellationToken::new(),
        move |_j, _a| {
            b_del.fetch_add(1, Ordering::SeqCst);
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
    assert_eq!(out_del.exit_code, 2);
    assert!(
        out_del.stderr.contains(REQUEST_GONE_MSG),
        "expected REQUEST_GONE_MSG, got: {}",
        out_del.stderr
    );

    // 5. Blocked `ask` job with no `.ref` at all -> exit 2 with exact Spanish message (API + binary).
    let b_noref = Arc::clone(&builds);
    let out_noref = execute_retry_with(
        RetryOptions {
            job_id: &blocked_no_ref,
            cwd: &repo_dir,
            home: Some(&home),
            install_signals: false,
            exit_on_second_signal: false,
        },
        &loaded,
        &paths,
        CancellationToken::new(),
        move |_j, _a| {
            b_noref.fetch_add(1, Ordering::SeqCst);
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
    assert_eq!(out_noref.exit_code, 2);
    assert!(
        out_noref.stderr.contains(REQUEST_GONE_MSG),
        "expected REQUEST_GONE_MSG, got: {}",
        out_noref.stderr
    );
    assert_eq!(builds.load(Ordering::SeqCst), 0);

    let bin_missing = Command::new(env!("CARGO_BIN_EXE_maestro"))
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", dir.path().join("xdg-config"))
        .env("XDG_STATE_HOME", dir.path().join("xdg-state"))
        .env("MAESTRO_HOME", repo_root())
        .args(["--profile", "personal", "retry", blocked_no_ref.as_str()])
        .output()
        .expect("maestro retry binary should execute");
    assert_eq!(bin_missing.status.code(), Some(2));
    let bin_stderr = String::from_utf8_lossy(&bin_missing.stderr);
    assert!(
        bin_stderr.contains(REQUEST_GONE_MSG),
        "expected REQUEST_GONE_MSG from CLI binary, got: {bin_stderr}"
    );

    let bin_done = Command::new(env!("CARGO_BIN_EXE_maestro"))
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", dir.path().join("xdg-config"))
        .env("XDG_STATE_HOME", dir.path().join("xdg-state"))
        .env("MAESTRO_HOME", repo_root())
        .args(["--profile", "personal", "retry", done_job.as_str()])
        .output()
        .expect("maestro retry binary on done job should execute");
    assert_eq!(bin_done.status.code(), Some(2));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retry_preserves_non_request_inputs_and_rejects_missing_required_inputs() {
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
        None,
    )
    .unwrap();

    fs::create_dir_all(paths.workflows_dir()).unwrap();
    fs::write(
        paths.workflows_dir().join("ticket-replay.yaml"),
        concat!(
            "name: ticket-replay\n",
            "profile: personal\n",
            "inputs:\n",
            "  ticket: { type: string, required: true }\n",
            "defaults:\n",
            "  budget: { minutes: 5 }\n",
            "acceptance:\n",
            "  - \"¿Se reinyectó el ticket?\"\n",
            "steps:\n",
            "  - id: plan\n",
            "    role: spec\n",
            "    context: [ticket]\n",
            "    mcp: []\n",
            "    budget: { tokens: 100000, turns: 10, minutes: 5 }\n",
            "    out: plan.md\n",
            "  - id: approve-plan\n",
            "    approval: { show: plan.md, action: \"Aprobar plan\" }\n",
        ),
    )
    .unwrap();

    // 1. Initial run with `ticket=PROJ-52` blocks at approve-plan -> persists input in 0600 `.ref`.
    let scripted_first = Arc::new(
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
    let rejecter = spawn_decision_watcher(paths.sqlite_db(), project_id.clone(), false);
    let inputs = vec!["ticket=PROJ-52".to_owned()];
    let first_out = tokio::time::timeout(
        Duration::from_secs(15),
        execute_run_with_request_file(
            RunOptions {
                workflow: "ticket-replay",
                project: Some(&project_id),
                inputs: &inputs,
                cwd: &repo_dir,
                home: Some(&home),
                install_signals: false,
                exit_on_second_signal: false,
            },
            None,
            &loaded,
            &paths,
            CancellationToken::new(),
            move |_job, _art| JobBackends {
                agent_executor: scripted_first,
                shell_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
                transport: Arc::new(RecordingTransport::new()),
                active_groups: ActiveGroups::new(),
            },
        ),
    )
    .await
    .expect("ticket-replay initial run should finish")
    .unwrap();
    rejecter.await.unwrap();
    assert_eq!(first_out.exit_code, 3, "stderr: {}", first_out.stderr);
    let job1 = first_out.job_id.as_ref().expect("blocked ticket job1");
    let ref1 = paths.request_ref_file(job1);
    assert!(
        ref1.is_file(),
        "blocked job with non-request inputs must keep .ref"
    );
    assert_eq!(
        fs::metadata(&ref1).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // 2. Retry reinjects `ticket=PROJ-52`, reaches Done, cancels job1, and removes both `.ref`s.
    let scripted_retry = Arc::new(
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
    let approver = spawn_decision_watcher(paths.sqlite_db(), project_id.clone(), true);
    let scripted_retry_run = Arc::clone(&scripted_retry);
    let retry_out = tokio::time::timeout(
        Duration::from_secs(15),
        execute_retry_with(
            RetryOptions {
                job_id: job1,
                cwd: &repo_dir,
                home: Some(&home),
                install_signals: false,
                exit_on_second_signal: false,
            },
            &loaded,
            &paths,
            CancellationToken::new(),
            move |_job, _art| JobBackends {
                agent_executor: scripted_retry_run,
                shell_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
                transport: Arc::new(RecordingTransport::new()),
                active_groups: ActiveGroups::new(),
            },
        ),
    )
    .await
    .expect("ticket-replay retry should finish")
    .unwrap();
    approver.await.unwrap();
    assert_eq!(retry_out.exit_code, 0, "stderr: {}", retry_out.stderr);
    let job2 = retry_out.job_id.as_ref().expect("retried ticket job2");
    let spawned = scripted_retry.spawned();
    assert_eq!(spawned.len(), 1);
    assert!(
        spawned[0]
            .stdin
            .as_deref()
            .is_some_and(|s| s.contains("PROJ-52")),
        "retried step must receive original ticket input"
    );
    assert!(!ref1.exists());
    assert!(!paths.request_ref_file(job2).exists());

    // 3. Blocked workflow job without saved `.ref` -> retry rejects cleanly with exit 2 naming `ticket`.
    let legacy_job = JobId::new("j20261127-140000-leg1").unwrap();
    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    store
        .create_job(&project_id, &legacy_job, "ticket-replay")
        .unwrap();
    let ts = now_ms();
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: ts,
            profile: Profile::Personal,
            project: project_id.clone(),
            job: Some(legacy_job.clone()),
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
            ts_ms: ts + 10,
            profile: Profile::Personal,
            project: project_id.clone(),
            job: Some(legacy_job.clone()),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Running,
                to: JobStatus::Blocked,
            },
        })
        .unwrap();
    drop(store);

    let builds = Arc::new(AtomicUsize::new(0));
    let builds_run = Arc::clone(&builds);
    let missing_out = execute_retry_with(
        RetryOptions {
            job_id: &legacy_job,
            cwd: &repo_dir,
            home: Some(&home),
            install_signals: false,
            exit_on_second_signal: false,
        },
        &loaded,
        &paths,
        CancellationToken::new(),
        move |_job, _art| {
            builds_run.fetch_add(1, Ordering::SeqCst);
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
    assert_eq!(missing_out.exit_code, 2);
    assert!(
        missing_out
            .stderr
            .contains("faltan los inputs originales obligatorios")
            && missing_out.stderr.contains("ticket"),
        "expected clear missing-inputs error naming ticket, got: {}",
        missing_out.stderr
    );
    assert_eq!(builds.load(Ordering::SeqCst), 0);
}

#[test]
fn requests_dir_symlink_is_rejected_by_write_and_lookup_ref() {
    let dir = tempdir().unwrap();
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let external = dir.path().join("outside");
    fs::create_dir_all(&external).unwrap();
    fs::create_dir_all(&paths.state_root).unwrap();
    symlink(&external, paths.requests_dir()).unwrap();

    let job = JobId::new("j20261127-141000-syml").unwrap();
    let write_err = write_job_ref(&paths, &job, None, &["ticket=PROJ-52".to_owned()]).unwrap_err();
    assert_eq!(write_err.code, ErrorCode::PolicyDenied);

    let lookup_err = lookup_job_ref(&paths, &job).unwrap_err();
    assert_eq!(lookup_err.code, ErrorCode::PolicyDenied);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_startup_failure_rolls_back_queued_job_and_cleans_ref() {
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
        None,
    )
    .unwrap();

    // Corrupt `mcp.json` so `build_job_deps` fails deterministically after job creation.
    fs::create_dir_all(paths.mcp_json().parent().expect("mcp parent")).unwrap();
    fs::write(paths.mcp_json(), "{invalid json").unwrap();

    let req_file = write_private_request_file(&paths, "startup-fail.md", "pedido temporal\n");
    let err = execute_run_with_request_file(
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
        move |_job, _art| JobBackends {
            agent_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
            shell_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
            transport: Arc::new(RecordingTransport::new()),
            active_groups: ActiveGroups::new(),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::ConfigInvalid);

    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    assert!(
        !store.has_live_workflow(&project_id, "ask").unwrap(),
        "failed startup must not leave a live queued ask job"
    );
    let rows = store.jobs(Some(&project_id), 10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, JobStatus::Cancelled);
    assert!(
        !paths.request_ref_file(&rows[0].job).exists(),
        "failed startup must clean up private .ref"
    );
    assert!(
        !req_file.exists(),
        "normal run startup failure must still delete the request file"
    );
}
