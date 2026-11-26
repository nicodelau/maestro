use std::os::unix::process::ExitStatusExt;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use maestro_adapters::CommandSpec;
use maestro_core::{
    truncate_stderr_tail, ErrorCode, ExitStatusInfo, MaestroError, Result, STDERR_TAIL_MAX_BYTES,
};
use nix::sys::signal::Signal;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdout, Command};
use tokio::task::JoinHandle;

use crate::env::EnvPolicy;
use crate::executor::{Executor, RunningProcess};
use crate::process_group::ProcessGroupRegistry;

const STDERR_BUFFER_CAP: usize = STDERR_TAIL_MAX_BYTES * 2;
const STDERR_FLUSH_TIMEOUT: Duration = Duration::from_millis(250);
const WAIT_CLEANUP_GRACE: Duration = Duration::from_millis(250);

/// Spawns real OS child processes in their own process group (`process_group(0)`).
#[derive(Debug, Clone, Default)]
pub struct RealExecutor {
    registry: ProcessGroupRegistry,
    env: EnvPolicy,
}

impl RealExecutor {
    /// Creates a new `RealExecutor` with an empty [`ProcessGroupRegistry`] and [`EnvPolicy::Inherit`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Configures the [`EnvPolicy`] applied to spawned child processes.
    pub fn with_env(mut self, env: EnvPolicy) -> Self {
        self.env = env;
        self
    }

    /// Returns the configured [`EnvPolicy`].
    pub fn env_policy(&self) -> &EnvPolicy {
        &self.env
    }

    /// Returns a reference to the internal [`ProcessGroupRegistry`].
    pub fn registry(&self) -> &ProcessGroupRegistry {
        &self.registry
    }
}

#[async_trait]
impl Executor for RealExecutor {
    async fn spawn(&self, spec: &CommandSpec) -> Result<Box<dyn RunningProcess>> {
        let mut cmd = Command::new(&spec.program);
        self.env.apply_with_cwd(&mut cmd, Some(&spec.cwd));
        cmd.args(&spec.args)
            .current_dir(&spec.cwd)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(if spec.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .process_group(0);

        #[cfg(target_os = "linux")]
        {
            let parent_pid = nix::unistd::getpid().as_raw();
            // SAFETY: `prctl`, `getppid`, and `raise` are async-signal-safe syscalls
            // executed in the forked child prior to `exec`.
            unsafe {
                cmd.pre_exec(move || {
                    let sig = nix::libc::SIGTERM as nix::libc::c_ulong;
                    let zero: nix::libc::c_ulong = 0;
                    let rc = nix::libc::prctl(nix::libc::PR_SET_PDEATHSIG, sig, zero, zero, zero);
                    if rc != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    if nix::libc::getppid() != parent_pid {
                        nix::libc::raise(nix::libc::SIGTERM);
                    }
                    Ok(())
                });
            }
        }

        let mut child = cmd.spawn().map_err(|err| {
            MaestroError::new(
                ErrorCode::Unknown,
                format!("failed to spawn '{}': {err}", spec.program),
            )
        })?;

        let pid = child
            .id()
            .ok_or_else(|| MaestroError::new(ErrorCode::Unknown, "spawned child has no pid"))?;
        let pgid = i32::try_from(pid).map_err(|_| {
            MaestroError::new(ErrorCode::Unknown, format!("pid {pid} overflows i32"))
        })?;

        self.registry.register(pgid);

        if let Some(input) = spec.stdin.clone() {
            if let Some(mut stdin) = child.stdin.take() {
                tokio::spawn(async move {
                    let _ = stdin.write_all(input.as_bytes()).await;
                    let _ = stdin.shutdown().await;
                });
            }
        }

        let stdout_lines = child
            .stdout
            .take()
            .map(|stdout| BufReader::new(stdout).lines());

        let stderr_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
        let stderr_task = child.stderr.take().map(|mut stderr| {
            let buf = Arc::clone(&stderr_buf);
            tokio::spawn(async move {
                let mut chunk = [0u8; 1024];
                loop {
                    match stderr.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if let Ok(mut guard) = buf.lock() {
                                guard.extend_from_slice(&chunk[..n]);
                                if guard.len() > STDERR_BUFFER_CAP {
                                    let excess = guard.len() - STDERR_TAIL_MAX_BYTES;
                                    guard.drain(..excess);
                                }
                            }
                        }
                    }
                }
            })
        });

