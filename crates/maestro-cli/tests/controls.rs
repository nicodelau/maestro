#[allow(dead_code)]
#[path = "../src/paths.rs"]
mod paths;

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
#[path = "../src/cancel_cmd.rs"]
mod cancel_cmd;

#[allow(dead_code)]
#[path = "../src/jobs_cmd.rs"]
mod jobs_cmd;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use maestro_core::{
    approval_id, now_ms, Control, ControlOrigin, ControlQueue, ErrorCode, Event, EventEnvelope,
    EventSink, JobId, JobStatus, Profile, ProjectId, StepId,
};
use maestro_notify::RecordingTransport;
use maestro_store::Store;
use maestro_supervisor::FakeExecutor;
use nix::errno::Errno;
use nix::sys::signal::{kill, Signal};
use nix::unistd::Pid;
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

use crate::approve_cmd::run_approval_decision;
use crate::cancel_cmd::run_cancel;
use crate::config_loader::load_profile;
use crate::jobs_cmd::run_jobs;
use crate::paths::ConfigPaths;
use crate::project_cmd::{create_project, RepoInput};
use crate::run_cmd::{execute_run_with, RunOptions};
use crate::wiring::{
    build_shell_executor, recover_stale_jobs, ActiveGroups, JobBackends, STALE_AFTER_MS,
};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root should canonicalize")
}

fn supervisor_scripts_dir() -> PathBuf {
    repo_root().join("crates/maestro-supervisor/tests/scripts")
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

async fn assert_pid_dead(pid: i32) {
    for _ in 0..80 {
        if matches!(kill(Pid::from_raw(pid), None), Err(Errno::ESRCH)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        kill(Pid::from_raw(pid), None),
        Err(Errno::ESRCH),
        "expected pid {pid} to be dead"
    );
}

fn read_two_pids(pidfile: &Path) -> Option<(i32, i32)> {
    let raw = fs::read_to_string(pidfile).ok()?;
    let nums: Vec<i32> = raw
        .lines()
        .filter_map(|line| line.trim().parse::<i32>().ok())
        .collect();
    if nums.len() >= 2 {
        Some((nums[0], nums[1]))
    } else {
        None
    }
}

struct ChildCleanupGuard {
    child: Option<Child>,
}

impl Drop for ChildCleanupGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

struct PidsCleanupGuard {
    pids: Vec<i32>,
}

impl Drop for PidsCleanupGuard {
    fn drop(&mut self) {
        for &pid in &self.pids {
            let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
        }
    }
}

fn setup_waiting_approval(
    store: &Store,
    profile: Profile,
    project: &ProjectId,
    job: &JobId,
    step: &StepId,
    summary: &str,
) -> String {
    store
        .create_job_with_runner(project, job, "wf-test", 42)
        .unwrap();
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile,
            project: project.clone(),
            job: Some(job.clone()),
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
            profile,
            project: project.clone(),
            job: Some(job.clone()),
            step: Some(step.clone()),
            event: Event::StepStatusChanged {
                from: JobStatus::Queued,
                to: JobStatus::Running,
            },
        })
        .unwrap();
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile,
            project: project.clone(),
            job: Some(job.clone()),
            step: Some(step.clone()),
            event: Event::StepStatusChanged {
                from: JobStatus::Running,
                to: JobStatus::WaitingApproval,
            },
        })
        .unwrap();
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile,
            project: project.clone(),
            job: Some(job.clone()),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Running,
                to: JobStatus::WaitingApproval,
            },
        })
        .unwrap();
    let apr_id = approval_id(job, step, 1);
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile,
            project: project.clone(),
            job: Some(job.clone()),
            step: Some(step.clone()),
            event: Event::ApprovalRequested {
                id: apr_id.clone(),
                summary: summary.to_owned(),
            },
        })
        .unwrap();
    apr_id
}

