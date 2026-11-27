use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use maestro_adapters::{Adapter, ClaudeAdapter, CommandSpec, Invocation, StreamParser};
use maestro_core::{
    AgentKind, Allowlist, ErrorCode, JobId, Outcome, Profile, ProfileGuard, ProjectId, Result,
    SessionRegistry, StepId,
};
use maestro_store::Store;
use maestro_supervisor::{
    effective_hard_timeout, AgyPermits, ClaudePermits, Executor, McpCatalog, ProcessGroupRegistry,
    RealExecutor, StepRun, Supervisor, SupervisorConfig,
};
use nix::errno::Errno;
use nix::sys::signal::{kill, Signal};
use nix::unistd::Pid;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

fn scripts_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/scripts")
}

async fn assert_pid_dead(pid: i32) {
    for _ in 0..30 {
        match kill(Pid::from_raw(pid), None) {
            Err(Errno::ESRCH) => return,
            _ => tokio::time::sleep(Duration::from_millis(20)).await,
        }
    }
    assert_eq!(
        kill(Pid::from_raw(pid), None),
        Err(Errno::ESRCH),
        "expected pid {pid} to be dead"
    );
}

#[tokio::test]
async fn real_timeout_kills_whole_process_group() {
    let dir = TempDir::new().unwrap();
    let pidfile = dir.path().join("pids.txt");
    let script = scripts_dir().join("spawn_child_and_sleep.sh");

    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let allowlist = Allowlist {
        profile: Profile::Personal,
        binaries: vec!["sh".to_owned()],
        mcp: vec![],
        repos: vec!["~/Projects/*".to_owned()],
        workflow_dirs: vec!["workflows/personal".to_owned()],
    };
    let guard = ProfileGuard::new(Profile::Personal, allowlist).unwrap();

    let sup = Supervisor::new(
        Arc::new(RealExecutor::new()),
        store.clone(),
        store,
        guard,
        Arc::new(AgyPermits::new(3, 2).unwrap()),
        Arc::new(ClaudePermits::new(1).unwrap()),
        McpCatalog::empty(),
        dir.path().to_path_buf(),
        SupervisorConfig {
            grace: Duration::from_millis(200),
            agy_print_timeout_grace: Duration::from_secs(10),
        },
    );

    let res = sup
        .run_step(
            StepRun {
                project: ProjectId::new("proj-real").unwrap(),
                job: JobId::new("job-timeout").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(ScriptAdapter {
                    script,
                    pidfile: pidfile.clone(),
                }),
                prompt: "ignored".to_owned(),
                model_slug: "unused".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_millis(350),
                cwd: dir.path().to_path_buf(),
                repos: vec![],
            },
            CancellationToken::new(),
        )
        .await;

    assert_eq!(res.outcome, Outcome::Failure(ErrorCode::Timeout));
    assert!(res.exit.timed_out);

    let pids_raw = fs::read_to_string(&pidfile).unwrap();
    let pids: Vec<i32> = pids_raw
        .lines()
        .map(|l| l.trim().parse::<i32>().unwrap())
        .collect();
    assert_eq!(pids.len(), 2);
    for pid in pids {
        assert_pid_dead(pid).await;
    }
}

struct ScriptAdapter {
    script: PathBuf,
    pidfile: PathBuf,
}

impl Adapter for ScriptAdapter {
    fn kind(&self) -> AgentKind {
        AgentKind::Claude
    }

    fn build_command(
        &self,
        inv: &Invocation<'_>,
        _sessions: &dyn SessionRegistry,
    ) -> Result<CommandSpec> {
        Ok(CommandSpec {
            program: "sh".to_owned(),
            args: vec![
                self.script.to_string_lossy().into_owned(),
                self.pidfile.to_string_lossy().into_owned(),
            ],
            stdin: None,
            cwd: inv.cwd.to_path_buf(),
            prompt_arg_index: None,
            hard_timeout: inv.timeout,
        })
    }

    fn new_parser(&self, requested_model: &str) -> Box<dyn StreamParser> {
        ClaudeAdapter.new_parser(requested_model)
    }
}