        Ok(Box::new(RealProcess {
            pid,
            pgid,
            child,
            stdout_lines,
            stderr_buf,
            stderr_task,
            registry: self.registry.clone(),
            exited: None,
        }))
    }
}

struct RealProcess {
    pid: u32,
    pgid: i32,
    child: Child,
    stdout_lines: Option<Lines<BufReader<ChildStdout>>>,
    stderr_buf: Arc<Mutex<Vec<u8>>>,
    stderr_task: Option<JoinHandle<()>>,
    registry: ProcessGroupRegistry,
    exited: Option<ExitStatusInfo>,
}

impl RealProcess {
    async fn flush_stderr(&mut self) {
        if let Some(handle) = self.stderr_task.take() {
            let _ = tokio::time::timeout(STDERR_FLUSH_TIMEOUT, handle).await;
        }
    }

    async fn reap_remaining_group(&self, grace: Duration) {
        if !self.registry.group_is_alive(self.pgid) {
            return;
        }
        let _ = self.registry.signal_group(self.pgid, Signal::SIGTERM);
        let deadline = tokio::time::Instant::now() + grace;
        while self.registry.group_is_alive(self.pgid) {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = (deadline - now).min(Duration::from_millis(10));
            tokio::time::sleep(remaining).await;
        }
        if self.registry.group_is_alive(self.pgid) {
            let _ = self.registry.signal_group(self.pgid, Signal::SIGKILL);
            for _ in 0..20 {
                if !self.registry.group_is_alive(self.pgid) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    }
}

impl Drop for RealProcess {
    fn drop(&mut self) {
        self.registry.unregister(self.pgid);
    }
}

#[async_trait]
impl RunningProcess for RealProcess {
    fn pid(&self) -> u32 {
        self.pid
    }

    fn pgid(&self) -> i32 {
        self.pgid
    }

    async fn next_stdout_line(&mut self) -> Option<String> {
        let lines = self.stdout_lines.as_mut()?;
        match lines.next_line().await {
            Ok(Some(line)) => Some(line),
            Ok(None) | Err(_) => None,
        }
    }

    async fn wait(&mut self) -> ExitStatusInfo {
        if let Some(info) = self.exited {
            return info;
        }

        let info = match self.child.wait().await {
            Ok(status) => exit_status_to_info(status),
            Err(_) => ExitStatusInfo::default(),
        };

        self.reap_remaining_group(WAIT_CLEANUP_GRACE).await;
        self.flush_stderr().await;
        self.registry.unregister(self.pgid);
        self.exited = Some(info);
        info
    }

    async fn terminate(&mut self, grace: Duration) -> ExitStatusInfo {
        if let Some(info) = self.exited {
            return info;
        }

        let deadline = tokio::time::Instant::now() + grace;
        let _ = self.registry.signal_group(self.pgid, Signal::SIGTERM);

        let info = match tokio::time::timeout_at(deadline, self.child.wait()).await {
            Ok(Ok(status)) => exit_status_to_info(status),
            Ok(Err(_)) => ExitStatusInfo::default(),
            Err(_) => {
                let _ = self.registry.signal_group(self.pgid, Signal::SIGKILL);
                match self.child.wait().await {
                    Ok(status) => exit_status_to_info(status),
                    Err(_) => ExitStatusInfo::signaled(nix::libc::SIGKILL),
                }
            }
        };

        while self.registry.group_is_alive(self.pgid) {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                let _ = self.registry.signal_group(self.pgid, Signal::SIGKILL);
                break;
            }
            let remaining = (deadline - now).min(Duration::from_millis(10));
            tokio::time::sleep(remaining).await;
        }

        if self.registry.group_is_alive(self.pgid) {
            let _ = self.registry.signal_group(self.pgid, Signal::SIGKILL);
            for _ in 0..20 {
                if !self.registry.group_is_alive(self.pgid) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }

        self.flush_stderr().await;
        self.registry.unregister(self.pgid);
        self.exited = Some(info);
        info
    }

    fn stderr_tail(&self) -> String {
        let Ok(guard) = self.stderr_buf.lock() else {
            return String::new();
        };
        let lossy = String::from_utf8_lossy(&guard);
        truncate_stderr_tail(&lossy)
    }
}

fn exit_status_to_info(status: ExitStatus) -> ExitStatusInfo {
    if let Some(code) = status.code() {
        ExitStatusInfo::exited(code)
    } else if let Some(sig) = status.signal() {
        ExitStatusInfo::signaled(sig)
    } else {
        ExitStatusInfo::default()
    }
}
