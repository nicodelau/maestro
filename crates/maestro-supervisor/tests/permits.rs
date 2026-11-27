use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use maestro_adapters::{AgyAdapter, ClaudeAdapter, CommandSpec};
use maestro_core::{
    Allowlist, ErrorCode, ExitStatusInfo, JobId, Outcome, Profile, ProfileGuard, ProjectId, Result,
    StepId,
};
use maestro_store::Store;
use maestro_supervisor::{
    AgyPermits, ClaudePermits, Executor, FakeExecutor, McpCatalog, RunningProcess, StepRun,
    Supervisor, SupervisorConfig,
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

#[tokio::test(start_paused = true)]
async fn agy_permits_cap_profile_at_max_procs() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let agy_permits = Arc::new(AgyPermits::new(3, 2).unwrap());
    let claude_permits = Arc::new(ClaudePermits::new(1).unwrap());

    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));

    let fixtures = [
        ("agy/concurrent-1", "gemini-4-hydrogen-medium", "proj-a"),
        ("agy/concurrent-2", "gemini-4-hydrogen-medium", "proj-b"),
        ("agy/concurrent-3", "gemini-4-hydrogen-medium", "proj-c"),
        (
            "agy/hydrogen-medium-ok",
            "gemini-4-hydrogen-medium",
            "proj-d",
        ),
        ("agy/neon-xhigh-ok", "gemini-4-neon-xhigh", "proj-e"),
    ];

    let mut handles = Vec::new();
    for (idx, (fixture_id, model, proj)) in fixtures.iter().enumerate() {
        let fake = FakeExecutor::from_manifest(&fixtures_root(), fixture_id)
            .unwrap()
            .with_line_delay(Duration::from_millis(50));
        let exec = Arc::new(TrackingExecutor::new(
            fake,
            Arc::clone(&active),
            Arc::clone(&peak),
        ));
        let sup = Supervisor::new(
            exec,
            store.clone(),
            store.clone(),
            test_guard(),
            Arc::clone(&agy_permits),
            Arc::clone(&claude_permits),
            McpCatalog::from_servers(BTreeMap::new()),
            dir.path().to_path_buf(),
            SupervisorConfig::default(),
        );
        let req = StepRun {
            project: ProjectId::new(*proj).unwrap(),
            job: JobId::new(format!("job-{idx}")).unwrap(),
            step: StepId::new("step-1").unwrap(),
            adapter: Arc::new(AgyAdapter),
            prompt: "hello".to_owned(),
            model_slug: (*model).to_owned(),
            resume: None,
            mcp_servers: vec![],
            timeout: Duration::from_secs(30),
            cwd: dir.path().to_path_buf(),
            repos: vec![],
        };
        handles.push(tokio::spawn(async move {
            sup.run_step(req, CancellationToken::new()).await
        }));
    }

    for h in handles {
        let res = h.await.unwrap();
        assert!(res.is_success(), "expected success, got {:?}", res.outcome);
    }

    assert_eq!(peak.load(Ordering::SeqCst), 3);
    assert_eq!(agy_permits.in_use(), 0);
}

#[tokio::test(start_paused = true)]
async fn agy_permits_cap_project_at_max_agy_per_project() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let agy_permits = Arc::new(AgyPermits::new(3, 2).unwrap());
    let claude_permits = Arc::new(ClaudePermits::new(1).unwrap());

    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));

    let mut handles = Vec::new();
    for idx in 0..3 {
        let fake = FakeExecutor::from_manifest(&fixtures_root(), "agy/concurrent-1")
            .unwrap()
            .with_line_delay(Duration::from_millis(50));
        let exec = Arc::new(TrackingExecutor::new(
            fake,
            Arc::clone(&active),
            Arc::clone(&peak),
        ));
        let sup = Supervisor::new(
            exec,
            store.clone(),
            store.clone(),
            test_guard(),
            Arc::clone(&agy_permits),
            Arc::clone(&claude_permits),
            McpCatalog::from_servers(BTreeMap::new()),
            dir.path().to_path_buf(),
            SupervisorConfig::default(),
        );
        let req = StepRun {
            project: ProjectId::new("same-project").unwrap(),
            job: JobId::new(format!("job-{idx}")).unwrap(),
            step: StepId::new("step-1").unwrap(),
            adapter: Arc::new(AgyAdapter),
            prompt: "hello".to_owned(),
            model_slug: "gemini-4-hydrogen-medium".to_owned(),
            resume: None,
            mcp_servers: vec![],
            timeout: Duration::from_secs(30),
            cwd: dir.path().to_path_buf(),
            repos: vec![],
        };
        handles.push(tokio::spawn(async move {
            sup.run_step(req, CancellationToken::new()).await
        }));
    }

    for h in handles {
        let res = h.await.unwrap();
        assert!(res.is_success());
    }

    assert_eq!(peak.load(Ordering::SeqCst), 2);
    assert_eq!(agy_permits.in_use(), 0);
}

