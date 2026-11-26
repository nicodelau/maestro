use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use maestro_adapters::CommandSpec;
use maestro_core::{
    ErrorCode, Event, EventEnvelope, EventSink, ExitStatusInfo, JobId, JobStatus, MaestroError,
    Notifier, NotifyEvent, Profile, ProfileGuard, ProjectConfig, Result,
};
use maestro_engine::JobDeps;
use maestro_notify::{HttpTransport, NtfyNotifier, UreqTransport};
use maestro_router::Dispatcher;
use maestro_store::{JobRow, Store};
use maestro_supervisor::{
    AgyPermits, ClaudePermits, EnvPolicy, Executor, McpCatalog, ProcessGroupRegistry, ProcessSlots,
    RealExecutor, RunningProcess, SlotLimits, Supervisor, SupervisorConfig,
};
use nix::sys::signal::Signal;

use crate::config_loader::LoadedProfile;
use crate::paths::ConfigPaths;

/// Heartbeat interval emitted by the foreground runner while a job is live (§7.6).
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);

/// Heartbeat staleness threshold beyond which a live job is marked `blocked` (§7.6).
pub const STALE_AFTER_MS: i64 = 30_000;

/// Builds the real executor for LLM agents, preserving login environment (`EnvPolicy::Inherit`).
pub fn build_agent_executor() -> RealExecutor {
    RealExecutor::new().with_env(EnvPolicy::Inherit)
}

/// Builds the real executor for deterministic `run:` shell steps (`EnvPolicy::Minimal`).
pub fn build_shell_executor(job: &JobId, artifacts_dir: &Path) -> RealExecutor {
    RealExecutor::new().with_env(EnvPolicy::Minimal {
        extra: vec![
            ("MAESTRO_JOB".to_owned(), job.as_str().to_owned()),
            (
                "MAESTRO_ARTIFACTS".to_owned(),
                artifacts_dir.to_string_lossy().into_owned(),
            ),
        ],
    })
}

/// Tracks process groups spawned by this runner so second signals can `SIGKILL` owned groups
/// and exit checks can verify no owned process groups remain active (§7.4, §7.5).
#[derive(Debug, Clone, Default)]
pub struct ActiveGroups {
    pgids: Arc<Mutex<HashSet<i32>>>,
    registries: Arc<Mutex<Vec<ProcessGroupRegistry>>>,
}

impl ActiveGroups {
    pub fn new() -> Self {
        Self::default()
    }

    /// Wraps a [`RealExecutor`] so every spawned child pgid is tracked and only signaled through
    /// its owning [`ProcessGroupRegistry`].
    pub fn wrap_real_executor(&self, exec: RealExecutor) -> Arc<dyn Executor> {
        if let Ok(mut regs) = self.registries.lock() {
            regs.push(exec.registry().clone());
        }
        Arc::new(TrackedExecutor {
            inner: exec,
            pgids: Arc::clone(&self.pgids),
        })
    }

    /// Returns `true` when no spawned child process groups remain active.
    pub fn is_empty(&self) -> bool {
        self.pgids.lock().map(|set| set.is_empty()).unwrap_or(true)
    }

    /// Sends `SIGKILL` to every currently tracked process group owned by this runner.
    pub fn force_kill_all(&self) {
        let snapshot: Vec<i32> = self
            .pgids
            .lock()
            .map(|set| set.iter().copied().collect())
            .unwrap_or_default();
        let registries: Vec<ProcessGroupRegistry> = self
            .registries
            .lock()
            .map(|regs| regs.clone())
            .unwrap_or_default();

        for pgid in snapshot {
            for reg in &registries {
                if reg.is_owned(pgid) {
                    let _ = reg.signal_group(pgid, Signal::SIGKILL);
                }
            }
        }
    }
}

struct TrackedExecutor {
    inner: RealExecutor,
    pgids: Arc<Mutex<HashSet<i32>>>,
}

#[async_trait]
impl Executor for TrackedExecutor {
    async fn spawn(&self, spec: &CommandSpec) -> Result<Box<dyn RunningProcess>> {
        let proc = self.inner.spawn(spec).await?;
        let pgid = proc.pgid();
        if pgid > 0 {
            if let Ok(mut set) = self.pgids.lock() {
                set.insert(pgid);
            }
        }
        Ok(Box::new(TrackedProcess {
            inner: proc,
            pgid,
            pgids: Arc::clone(&self.pgids),
        }))
    }
}