fn setup_sleep_workflow_env(dir: &Path) -> (ConfigPaths, PathBuf, PathBuf, ProjectId) {
    let home = dir.join("home");
    let paths = isolated_paths(dir, Profile::Personal);
    let repo_dir = home.join("Projects/scratch");
    fs::create_dir_all(repo_dir.join(".git")).unwrap();

    fs::create_dir_all(&paths.config_root).unwrap();
    fs::write(
        paths.allowlist_toml(),
        "binaries = [\"sh\", \"git\", \"test\"]\n",
    )
    .unwrap();

    let script_src = supervisor_scripts_dir().join("spawn_child_and_sleep.sh");
    let script_dst = repo_dir.join("spawn_child_and_sleep.sh");
    fs::copy(&script_src, &script_dst).expect("copy spawn_child_and_sleep.sh");
    fs::set_permissions(&script_dst, fs::Permissions::from_mode(0o755)).unwrap();

    let mut loaded = load_profile(Profile::Personal, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);
    let project_id = ProjectId::new("scratch").unwrap();
    create_project(
        &loaded,
        &paths,
        project_id.clone(),
        None,
        vec![RepoInput {
            name: None,
            path: "~/Projects/scratch".to_owned(),
            primary: true,
            check: None,
        }],
    )
    .unwrap();

    fs::create_dir_all(paths.workflows_dir()).unwrap();
    fs::write(
        paths.workflows_dir().join("sleep-job.yaml"),
        concat!(
            "name: sleep-job\n",
            "profile: personal\n",
            "acceptance:\n",
            "  - \"¿Termina correctamente?\"\n",
            "steps:\n",
            "  - id: sleeper\n",
            "    run: sh ./spawn_child_and_sleep.sh ./pids.txt\n",
        ),
    )
    .unwrap();

    (paths, home, repo_dir, project_id)
}