#[tokio::test]
async fn permits_released_on_failure_timeout_and_cancel() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let agy_permits = Arc::new(AgyPermits::new(1, 1).unwrap());
    let claude_permits = Arc::new(ClaudePermits::new(1).unwrap());
    let project = ProjectId::new("proj-release").unwrap();

    // 1. Failure
    let exec_fail =
        Arc::new(FakeExecutor::from_manifest(&fixtures_root(), "agy/badmodel").unwrap());
    let sup_fail = Supervisor::new(
        exec_fail,
        store.clone(),
        store.clone(),
        test_guard(),
        Arc::clone(&agy_permits),
        Arc::clone(&claude_permits),
        McpCatalog::empty(),
        dir.path().to_path_buf(),
        SupervisorConfig::default(),
    );
    let res_fail = sup_fail
        .run_step(
            StepRun {
                project: project.clone(),
                job: JobId::new("j-fail").unwrap(),
                step: StepId::new("s1").unwrap(),
                adapter: Arc::new(AgyAdapter),
                prompt: "hi".to_owned(),
                model_slug: "gemini-4-nope".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(10),
                cwd: dir.path().to_path_buf(),
                repos: vec![],
            },
            CancellationToken::new(),
        )
        .await;
    assert_eq!(
        res_fail.outcome,
        Outcome::Failure(ErrorCode::AdapterUnsupported)
    );
    assert_eq!(agy_permits.in_use(), 0);

    // 2. Timeout
    let exec_to = Arc::new(
        FakeExecutor::from_manifest(&fixtures_root(), "agy/concurrent-1")
            .unwrap()
            .with_line_delay(Duration::from_millis(100)),
    );
    let sup_to = Supervisor::new(
        exec_to,
        store.clone(),
        store.clone(),
        test_guard(),
        Arc::clone(&agy_permits),
        Arc::clone(&claude_permits),
        McpCatalog::empty(),
        dir.path().to_path_buf(),
        SupervisorConfig {
            grace: Duration::from_millis(10),
            agy_print_timeout_grace: Duration::from_millis(10),
        },
    );
    let res_to = sup_to
        .run_step(
            StepRun {
                project: project.clone(),
                job: JobId::new("j-to").unwrap(),
                step: StepId::new("s1").unwrap(),
                adapter: Arc::new(AgyAdapter),
                prompt: "hi".to_owned(),
                model_slug: "gemini-4-hydrogen-medium".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_millis(20),
                cwd: dir.path().to_path_buf(),
                repos: vec![],
            },
            CancellationToken::new(),
        )
        .await;
    assert_eq!(res_to.outcome, Outcome::Failure(ErrorCode::Timeout));
    assert_eq!(agy_permits.in_use(), 0);

    // 3. Cancel
    let exec_cancel = Arc::new(
        FakeExecutor::from_manifest(&fixtures_root(), "agy/concurrent-1")
            .unwrap()
            .with_line_delay(Duration::from_secs(5)),
    );
    let sup_cancel = Supervisor::new(
        exec_cancel,
        store.clone(),
        store.clone(),
        test_guard(),
        Arc::clone(&agy_permits),
        Arc::clone(&claude_permits),
        McpCatalog::empty(),
        dir.path().to_path_buf(),
        SupervisorConfig::default(),
    );
    let token = CancellationToken::new();
    let cancel_trigger = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        cancel_trigger.cancel();
    });
    let res_cancel = sup_cancel
        .run_step(
            StepRun {
                project: project.clone(),
                job: JobId::new("j-cancel").unwrap(),
                step: StepId::new("s1").unwrap(),
                adapter: Arc::new(AgyAdapter),
                prompt: "hi".to_owned(),
                model_slug: "gemini-4-hydrogen-medium".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
                repos: vec![],
            },
            token,
        )
        .await;
    assert_eq!(res_cancel.outcome, Outcome::Failure(ErrorCode::Cancelled));
    assert_eq!(agy_permits.in_use(), 0);
}

#[tokio::test(start_paused = true)]
async fn claude_permits_serialize_llm_steps() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let agy_permits = Arc::new(AgyPermits::new(3, 2).unwrap());
    let claude_permits = Arc::new(ClaudePermits::new(1).unwrap());

    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));

    let mut handles = Vec::new();
    for idx in 0..3 {
        let fake = FakeExecutor::from_manifest(&fixtures_root(), "claude/ok")
            .unwrap()
            .with_line_delay(Duration::from_millis(30));
        let exec = Arc::new(TrackingExecutor::new(
            fake,
            Arc::clone(&active),
            Arc::clone(&peak),
        ));
        let sup = Supervisor::new(
            exec,
            store.clone(),
            store.clone(),
            test_guard(),
            Arc::clone(&agy_permits),
            Arc::clone(&claude_permits),
            McpCatalog::empty(),
            dir.path().to_path_buf(),
            SupervisorConfig::default(),
        );
        let req = StepRun {
            project: ProjectId::new("proj-claude").unwrap(),
            job: JobId::new(format!("job-c-{idx}")).unwrap(),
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
        handles.push(tokio::spawn(async move {
            sup.run_step(req, CancellationToken::new()).await
        }));
    }

    for h in handles {
        let res = h.await.unwrap();
        assert!(res.is_success());
    }

    assert_eq!(peak.load(Ordering::SeqCst), 1);
    assert_eq!(claude_permits.in_use(), 0);
}