struct TrackedProcess {
    inner: Box<dyn RunningProcess>,
    pgid: i32,
    pgids: Arc<Mutex<HashSet<i32>>>,
}

impl TrackedProcess {
    fn unregister(&self) {
        if let Ok(mut set) = self.pgids.lock() {
            set.remove(&self.pgid);
        }
    }
}

impl Drop for TrackedProcess {
    fn drop(&mut self) {
        self.unregister();
    }
}

#[async_trait]
impl RunningProcess for TrackedProcess {
    fn pid(&self) -> u32 {
        self.inner.pid()
    }

    fn pgid(&self) -> i32 {
        self.inner.pgid()
    }

    async fn next_stdout_line(&mut self) -> Option<String> {
        self.inner.next_stdout_line().await
    }

    async fn wait(&mut self) -> ExitStatusInfo {
        let info = self.inner.wait().await;
        self.unregister();
        info
    }

    async fn terminate(&mut self, grace: Duration) -> ExitStatusInfo {
        let info = self.inner.terminate(grace).await;
        self.unregister();
        info
    }

    fn stderr_tail(&self) -> String {
        self.inner.stderr_tail()
    }
}

/// Injectable execution backends for a single job run.
pub struct JobBackends {
    pub agent_executor: Arc<dyn Executor>,
    pub shell_executor: Arc<dyn Executor>,
    pub transport: Arc<dyn HttpTransport>,
    pub active_groups: ActiveGroups,
}

impl JobBackends {
    /// Builds production backends: real executors (`Inherit` for agents, `Minimal` for shell)
    /// and `UreqTransport` for ntfy.
    pub fn real(job: &JobId, artifacts_dir: &Path) -> Self {
        let active_groups = ActiveGroups::new();
        let agent = build_agent_executor();
        let shell = build_shell_executor(job, artifacts_dir);
        let agent_executor = active_groups.wrap_real_executor(agent);
        let shell_executor = active_groups.wrap_real_executor(shell);
        Self {
            agent_executor,
            shell_executor,
            transport: Arc::new(UreqTransport::new()),
            active_groups,
        }
    }
}

/// Result of constructing the runtime [`Notifier`] for `maestro run`.
pub struct NotifierBuild {
    pub notifier: Arc<dyn Notifier>,
    pub config_warning: Option<MaestroError>,
}

struct ConfigInvalidNotifier {
    err: MaestroError,
}

impl Notifier for ConfigInvalidNotifier {
    fn notify(&self, _ev: &NotifyEvent) -> Result<()> {
        Err(self.err.clone())
    }
}

/// Sanitizes error strings so an ntfy topic can never leak into warnings, logs, or stderr.
pub fn redact_topic(message: &str, topic: &str) -> String {
    if topic.is_empty() {
        message.to_owned()
    } else {
        message.replace(topic, "***")
    }
}

struct SafeNtfyNotifier {
    inner: NtfyNotifier,
    topic: String,
}

impl Notifier for SafeNtfyNotifier {
    fn notify(&self, ev: &NotifyEvent) -> Result<()> {
        self.inner
            .notify(ev)
            .map_err(|err| MaestroError::new(err.code, redact_topic(&err.message, &self.topic)))
    }
}

/// Loads `notify.toml` for `profile` and builds a [`Notifier`].
///
/// If `notify.toml` fails validation (for example overly open permissions), returns a failing
/// notifier that sends nothing along with the [`MaestroError`] to log as a `Warning` (§6).
pub fn build_run_notifier(
    paths: &ConfigPaths,
    profile: Profile,
    transport: Arc<dyn HttpTransport>,
) -> NotifierBuild {
    match maestro_notify::load_or_init(&paths.config_root, profile) {
        Ok(cfg) => {
            let topic = cfg.topic.clone();
            let inner = NtfyNotifier::new(cfg, transport);
            NotifierBuild {
                notifier: Arc::new(SafeNtfyNotifier { inner, topic }),
                config_warning: None,
            }
        }
        Err(err) => NotifierBuild {
            notifier: Arc::new(ConfigInvalidNotifier { err: err.clone() }),
            config_warning: Some(err),
        },
    }
}

