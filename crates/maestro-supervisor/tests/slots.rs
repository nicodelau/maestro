use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use maestro_adapters::{AgyAdapter, ClaudeAdapter, CommandSpec};
use maestro_core::{
    AgentKind, Allowlist, ErrorCode, ExitStatusInfo, JobId, Outcome, Profile, ProfileGuard,
    ProjectId, Result, StepId,
};
use maestro_store::Store;
use maestro_supervisor::{
    AgyPermits, ClaudePermits, Executor, FakeExecutor, LlmPolicy, McpCatalog, ProcessSlots,
    RunningProcess, SlotLimits, StepRun, Supervisor, SupervisorConfig,
};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

fn fixtures_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures")
}

fn test_guard() -> ProfileGuard {
    let allowlist = Allowlist {
        profile: Profile::Personal,
        binaries: vec!["claude".to_owned(), "agy".to_owned()],
        mcp: vec![],
        repos: vec!["~/Projects/*".to_owned()],
        workflow_dirs: vec!["workflows/personal".to_owned()],
    };
    ProfileGuard::new(Profile::Personal, allowlist).unwrap()
}

struct TrackingExecutor {
    inner: FakeExecutor,
    active: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
}

impl TrackingExecutor {
    fn new(inner: FakeExecutor, active: Arc<AtomicUsize>, peak: Arc<AtomicUsize>) -> Self {
        Self {
            inner,
            active,
            peak,
        }
    }
}

#[async_trait]
impl Executor for TrackingExecutor {
    async fn spawn(&self, spec: &CommandSpec) -> Result<Box<dyn RunningProcess>> {
        let proc = self.inner.spawn(spec).await?;
        let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        Ok(Box::new(TrackingProcess {
            inner: proc,
            active: Arc::clone(&self.active),
            decremented: false,
        }))
    }
}

struct TrackingProcess {
    inner: Box<dyn RunningProcess>,
    active: Arc<AtomicUsize>,
    decremented: bool,
}

impl TrackingProcess {
    fn mark_done(&mut self) {
        if !self.decremented {
            self.decremented = true;
            self.active.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

impl Drop for TrackingProcess {
    fn drop(&mut self) {
        self.mark_done();
    }
}

#[async_trait]
impl RunningProcess for TrackingProcess {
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
        self.mark_done();
        info
    }

    async fn terminate(&mut self, grace: Duration) -> ExitStatusInfo {
        let info = self.inner.terminate(grace).await;
        self.mark_done();
        info
    }

    fn stderr_tail(&self) -> String {
        self.inner.stderr_tail()
    }
}

fn fresh_supervisor(
    exec: Arc<dyn Executor>,
    store: Arc<Store>,
    state_dir: &Path,
    slots: Arc<ProcessSlots>,
) -> Supervisor {
    Supervisor::new(
        exec,
        store.clone(),
        store,
        test_guard(),
        Arc::new(AgyPermits::new(3, 2).unwrap()),
        Arc::new(ClaudePermits::new(1).unwrap()),
        McpCatalog::empty(),
        state_dir.to_path_buf(),
        SupervisorConfig::default(),
    )
    .with_slots(slots)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slots_cap_agy_profile_across_two_supervisors() {
    let dir = TempDir::new().unwrap();
    let lock_dir = dir.path().join("locks");
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());

    // Two distinct ProcessSlots instances simulating two independent supervisors/processes.
    let slots_a = Arc::new(ProcessSlots::open(&lock_dir, SlotLimits::default()).unwrap());
    let slots_b = Arc::new(ProcessSlots::open(&lock_dir, SlotLimits::default()).unwrap());

    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));

    let runs = [
        ("agy/concurrent-1", "proj-a", Arc::clone(&slots_a)),
        ("agy/concurrent-2", "proj-b", Arc::clone(&slots_a)),
        ("agy/concurrent-3", "proj-c", Arc::clone(&slots_b)),
        ("agy/concurrent-1", "proj-d", Arc::clone(&slots_b)),
        ("agy/concurrent-2", "proj-e", Arc::clone(&slots_a)),
    ];

    let mut handles = Vec::new();
    for (idx, (fixture_id, proj, slots)) in runs.into_iter().enumerate() {
        let fake = FakeExecutor::from_manifest(&fixtures_root(), fixture_id)
            .unwrap()
            .with_line_delay(Duration::from_millis(60));
        let exec = Arc::new(TrackingExecutor::new(
            fake,
            Arc::clone(&active),
            Arc::clone(&peak),
        ));
        let sup = fresh_supervisor(exec, store.clone(), dir.path(), slots);
        let req = StepRun {
            project: ProjectId::new(proj).unwrap(),
            job: JobId::new(format!("job-slot-{idx}")).unwrap(),
            step: StepId::new("step-1").unwrap(),
            adapter: Arc::new(AgyAdapter),
            prompt: "work".to_owned(),
            model_slug: "gemini-4-hydrogen-medium".to_owned(),
            resume: None,
            mcp_servers: vec![],
            timeout: Duration::from_secs(30),
            cwd: dir.path().to_path_buf(),
            repos: vec![],
        };
        handles.push(tokio::spawn(async move {
            sup.run_step_with(req, LlmPolicy::default(), CancellationToken::new())
                .await
        }));
    }

