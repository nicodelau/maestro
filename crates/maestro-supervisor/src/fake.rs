use std::collections::VecDeque;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use maestro_adapters::fixtures::load_manifest;
use maestro_adapters::CommandSpec;
use maestro_core::{truncate_stderr_tail, ErrorCode, ExitStatusInfo, MaestroError, Result};

use crate::executor::{Executor, RunningProcess};

/// Replays a recorded fixture from `tests/fixtures/manifest.toml` without spawning real processes.
#[derive(Debug, Clone)]
pub struct FakeExecutor {
    lines: Vec<String>,
    stderr: String,
    exit_code: i32,
    line_delay: Duration,
    spawn_count: Arc<AtomicUsize>,
    terminated_count: Arc<AtomicUsize>,
    next_pid: Arc<AtomicU32>,
}

impl FakeExecutor {
    /// Loads a fixture entry by `id` from `root` (either `manifest.toml` or its parent directory).
    pub fn from_manifest(root: &Path, id: &str) -> Result<Self> {
        let manifest = load_manifest(root)?;
        let entry = manifest.get(id).ok_or_else(|| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("fixture '{id}' not found in manifest"),
            )
        })?;

        let base_dir = if root.is_file() {
            root.parent().unwrap_or(root)
        } else {
            root
        };

        let stdout_path = base_dir.join(&entry.stdout);
        let stdout_raw = fs::read_to_string(&stdout_path).map_err(|err| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "failed to read fixture stdout '{}': {err}",
                    stdout_path.display()
                ),
            )
        })?;

        let stderr_raw = match &entry.stderr {
            Some(rel) => {
                let stderr_path = base_dir.join(rel);
                fs::read_to_string(&stderr_path).map_err(|err| {
                    MaestroError::new(
                        ErrorCode::ConfigInvalid,
                        format!(
                            "failed to read fixture stderr '{}': {err}",
                            stderr_path.display()
                        ),
                    )
                })?
            }
            None => String::new(),
        };

        let lines = stdout_raw.lines().map(str::to_owned).collect();

        Ok(Self {
            lines,
            stderr: truncate_stderr_tail(&stderr_raw),
            exit_code: entry.exit_code,
            line_delay: Duration::ZERO,
            spawn_count: Arc::new(AtomicUsize::new(0)),
            terminated_count: Arc::new(AtomicUsize::new(0)),
            next_pid: Arc::new(AtomicU32::new(10_000)),
        })
    }

    /// Creates a `FakeExecutor` directly from raw stdout lines and an exit code.
    pub fn from_lines(lines: Vec<String>, exit_code: i32) -> Self {
        Self {
            lines,
            stderr: String::new(),
            exit_code,
            line_delay: Duration::ZERO,
            spawn_count: Arc::new(AtomicUsize::new(0)),
            terminated_count: Arc::new(AtomicUsize::new(0)),
            next_pid: Arc::new(AtomicU32::new(10_000)),
        }
    }

    /// Overrides the exit code returned when the fake process finishes.
    pub fn with_exit_code(mut self, code: i32) -> Self {
        self.exit_code = code;
        self
    }

    /// Sets an artificial delay before each stdout line is yielded.
    pub fn with_line_delay(mut self, d: Duration) -> Self {
        self.line_delay = d;
        self
    }

    /// Returns how many times [`Executor::spawn`] has been called on this executor.
    pub fn spawn_count(&self) -> usize {
        self.spawn_count.load(Ordering::SeqCst)
    }

    /// Returns how many times [`RunningProcess::terminate`] was invoked on spawned fake processes.
    pub fn terminated_count(&self) -> usize {
        self.terminated_count.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Executor for FakeExecutor {
    async fn spawn(&self, _spec: &CommandSpec) -> Result<Box<dyn RunningProcess>> {
        self.spawn_count.fetch_add(1, Ordering::SeqCst);
        let pid = self.next_pid.fetch_add(1, Ordering::SeqCst);
        let pgid = i32::try_from(pid).unwrap_or(i32::MAX);

        Ok(Box::new(FakeProcess {
            pid,
            pgid,
            lines: VecDeque::from(self.lines.clone()),
            stderr: self.stderr.clone(),
            exit_code: self.exit_code,
            line_delay: self.line_delay,
            terminated: false,
            terminated_count: Arc::clone(&self.terminated_count),
        }))
    }
}

struct FakeProcess {
    pid: u32,
    pgid: i32,
    lines: VecDeque<String>,
    stderr: String,
    exit_code: i32,
    line_delay: Duration,
    terminated: bool,
    terminated_count: Arc<AtomicUsize>,
}

#[async_trait]
impl RunningProcess for FakeProcess {
    fn pid(&self) -> u32 {
        self.pid
    }

    fn pgid(&self) -> i32 {
        self.pgid
    }

    async fn next_stdout_line(&mut self) -> Option<String> {
        if self.terminated {
            return None;
        }
        let line = self.lines.pop_front()?;
        if !self.line_delay.is_zero() {
            tokio::time::sleep(self.line_delay).await;
        }
        Some(line)
    }

    async fn wait(&mut self) -> ExitStatusInfo {
        if self.terminated {
            ExitStatusInfo::signaled(nix::libc::SIGTERM)
        } else {
            ExitStatusInfo::exited(self.exit_code)
        }
    }

    async fn terminate(&mut self, _grace: Duration) -> ExitStatusInfo {
        if !self.terminated {
            self.terminated = true;
            self.terminated_count.fetch_add(1, Ordering::SeqCst);
            self.lines.clear();
        }
        ExitStatusInfo::signaled(nix::libc::SIGTERM)
    }

    fn stderr_tail(&self) -> String {
        self.stderr.clone()
    }
}