/// Wires [`Supervisor`], [`ProcessSlots`], [`Dispatcher`], and [`JobDeps`] for a job execution.
pub fn build_job_deps(
    loaded: &LoadedProfile,
    project: &ProjectConfig,
    guard: &ProfileGuard,
    paths: &ConfigPaths,
    store: Arc<Store>,
    backends: &JobBackends,
    notifier: Arc<dyn Notifier>,
) -> Result<JobDeps> {
    let agy_profile = loaded.profile.agy.max_procs;
    let agy_project = project
        .router_max_agy_per_project()?
        .unwrap_or(loaded.profile.agy.max_agy_per_project)
        .min(agy_profile);
    let claude_profile = loaded.profile.claude.max_procs;

    let limits = SlotLimits {
        agy_profile,
        agy_project,
        claude_profile,
    };
    let slots = Arc::new(ProcessSlots::open(&paths.state_root.join("locks"), limits)?);
    let agy_permits = Arc::new(AgyPermits::new(agy_profile, agy_project)?);
    let claude_permits = Arc::new(ClaudePermits::new(claude_profile)?);
    let mcp_catalog = McpCatalog::load_or_empty(&paths.mcp_json())?;

    let sup_cfg = SupervisorConfig {
        grace: Duration::from_secs(5),
        agy_print_timeout_grace: Duration::from_secs(u64::from(
            loaded.profile.agy.print_timeout_grace_secs,
        )),
    };

    let supervisor = Arc::new(
        Supervisor::new(
            Arc::clone(&backends.agent_executor),
            store.clone(),
            store.clone(),
            guard.clone(),
            agy_permits,
            claude_permits,
            mcp_catalog,
            paths.state_root.clone(),
            sup_cfg,
        )
        .with_slots(slots),
    );

    let dispatcher = Arc::new(Dispatcher::new(
        loaded.router.clone(),
        supervisor,
        Arc::clone(&notifier),
        store.clone(),
        loaded.profile.name,
    ));

    Ok(JobDeps {
        sink: store.clone(),
        shell: Arc::clone(&backends.shell_executor),
        roles: dispatcher,
        controls: store.clone(),
        idempotency: store,
        notifier,
    })
}

/// Marks live jobs whose heartbeat is older than `stale_after_ms` as `blocked` with a
/// `"runner lost"` warning, without sending any OS signals (§6, §7.4, §7.6).
pub fn recover_stale_jobs(store: &Store, now_ms: i64, stale_after_ms: i64) -> Result<Vec<JobRow>> {
    let stale = store.stale_jobs(now_ms, stale_after_ms)?;
    let profile = store.profile();
    let mut recovered = Vec::new();

    for row in stale {
        let transitioned = match row.status {
            JobStatus::Queued => {
                let to_running = store.append(EventEnvelope {
                    seq: None,
                    ts_ms: now_ms,
                    profile,
                    project: row.project.clone(),
                    job: Some(row.job.clone()),
                    step: None,
                    event: Event::JobStatusChanged {
                        from: JobStatus::Queued,
                        to: JobStatus::Running,
                    },
                });
                if to_running.is_ok() {
                    store
                        .append(EventEnvelope {
                            seq: None,
                            ts_ms: now_ms,
                            profile,
                            project: row.project.clone(),
                            job: Some(row.job.clone()),
                            step: None,
                            event: Event::JobStatusChanged {
                                from: JobStatus::Running,
                                to: JobStatus::Blocked,
                            },
                        })
                        .is_ok()
                } else {
                    false
                }
            }
            JobStatus::Running | JobStatus::WaitingApproval | JobStatus::Verifying => store
                .append(EventEnvelope {
                    seq: None,
                    ts_ms: now_ms,
                    profile,
                    project: row.project.clone(),
                    job: Some(row.job.clone()),
                    step: None,
                    event: Event::JobStatusChanged {
                        from: row.status,
                        to: JobStatus::Blocked,
                    },
                })
                .is_ok(),
            JobStatus::Done | JobStatus::Blocked | JobStatus::Cancelled => false,
        };

        if transitioned {
            let _ = store.append(EventEnvelope {
                seq: None,
                ts_ms: now_ms,
                profile,
                project: row.project.clone(),
                job: Some(row.job.clone()),
                step: None,
                event: Event::Warning {
                    code: ErrorCode::Unknown,
                    message: format!(
                        "runner lost for job '{}' (stale heartbeat > {}s)",
                        row.job,
                        stale_after_ms / 1_000
                    ),
                },
            });
            recovered.push(row);
        }
    }

    Ok(recovered)
}
