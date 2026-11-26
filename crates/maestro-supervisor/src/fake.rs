use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use maestro_adapters::fixtures::{load_manifest, FixtureManifest};
use maestro_adapters::CommandSpec;
use maestro_core::{truncate_stderr_tail, ErrorCode, ExitStatusInfo, MaestroError, Result};

use crate::executor::{Executor, RunningProcess};

fn load_fixture_entry(
    manifest: &FixtureManifest,
    base_dir: &Path,
    id: &str,
) -> Result<(Vec<String>, String, i32)> {
    let entry = manifest.get(id).ok_or_else(|| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("fixture '{id}' not found in manifest"),
        )
    })?;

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
    Ok((lines, truncate_stderr_tail(&stderr_raw), entry.exit_code))
}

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
        let base_dir = if root.is_file() {
            root.parent().unwrap_or(root)
        } else {
            root
        };

        let (lines, stderr, exit_code) = load_fixture_entry(&manifest, base_dir, id)?;

        Ok(Self {
            lines,
            stderr,
            exit_code,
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

/// Callback invoked when a [`ScriptedCall`] is spawned.
pub type SpawnHook = Arc<dyn Fn(&CommandSpec) + Send + Sync>;

/// One scripted invocation mapped to a manifest fixture for [`ScriptedExecutor`].
#[derive(Clone)]
pub struct ScriptedCall {
    pub program: String,
    pub fixture_id: String,
    pub exit_code: Option<i32>,
    pub on_spawn: Option<SpawnHook>,
}

impl fmt::Debug for ScriptedCall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScriptedCall")
            .field("program", &self.program)
            .field("fixture_id", &self.fixture_id)
            .field("exit_code", &self.exit_code)
            .field("on_spawn", &self.on_spawn.as_ref().map(|_| "<hook>"))
            .finish()
    }
}

struct LoadedCall {
    lines: Vec<String>,
    stderr: String,
    exit_code: i32,
    on_spawn: Option<SpawnHook>,
}

/// Test [`Executor`] that replays fixtures per `(program, nth call)` and records spawned specs.
#[derive(Clone)]
pub struct ScriptedExecutor {
    queues: Arc<Mutex<HashMap<String, VecDeque<LoadedCall>>>>,
    spawned: Arc<Mutex<Vec<CommandSpec>>>,
    line_delay: Duration,
    terminated_count: Arc<AtomicUsize>,
    next_pid: Arc<AtomicU32>,
}

impl fmt::Debug for ScriptedExecutor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScriptedExecutor")
            .field("line_delay", &self.line_delay)
            .field(
                "terminated_count",
                &self.terminated_count.load(Ordering::SeqCst),
            )
            .finish()
    }
}

impl ScriptedExecutor {
    /// Builds a `ScriptedExecutor` by loading all referenced fixtures from `fixtures_root`.
    pub fn new(fixtures_root: &Path, calls: Vec<ScriptedCall>) -> Result<Self> {
        let manifest = load_manifest(fixtures_root)?;
        let base_dir = if fixtures_root.is_file() {
            fixtures_root.parent().unwrap_or(fixtures_root)
        } else {
            fixtures_root
        };

        let mut queues: HashMap<String, VecDeque<LoadedCall>> = HashMap::new();
        for call in calls {
            let (lines, stderr, manifest_exit) =
                load_fixture_entry(&manifest, base_dir, &call.fixture_id)?;
            let exit_code = call.exit_code.unwrap_or(manifest_exit);
            queues
                .entry(call.program)
                .or_default()
                .push_back(LoadedCall {
                    lines,
                    stderr,
                    exit_code,
                    on_spawn: call.on_spawn,
                });
        }

        Ok(Self {
            queues: Arc::new(Mutex::new(queues)),
            spawned: Arc::new(Mutex::new(Vec::new())),
            line_delay: Duration::ZERO,
            terminated_count: Arc::new(AtomicUsize::new(0)),
            next_pid: Arc::new(AtomicU32::new(20_000)),
        })
    }

    /// Sets an artificial delay before each stdout line is yielded.
    pub fn with_line_delay(mut self, d: Duration) -> Self {
        self.line_delay = d;
        self
    }

    /// Returns a snapshot of every [`CommandSpec`] spawned so far in call order.
    pub fn spawned(&self) -> Vec<CommandSpec> {
        self.spawned
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Returns how many times [`RunningProcess::terminate`] was invoked on spawned processes.
    pub fn terminated_count(&self) -> usize {
        self.terminated_count.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Executor for ScriptedExecutor {
    async fn spawn(&self, spec: &CommandSpec) -> Result<Box<dyn RunningProcess>> {
        let loaded = {
            let mut queues = self.queues.lock().map_err(|_| {
                MaestroError::new(
                    ErrorCode::Unknown,
                    "scripted executor queues mutex poisoned",
                )
            })?;
            let direct = queues.get_mut(&spec.program).and_then(VecDeque::pop_front);
            match direct {
                Some(call) => call,
                None => {
                    let basename = Path::new(&spec.program)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or(&spec.program);
                    queues
                        .get_mut(basename)
                        .and_then(VecDeque::pop_front)
                        .ok_or_else(|| {
                            MaestroError::new(
                                ErrorCode::Unknown,
                                format!(
                                    "no scripted call remaining for program '{}'",
                                    spec.program
                                ),
                            )
                        })?
                }
            }
        };

        if let Ok(mut spawned) = self.spawned.lock() {
            spawned.push(spec.clone());
        }

        if let Some(hook) = &loaded.on_spawn {
            hook(spec);
        }

        let pid = self.next_pid.fetch_add(1, Ordering::SeqCst);
        let pgid = i32::try_from(pid).unwrap_or(i32::MAX);

        Ok(Box::new(FakeProcess {
            pid,
            pgid,
            lines: VecDeque::from(loaded.lines),
            stderr: loaded.stderr,
            exit_code: loaded.exit_code,
            line_delay: self.line_delay,
            terminated: false,
            terminated_count: Arc::clone(&self.terminated_count),
        }))
    }
}