    for h in handles {
        let report = h.await.unwrap();
        assert!(
            report.result.is_success(),
            "expected success, got {:?}",
            report.result.outcome
        );
    }

    assert_eq!(peak.load(Ordering::SeqCst), 3);
    assert_eq!(active.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slots_cap_agy_project_at_two_and_claude_at_one() {
    let dir = TempDir::new().unwrap();
    let lock_dir = dir.path().join("locks");
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());

    let slots_a = Arc::new(ProcessSlots::open(&lock_dir, SlotLimits::default()).unwrap());
    let slots_b = Arc::new(ProcessSlots::open(&lock_dir, SlotLimits::default()).unwrap());

    // 1. agy project cap = 2 across two independent supervisors.
    let agy_active = Arc::new(AtomicUsize::new(0));
    let agy_peak = Arc::new(AtomicUsize::new(0));
    let mut agy_handles = Vec::new();
    for idx in 0..4 {
        let slots = if idx % 2 == 0 {
            Arc::clone(&slots_a)
        } else {
            Arc::clone(&slots_b)
        };
        let fake = FakeExecutor::from_manifest(&fixtures_root(), "agy/concurrent-1")
            .unwrap()
            .with_line_delay(Duration::from_millis(60));
        let exec = Arc::new(TrackingExecutor::new(
            fake,
            Arc::clone(&agy_active),
            Arc::clone(&agy_peak),
        ));
        let sup = fresh_supervisor(exec, store.clone(), dir.path(), slots);
        let req = StepRun {
            project: ProjectId::new("same-project").unwrap(),
            job: JobId::new(format!("job-proj-{idx}")).unwrap(),
            step: StepId::new("step-1").unwrap(),
            adapter: Arc::new(AgyAdapter),
            prompt: "work".to_owned(),
            model_slug: "gemini-4-hydrogen-medium".to_owned(),
            resume: None,
            mcp_servers: vec![],
            timeout: Duration::from_secs(30),
            cwd: dir.path().to_path_buf(),
            repos: vec![],
        };
        agy_handles.push(tokio::spawn(async move {
            sup.run_step_with(req, LlmPolicy::default(), CancellationToken::new())
                .await
        }));
    }
    for h in agy_handles {
        assert!(h.await.unwrap().result.is_success());
    }
    assert_eq!(agy_peak.load(Ordering::SeqCst), 2);
    assert_eq!(agy_active.load(Ordering::SeqCst), 0);

    // 2. claude profile cap = 1 across two independent supervisors.
    let claude_active = Arc::new(AtomicUsize::new(0));
    let claude_peak = Arc::new(AtomicUsize::new(0));
    let mut claude_handles = Vec::new();
    for idx in 0..3 {
        let slots = if idx % 2 == 0 {
            Arc::clone(&slots_a)
        } else {
            Arc::clone(&slots_b)
        };
        let fake = FakeExecutor::from_manifest(&fixtures_root(), "claude/ok")
            .unwrap()
            .with_line_delay(Duration::from_millis(25));
        let exec = Arc::new(TrackingExecutor::new(
            fake,
            Arc::clone(&claude_active),
            Arc::clone(&claude_peak),
        ));
        let sup = fresh_supervisor(exec, store.clone(), dir.path(), slots);
        let req = StepRun {
            project: ProjectId::new(format!("proj-claude-{idx}")).unwrap(),
            job: JobId::new(format!("job-claude-{idx}")).unwrap(),
            step: StepId::new("step-1").unwrap(),
            adapter: Arc::new(ClaudeAdapter),
            prompt: "hello".to_owned(),
            model_slug: "claude-opus-5-5".to_owned(),
            resume: None,
            mcp_servers: vec![],
            timeout: Duration::from_secs(30),
            cwd: dir.path().to_path_buf(),
            repos: vec![],
        };
        claude_handles.push(tokio::spawn(async move {
            sup.run_step_with(req, LlmPolicy::default(), CancellationToken::new())
                .await
        }));
    }
    for h in claude_handles {
        assert!(h.await.unwrap().result.is_success());
    }
    assert_eq!(claude_peak.load(Ordering::SeqCst), 1);
    assert_eq!(claude_active.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn slots_released_on_drop_cancel_and_failure() {
    let dir = TempDir::new().unwrap();
    let lock_dir = dir.path().join("locks");
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let limits = SlotLimits {
        agy_profile: 1,
        agy_project: 1,
        claude_profile: 1,
    };
    let slots1 = Arc::new(ProcessSlots::open(&lock_dir, limits).unwrap());
    let slots2 = Arc::new(ProcessSlots::open(&lock_dir, limits).unwrap());
    let project = ProjectId::new("proj-release").unwrap();

    // 1. Released on Drop.
    let guard = slots1
        .acquire(AgentKind::Agy, &project, &CancellationToken::new())
        .await
        .unwrap();
    let busy_tok = CancellationToken::new();
    let busy_cancel = busy_tok.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(40)).await;
        busy_cancel.cancel();
    });
    let busy_err = slots2
        .acquire(AgentKind::Agy, &project, &busy_tok)
        .await
        .unwrap_err();
    assert_eq!(busy_err.code, ErrorCode::Cancelled);