#[tokio::test]
async fn real_cancel_returns_cancelled_and_kills_group() {
    let dir = TempDir::new().unwrap();
    let pidfile = dir.path().join("pids.txt");
    let script = scripts_dir().join("spawn_child_and_sleep.sh");

    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let allowlist = Allowlist {
        profile: Profile::Personal,
        binaries: vec!["sh".to_owned()],
        mcp: vec![],
        repos: vec!["~/Projects/*".to_owned()],
        workflow_dirs: vec!["workflows/personal".to_owned()],
    };
    let guard = ProfileGuard::new(Profile::Personal, allowlist).unwrap();

    let sup = Supervisor::new(
        Arc::new(RealExecutor::new()),
        store.clone(),
        store,
        guard,
        Arc::new(AgyPermits::new(3, 2).unwrap()),
        Arc::new(ClaudePermits::new(1).unwrap()),
        McpCatalog::empty(),
        dir.path().to_path_buf(),
        SupervisorConfig {
            grace: Duration::from_millis(200),
            agy_print_timeout_grace: Duration::from_secs(10),
        },
    );

    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    let pidfile_watch = pidfile.clone();
    tokio::spawn(async move {
        for _ in 0..50 {
            if let Ok(raw) = fs::read_to_string(&pidfile_watch) {
                if raw.lines().count() >= 2 {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        trigger.cancel();
    });

    let res = sup
        .run_step(
            StepRun {
                project: ProjectId::new("proj-real").unwrap(),
                job: JobId::new("job-cancel").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(ScriptAdapter {
                    script,
                    pidfile: pidfile.clone(),
                }),
                prompt: "ignored".to_owned(),
                model_slug: "unused".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
                repos: vec![],
            },
            cancel,
        )
        .await;

    assert_eq!(res.outcome, Outcome::Failure(ErrorCode::Cancelled));
    assert!(res.exit.cancelled);

    let pids_raw = fs::read_to_string(&pidfile).unwrap();
    for line in pids_raw.lines() {
        let pid: i32 = line.trim().parse().unwrap();
        assert_pid_dead(pid).await;
    }
}

#[tokio::test]
async fn real_sigkill_after_grace_when_term_ignored() {
    let dir = TempDir::new().unwrap();
    let script = scripts_dir().join("trap_term.sh");

    let exec = RealExecutor::new();
    let spec = CommandSpec {
        program: "sh".to_owned(),
        args: vec![script.to_string_lossy().into_owned()],
        stdin: None,
        cwd: dir.path().to_path_buf(),
        prompt_arg_index: None,
        hard_timeout: Duration::from_secs(30),
    };

    let mut proc = exec.spawn(&spec).await.unwrap();
    let line = proc.next_stdout_line().await;
    assert_eq!(line.as_deref(), Some("trapped"));

    let exit = proc.terminate(Duration::from_millis(100)).await;
    assert_eq!(exit.signal, Some(nix::libc::SIGKILL));
}

#[tokio::test]
async fn real_terminate_kills_grandchild_that_ignores_term() {
    let dir = TempDir::new().unwrap();
    let pidfile = dir.path().join("pids.txt");
    let script = scripts_dir().join("grandchild_ignores_term.sh");

    let exec = RealExecutor::new();
    let spec = CommandSpec {
        program: "sh".to_owned(),
        args: vec![
            script.to_string_lossy().into_owned(),
            pidfile.to_string_lossy().into_owned(),
        ],
        stdin: None,
        cwd: dir.path().to_path_buf(),
        prompt_arg_index: None,
        hard_timeout: Duration::from_secs(30),
    };

    let mut proc = exec.spawn(&spec).await.unwrap();
    let ready = proc.next_stdout_line().await;
    assert_eq!(ready.as_deref(), Some("ready"));

    let pids_raw = fs::read_to_string(&pidfile).unwrap();
    let pids: Vec<i32> = pids_raw
        .lines()
        .map(|l| l.trim().parse::<i32>().unwrap())
        .collect();
    assert_eq!(pids.len(), 3);

    let pgid = proc.pgid();
    let _exit = proc.terminate(Duration::from_millis(100)).await;
    assert!(!exec.registry().is_owned(pgid));
    for pid in pids {
        assert_pid_dead(pid).await;
    }
}

#[test]
fn never_signals_unowned_pgid_and_agy_deadline_is_print_timeout_plus_grace() {
    let registry = ProcessGroupRegistry::new();
    let err = registry.signal_group(999_999, Signal::SIGTERM).unwrap_err();
    assert_eq!(err.code, ErrorCode::PolicyDenied);

    let agy_deadline = effective_hard_timeout(
        AgentKind::Agy,
        Duration::from_secs(150),
        Duration::from_secs(10),
    );
    assert_eq!(agy_deadline, Duration::from_secs(160));

    let claude_deadline = effective_hard_timeout(
        AgentKind::Claude,
        Duration::from_secs(150),
        Duration::from_secs(10),
    );
    assert_eq!(claude_deadline, Duration::from_secs(150));
}

#[tokio::test]
async fn real_wait_kills_surviving_group_before_unregistering() {
    let dir = TempDir::new().unwrap();
    let pidfile = dir.path().join("bg_pid.txt");
    let cmd_str = format!(
        "sleep 60 </dev/null >/dev/null 2>&1 & echo $! > '{}'; echo ready; exit 0",
        pidfile.display()
    );

    let exec = RealExecutor::new();
    let spec = CommandSpec {
        program: "sh".to_owned(),
        args: vec!["-c".to_owned(), cmd_str],
        stdin: None,
        cwd: dir.path().to_path_buf(),
        prompt_arg_index: None,
        hard_timeout: Duration::from_secs(10),
    };

    let mut proc = exec.spawn(&spec).await.unwrap();
    let pgid = proc.pgid();
    let line = proc.next_stdout_line().await;
    assert_eq!(line.as_deref(), Some("ready"));

    let exit = proc.wait().await;
    assert_eq!(exit.code, Some(0));
    assert!(!exec.registry().is_owned(pgid));

    let bg_pid: i32 = fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_pid_dead(bg_pid).await;
}