#[test]
fn approve_reject_cmd_pending_only_and_profile_scoped() {
    let dir = tempdir().unwrap();
    let personal_paths = isolated_paths(dir.path(), Profile::Personal);
    let work_paths = isolated_paths(dir.path(), Profile::Work);

    let personal_store = Store::open(&personal_paths.sqlite_db(), Profile::Personal).unwrap();
    let work_store = Store::open(&work_paths.sqlite_db(), Profile::Work).unwrap();

    let proj = ProjectId::new("alpha").unwrap();
    let step = StepId::new("gate").unwrap();
    let job1 = JobId::new("j20261126-100000-aa01").unwrap();
    let job2 = JobId::new("j20261126-100001-bb02").unwrap();

    let apr1 = setup_waiting_approval(
        &personal_store,
        Profile::Personal,
        &proj,
        &job1,
        &step,
        "aprobar paso 1",
    );
    let apr2 = setup_waiting_approval(
        &personal_store,
        Profile::Personal,
        &proj,
        &job2,
        &step,
        "aprobar paso 2",
    );

    // Other profile cannot see or resolve personal's approval -> exit 3.
    let cross_profile = run_approval_decision(&work_store, &apr1, true);
    assert_eq!(cross_profile.exit_code, 3);
    assert!(cross_profile.stdout.is_empty());

    // Nonexistent approval -> exit 3.
    let missing = run_approval_decision(&personal_store, "j-missing.gate.1", true);
    assert_eq!(missing.exit_code, 3);

    // Pending approval in active profile -> exit 0 and Approve control enqueued.
    let ok_approve = run_approval_decision(&personal_store, &apr1, true);
    assert_eq!(ok_approve.exit_code, 0, "stderr: {}", ok_approve.stderr);
    assert!(ok_approve.stdout.contains(&apr1));
    let pending1 = personal_store.pending(&job1).unwrap();
    assert_eq!(pending1.len(), 1);
    assert_eq!(
        pending1[0].control,
        Control::Approve {
            approval_id: apr1.clone()
        }
    );
    assert_eq!(pending1[0].origin, ControlOrigin::Cli);

    // Once resolved in store, both approve and reject must exit 3.
    personal_store
        .append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: Profile::Personal,
            project: proj.clone(),
            job: Some(job1.clone()),
            step: Some(step.clone()),
            event: Event::ApprovalResolved {
                id: apr1.clone(),
                approved: true,
            },
        })
        .unwrap();
    assert_eq!(
        run_approval_decision(&personal_store, &apr1, true).exit_code,
        3
    );
    assert_eq!(
        run_approval_decision(&personal_store, &apr1, false).exit_code,
        3
    );

    // Pending approval can be rejected -> exit 0 and Reject control enqueued.
    let ok_reject = run_approval_decision(&personal_store, &apr2, false);
    assert_eq!(ok_reject.exit_code, 0, "stderr: {}", ok_reject.stderr);
    assert!(ok_reject.stdout.contains("rejected"));
    let pending2 = personal_store.pending(&job2).unwrap();
    assert_eq!(pending2.len(), 1);
    assert_eq!(
        pending2[0].control,
        Control::Reject {
            approval_id: apr2.clone()
        }
    );
    assert_eq!(pending2[0].origin, ControlOrigin::Cli);

    // Once rejected, approving again exits 3.
    personal_store
        .append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: Profile::Personal,
            project: proj.clone(),
            job: Some(job2),
            step: Some(step),
            event: Event::ApprovalResolved {
                id: apr2.clone(),
                approved: false,
            },
        })
        .unwrap();
    assert_eq!(
        run_approval_decision(&personal_store, &apr2, true).exit_code,
        3
    );

    // `jobs` lists the jobs and no remaining pending approvals.
    let jobs_out = run_jobs(&personal_store, Some(&proj), 20).unwrap();
    assert!(jobs_out.stdout.contains(job1.as_str()));
    assert!(jobs_out.stdout.contains("PENDING APPROVALS (0)"));

    // CLI binary confirms exit code 3 for cross-profile approval lookup.
    let bin_out = Command::new(env!("CARGO_BIN_EXE_maestro"))
        .env("HOME", dir.path().join("home"))
        .env("XDG_CONFIG_HOME", dir.path().join("xdg-config"))
        .env("XDG_STATE_HOME", dir.path().join("xdg-state"))
        .env("MAESTRO_HOME", repo_root())
        .args(["--profile", "work", "approve", &apr1])
        .output()
        .expect("maestro approve should run");
    assert_eq!(bin_out.status.code(), Some(3));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_cmd_cancels_running_job_and_kills_group() {
    let dir = tempdir().unwrap();
    let (paths, home, repo_dir, project_id) = setup_sleep_workflow_env(dir.path());
    let loaded = load_profile(Profile::Personal, &paths).unwrap();
    let pidfile = repo_dir.join("pids.txt");

    let active_groups = ActiveGroups::new();
    let groups_for_run = active_groups.clone();
    let db_path = paths.sqlite_db();
    let pidfile_watch = pidfile.clone();
    let watch_project = project_id.clone();

    let canceller = tokio::spawn(async move {
        let mut observed_pids = None;
        for _ in 0..200 {
            if let Some(pair) = read_two_pids(&pidfile_watch) {
                observed_pids = Some(pair);
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let (sh_pid, sleep_pid) = observed_pids.expect("pids.txt should report sh and sleep pids");

        assert!(
            kill(Pid::from_raw(sh_pid), None).is_ok(),
            "sh child {sh_pid} should be alive before cancel"
        );
        assert!(
            kill(Pid::from_raw(sleep_pid), None).is_ok(),
            "sleep grandchild {sleep_pid} should be alive before cancel"
        );

        let mut target_job = None;
        for _ in 0..100 {
            if let Ok(store) = Store::open(&db_path, Profile::Personal) {
                if let Ok(rows) = store.jobs(Some(&watch_project), 10) {
                    if let Some(row) = rows.first() {
                        let out = run_cancel(&store, &row.job);
                        assert_eq!(out.exit_code, 0, "cancel stderr: {}", out.stderr);
                        target_job = Some(row.job.clone());
                        break;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let job_id = target_job.expect("running job should be found in store");
        (job_id, sh_pid, sleep_pid)
    });

    let outcome = tokio::time::timeout(
        Duration::from_secs(15),
        execute_run_with(
            RunOptions {
                workflow: "sleep-job",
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
                let shell_executor =
                    groups_for_run.wrap_real_executor(build_shell_executor(job_id, artifacts_dir));
                JobBackends {
                    agent_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
                    shell_executor,
                    transport: Arc::new(RecordingTransport::new()),
                    active_groups: groups_for_run,
                }
            },
        ),
    )
    .await
    .expect("cancelled job should finish within timeout")
    .unwrap();

    let (cancelled_job, sh_pid, sleep_pid) = canceller.await.expect("canceller task should finish");
    let _cleanup = PidsCleanupGuard {
        pids: vec![sh_pid, sleep_pid],
    };

    assert_eq!(outcome.exit_code, 4, "stderr: {}", outcome.stderr);
    assert_eq!(
        outcome.report.as_ref().map(|r| r.status),
        Some(JobStatus::Cancelled)
    );
    assert_eq!(outcome.job_id.as_ref(), Some(&cancelled_job));
    assert!(active_groups.is_empty());

    assert_pid_dead(sh_pid).await;
    assert_pid_dead(sleep_pid).await;

    // Cancelling a terminal job or unknown job exits with code 3.
    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    assert_eq!(run_cancel(&store, &cancelled_job).exit_code, 3);
    let unknown = JobId::new("j20261126-000000-0000").unwrap();
    assert_eq!(run_cancel(&store, &unknown).exit_code, 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sigint_cancels_job_and_cleans_processes() {
    let dir = tempdir().unwrap();
    let (paths, home, repo_dir, project_id) = setup_sleep_workflow_env(dir.path());
    let pidfile = repo_dir.join("pids.txt");

    // Disable ntfy in notify.toml (0600) so the real binary never attempts network I/O.
    let cfg = maestro_notify::load_or_init(&paths.config_root, Profile::Personal).unwrap();
    let notify_path = paths.config_root.join("notify.toml");
    let disabled_toml = format!(
        "enabled = false\nserver = \"{}\"\ntopic = \"{}\"\ndetail = \"names\"\n",
        cfg.server, cfg.topic
    );
    fs::write(&notify_path, disabled_toml).unwrap();
    fs::set_permissions(&notify_path, fs::Permissions::from_mode(0o600)).unwrap();

    let child = Command::new(env!("CARGO_BIN_EXE_maestro"))
        .current_dir(&repo_dir)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", dir.path().join("xdg-config"))
        .env("XDG_STATE_HOME", dir.path().join("xdg-state"))
        .env("MAESTRO_HOME", repo_root())
        .args([
            "--profile",
            "personal",
            "run",
            "sleep-job",
            "--project",
            project_id.as_str(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn maestro run binary");

    let runner_pid = i32::try_from(child.id()).expect("child pid fits i32");
    let mut runner_guard = ChildCleanupGuard { child: Some(child) };

    // Wait until spawn_child_and_sleep.sh wrote both PIDs and emitted "ready" to the event log.
    let db_path = paths.sqlite_db();
    let mut pids = None;
    for _ in 0..200 {
        let ready_logged = db_path.exists()
            && Store::open(&db_path, Profile::Personal)
                .ok()
                .and_then(|store| store.events_for_project(&project_id, 0, 200).ok())
                .is_some_and(|events| {
                    events.iter().any(|env| {
                        matches!(&env.event, Event::LogLine { text, .. } if text.trim() == "ready")
                    })
                });

        if ready_logged {
            if let Some(pair) = read_two_pids(&pidfile) {
                pids = Some(pair);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let (sh_pid, sleep_pid) = pids.expect("sleep-job child should become ready with pids.txt");
    let _pid_guard = PidsCleanupGuard {
        pids: vec![sh_pid, sleep_pid],
    };

    assert!(kill(Pid::from_raw(sh_pid), None).is_ok());
    assert!(kill(Pid::from_raw(sleep_pid), None).is_ok());

    kill(Pid::from_raw(runner_pid), Signal::SIGINT).expect("send SIGINT to maestro runner");

    let mut exit_status = None;
    for _ in 0..200 {
        if let Some(status) = runner_guard
            .child
            .as_mut()
            .expect("child present")
            .try_wait()
            .expect("try_wait runner")
        {
            exit_status = Some(status);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let status = exit_status.expect("maestro runner should exit cleanly after SIGINT");
    let _ = runner_guard.child.take();
    assert_eq!(status.code(), Some(4), "expected exit code 4 on SIGINT");

    assert_pid_dead(sh_pid).await;
    assert_pid_dead(sleep_pid).await;

    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    let jobs = store.jobs(Some(&project_id), 10).unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].status, JobStatus::Cancelled);
}

#[test]
fn stale_runner_jobs_marked_blocked_without_signals() {
    let dir = tempdir().unwrap();
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    let project = ProjectId::new("alpha").unwrap();

    // Spawn a real unrelated process whose PID is recorded as runner_pid; recovery must NOT signal it.
    let sleep_child = Command::new("sleep")
        .arg("30")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn sleep sentinel process");
    let sentinel_pid_u32 = sleep_child.id();
    let sentinel_pid = i32::try_from(sentinel_pid_u32).expect("pid fits i32");
    let mut guard = ChildCleanupGuard {
        child: Some(sleep_child),
    };

    let stale_running = JobId::new("j20261126-090000-0001").unwrap();
    let stale_queued = JobId::new("j20261126-090001-0002").unwrap();
    let done_job = JobId::new("j20261126-090002-0003").unwrap();

    store
        .create_job_with_runner(&project, &stale_running, "wf-a", sentinel_pid_u32)
        .unwrap();
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: Profile::Personal,
            project: project.clone(),
            job: Some(stale_running.clone()),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Queued,
                to: JobStatus::Running,
            },
        })
        .unwrap();

    store
        .create_job_with_runner(&project, &stale_queued, "wf-b", sentinel_pid_u32)
        .unwrap();

    store
        .create_job_with_runner(&project, &done_job, "wf-c", sentinel_pid_u32)
        .unwrap();
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: Profile::Personal,
            project: project.clone(),
            job: Some(done_job.clone()),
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
            profile: Profile::Personal,
            project: project.clone(),
            job: Some(done_job.clone()),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Running,
                to: JobStatus::Done,
            },
        })
        .unwrap();

    let stale_row = store.job(&stale_running).unwrap().unwrap();
    let base_ts = stale_row.heartbeat_ms.expect("heartbeat set");

    // Within 30s threshold, nothing is considered stale.
    let fresh = recover_stale_jobs(&store, base_ts + 5_000, STALE_AFTER_MS).unwrap();
    assert!(fresh.is_empty());

    // Beyond 30s threshold, live jobs become blocked with "runner lost" warnings.
    let recovered = recover_stale_jobs(&store, base_ts + 45_000, STALE_AFTER_MS).unwrap();
    assert_eq!(recovered.len(), 2);

    assert_eq!(
        store.job(&stale_running).unwrap().unwrap().status,
        JobStatus::Blocked
    );
    assert_eq!(
        store.job(&stale_queued).unwrap().unwrap().status,
        JobStatus::Blocked
    );
    assert_eq!(
        store.job(&done_job).unwrap().unwrap().status,
        JobStatus::Done
    );

    let events = store.events_for_project(&project, 0, 200).unwrap();
    let runner_lost_warnings = events
        .iter()
        .filter(|env| {
            matches!(
                &env.event,
                Event::Warning {
                    code: ErrorCode::Unknown,
                    message,
                } if message.contains("runner lost")
            )
        })
        .count();
    assert_eq!(runner_lost_warnings, 2);

    // Confirm no signal was sent to sentinel_pid: the process is still running.
    assert!(
        guard
            .child
            .as_mut()
            .expect("sentinel child")
            .try_wait()
            .unwrap()
            .is_none(),
        "stale recovery must never send signals to runner_pid"
    );
    assert!(kill(Pid::from_raw(sentinel_pid), None).is_ok());
}