    drop(guard);
    let reacquired = slots2
        .acquire(AgentKind::Agy, &project, &CancellationToken::new())
        .await
        .unwrap();
    drop(reacquired);

    // 2. Released on Cancel.
    let exec_cancel = Arc::new(
        FakeExecutor::from_manifest(&fixtures_root(), "agy/concurrent-1")
            .unwrap()
            .with_line_delay(Duration::from_secs(5)),
    );
    let sup_cancel = fresh_supervisor(exec_cancel, store.clone(), dir.path(), Arc::clone(&slots1));
    let cancel_tok = CancellationToken::new();
    let trigger = cancel_tok.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        trigger.cancel();
    });
    let cancelled_report = sup_cancel
        .run_step_with(
            StepRun {
                project: project.clone(),
                job: JobId::new("job-slot-cancel").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(AgyAdapter),
                prompt: "hi".to_owned(),
                model_slug: "gemini-4-hydrogen-medium".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
                repos: vec![],
            },
            LlmPolicy::default(),
            cancel_tok,
        )
        .await;
    assert_eq!(
        cancelled_report.result.outcome,
        Outcome::Failure(ErrorCode::Cancelled)
    );
    let after_cancel = slots2
        .acquire(AgentKind::Agy, &project, &CancellationToken::new())
        .await
        .unwrap();
    drop(after_cancel);

    // 3. Released on Failure (agy/badmodel).
    let exec_fail =
        Arc::new(FakeExecutor::from_manifest(&fixtures_root(), "agy/badmodel").unwrap());
    let sup_fail = fresh_supervisor(exec_fail, store, dir.path(), Arc::clone(&slots1));
    let fail_report = sup_fail
        .run_step_with(
            StepRun {
                project: project.clone(),
                job: JobId::new("job-slot-fail").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(AgyAdapter),
                prompt: "hi".to_owned(),
                model_slug: "gemini-4-nope".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
                repos: vec![],
            },
            LlmPolicy::default(),
            CancellationToken::new(),
        )
        .await;
    assert_eq!(
        fail_report.result.outcome,
        Outcome::Failure(ErrorCode::AdapterUnsupported)
    );
    let after_fail = slots2
        .acquire(AgentKind::Agy, &project, &CancellationToken::new())
        .await
        .unwrap();
    drop(after_fail);
}

#[tokio::test]
async fn cancel_while_waiting_slot_spawns_nothing() {
    let dir = TempDir::new().unwrap();
    let lock_dir = dir.path().join("locks");
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());

    let slots_holder = Arc::new(ProcessSlots::open(&lock_dir, SlotLimits::default()).unwrap());
    let slots_waiter = Arc::new(ProcessSlots::open(&lock_dir, SlotLimits::default()).unwrap());
    let project = ProjectId::new("proj-wait-cancel").unwrap();

    // Occupy the single Claude profile slot from another holder.
    let _held = slots_holder
        .acquire(AgentKind::Claude, &project, &CancellationToken::new())
        .await
        .unwrap();

    let exec = Arc::new(FakeExecutor::from_manifest(&fixtures_root(), "claude/ok").unwrap());
    let sup = fresh_supervisor(exec.clone(), store, dir.path(), slots_waiter);

    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        trigger.cancel();
    });

    let report = sup
        .run_step_with(
            StepRun {
                project,
                job: JobId::new("job-wait-cancel").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(ClaudeAdapter),
                prompt: "never spawned".to_owned(),
                model_slug: "claude-opus-5-5".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
                repos: vec![],
            },
            LlmPolicy::default(),
            cancel,
        )
        .await;

    assert_eq!(
        report.result.outcome,
        Outcome::Failure(ErrorCode::Cancelled)
    );
    assert!(report.result.exit.cancelled);
    assert_eq!(exec.spawn_count(), 0);
}
