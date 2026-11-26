use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use maestro_adapters::CommandSpec;
use maestro_supervisor::{
    sanitize_path, sanitize_path_excluding, EnvPolicy, Executor, RealExecutor,
};
use nix::errno::Errno;
use nix::sys::signal::{kill, Signal};
use nix::unistd::Pid;
use tempfile::TempDir;

const RUNNER_PIDFILE_ENV: &str = "MAESTRO_TEST_RUNNER_PIDFILE";
const RUNNER_READY_ENV: &str = "MAESTRO_TEST_RUNNER_READY";

fn scripts_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/scripts")
}

async fn wait_until_pid_dead(pid: i32) -> bool {
    for _ in 0..80 {
        if matches!(kill(Pid::from_raw(pid), None), Err(Errno::ESRCH)) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    matches!(kill(Pid::from_raw(pid), None), Err(Errno::ESRCH))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn children_die_when_runner_process_is_killed() {
    if let Ok(pidfile) = env::var(RUNNER_PIDFILE_ENV) {
        let readyfile = env::var(RUNNER_READY_ENV).expect("readyfile env set in runner mode");
        let script = scripts_dir().join("spawn_child_and_sleep.sh");
        let exec = RealExecutor::new();
        let spec = CommandSpec {
            program: "sh".to_owned(),
            args: vec![script.to_string_lossy().into_owned(), pidfile],
            stdin: None,
            cwd: env::temp_dir(),
            prompt_arg_index: None,
            hard_timeout: Duration::from_secs(30),
        };

        let mut proc = exec.spawn(&spec).await.expect("runner spawn child");
        let line = proc.next_stdout_line().await;
        assert_eq!(line.as_deref(), Some("ready"));
        fs::write(&readyfile, "ready").expect("write ready marker");

        // Hold the child open until the outer test sends SIGKILL to this runner process.
        tokio::time::sleep(Duration::from_secs(30)).await;
        let _ = proc.terminate(Duration::from_millis(100)).await;
        return;
    }

    let dir = TempDir::new().unwrap();
    let pidfile = dir.path().join("pids.txt");
    let readyfile = dir.path().join("ready.txt");
    let current_exe = env::current_exe().expect("resolve current test binary");

    let mut runner = Command::new(current_exe)
        .args([
            "--exact",
            "children_die_when_runner_process_is_killed",
            "--nocapture",
        ])
        .env(RUNNER_PIDFILE_ENV, &pidfile)
        .env(RUNNER_READY_ENV, &readyfile)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn re-exec runner process");

    for _ in 0..160 {
        if readyfile.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        readyfile.exists(),
        "runner subprocess did not signal readiness in time"
    );

    let pids_raw = fs::read_to_string(&pidfile).expect("read child pidfile");
    let pids: Vec<i32> = pids_raw
        .lines()
        .map(|l| l.trim().parse::<i32>().expect("parse pid"))
        .collect();
    assert_eq!(pids.len(), 2, "expected [sh_pid, sleep_pid], got {pids:?}");
    let child_pid = pids[0];
    let grandchild_pid = pids[1];

    // Verify PR_SET_PDEATHSIG did not fire prematurely while the runner is alive (Risk R1).
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        kill(Pid::from_raw(child_pid), None).is_ok(),
        "direct child {child_pid} died before runner was killed"
    );

    // Abruptly SIGKILL the runner process and reap it.
    runner.kill().expect("SIGKILL runner");
    let _ = runner.wait();

    // Direct child spawned by RealExecutor must receive SIGTERM via PR_SET_PDEATHSIG and exit.
    let child_dead = wait_until_pid_dead(child_pid).await;

    // Clean up background sleep grandchild (PR_SET_PDEATHSIG is not inherited across fork).
    let _ = kill(Pid::from_raw(grandchild_pid), Signal::SIGKILL);
    let _ = wait_until_pid_dead(grandchild_pid).await;

    assert!(
        child_dead,
        "direct child {child_pid} survived runner SIGKILL"
    );
}

#[tokio::test]
async fn minimal_env_policy_clears_environment() {
    let dir = TempDir::new().unwrap();
    let script = scripts_dir().join("print_env.sh");
    let spec = CommandSpec {
        program: "sh".to_owned(),
        args: vec![script.to_string_lossy().into_owned()],
        stdin: None,
        cwd: dir.path().to_path_buf(),
        prompt_arg_index: None,
        hard_timeout: Duration::from_secs(10),
    };

    // 1. Minimal policy strips Cargo/ambient vars and exposes only baseline + extra.
    let minimal_exec = RealExecutor::new().with_env(EnvPolicy::Minimal {
        extra: vec![
            ("MAESTRO_JOB".to_owned(), "j-env-1".to_owned()),
            (
                "MAESTRO_ARTIFACTS".to_owned(),
                "/tmp/maestro-art".to_owned(),
            ),
        ],
    });
    let mut minimal_proc = minimal_exec.spawn(&spec).await.unwrap();
    let mut minimal_vars = BTreeMap::new();
    while let Some(line) = minimal_proc.next_stdout_line().await {
        if let Some((k, v)) = line.split_once('=') {
            minimal_vars.insert(k.to_owned(), v.to_owned());
        }
    }
    let exit = minimal_proc.wait().await;
    assert_eq!(exit.code, Some(0));

    assert!(
        !minimal_vars.contains_key("CARGO_MANIFEST_DIR"),
        "CARGO_MANIFEST_DIR must be cleared under EnvPolicy::Minimal"
    );
    assert!(
        !minimal_vars.contains_key("CARGO_PKG_NAME"),
        "CARGO_PKG_NAME must be cleared under EnvPolicy::Minimal"
    );
    assert_eq!(minimal_vars.get("TERM").map(String::as_str), Some("dumb"));
    assert_eq!(
        minimal_vars.get("GIT_TERMINAL_PROMPT").map(String::as_str),
        Some("0")
    );
    assert_eq!(
        minimal_vars.get("MAESTRO_JOB").map(String::as_str),
        Some("j-env-1")
    );
    assert_eq!(
        minimal_vars.get("MAESTRO_ARTIFACTS").map(String::as_str),
        Some("/tmp/maestro-art")
    );
    let path_val = minimal_vars.get("PATH").expect("PATH must be present");
    assert!(!path_val.is_empty());
    for entry in path_val.split(':') {
        assert!(
            Path::new(entry).is_absolute(),
            "non-absolute PATH entry leaked: '{entry}'"
        );
    }

    // 2. Inherit policy preserves parent environment.
    let inherit_exec = RealExecutor::new();
    let mut inherit_proc = inherit_exec.spawn(&spec).await.unwrap();
    let mut inherit_vars = BTreeMap::new();
    while let Some(line) = inherit_proc.next_stdout_line().await {
        if let Some((k, v)) = line.split_once('=') {
            inherit_vars.insert(k.to_owned(), v.to_owned());
        }
    }
    let inherit_exit = inherit_proc.wait().await;
    assert_eq!(inherit_exit.code, Some(0));
    assert!(
        inherit_vars.contains_key("CARGO_MANIFEST_DIR"),
        "EnvPolicy::Inherit should keep parent environment"
    );

    // 3. Path sanitizer removes relative and empty segments and falls back safely.
    assert_eq!(
        sanitize_path(".:./bin:/usr/bin::relative:/bin"),
        "/usr/bin:/bin"
    );
    assert_eq!(
        sanitize_path(".:relative"),
        "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
    );

    // 4. Path sanitizer excludes directories inside the repository root (M6).
    let repo = dir.path().join("repo-under-test");
    let repo_bin = repo.join("bin");
    fs::create_dir_all(&repo_bin).unwrap();
    let raw_with_repo = format!(
        "{}:{}:/usr/bin:.:/bin",
        repo.display(),
        repo_bin.display()
    );
    assert_eq!(
        sanitize_path_excluding(&raw_with_repo, Some(&repo)),
        "/usr/bin:/bin"
    );
    let only_repo = format!("{}:{}:./bin", repo.display(), repo_bin.display());
    assert_eq!(
        sanitize_path_excluding(&only_repo, Some(&repo)),
        "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
    );
}
