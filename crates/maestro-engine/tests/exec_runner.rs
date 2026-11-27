use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use maestro_core::{
    approval_id, AgentKind, Allowlist, Control, ControlOrigin, ControlQueue, ControlRow, ErrorCode,
    Event, EventEnvelope, EventSink, ExecutionResult, ExitStatusInfo, IdempotencyLedger,
    IdempotencyState, JobId, JobStatus, MaestroError, Notifier, NotifyEvent, NotifyKind, Outcome,
    Profile, ProfileGuard, ProjectConfig, ProjectId, Result, RoleBackend, RoleReport, RoleRequest,
    SkipReason, StepId, TokenUsage,
};
use maestro_engine::{
    load_workflow, parse_and_validate, preflight, run_job, JobDeps, JobEnv, RunInputs,
    ValidationContext,
};
use maestro_supervisor::{EnvPolicy, Executor, FakeExecutor, RealExecutor};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct MemSink {
    events: Mutex<Vec<EventEnvelope>>,
}

impl MemSink {
    fn events(&self) -> Vec<EventEnvelope> {
        self.events.lock().unwrap().clone()
    }
}

impl EventSink for MemSink {
    fn append(&self, mut e: EventEnvelope) -> Result<i64> {
        let mut guard = self.events.lock().unwrap();
        let seq = i64::try_from(guard.len() + 1).unwrap_or(i64::MAX);
        e.seq = Some(seq);
        guard.push(e);
        Ok(seq)
    }
}

struct FakeRoleBackend {
    responses: Mutex<VecDeque<RoleReport>>,
    requests: Mutex<Vec<RoleRequest>>,
}

impl FakeRoleBackend {
    fn new(reports: Vec<RoleReport>) -> Self {
        Self {
            responses: Mutex::new(VecDeque::from(reports)),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn requests(&self) -> Vec<RoleRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl RoleBackend for FakeRoleBackend {
    async fn run_role(&self, req: RoleRequest, _cancel: CancellationToken) -> RoleReport {
        self.requests.lock().unwrap().push(req);
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| ok_role_report("default"))
    }
}

struct SlowCancelRoleBackend {
    requests: Mutex<Vec<RoleRequest>>,
}

impl SlowCancelRoleBackend {
    fn new() -> Self {
        Self {
            requests: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl RoleBackend for SlowCancelRoleBackend {
    async fn run_role(&self, req: RoleRequest, cancel: CancellationToken) -> RoleReport {
        self.requests.lock().unwrap().push(req);
        cancel.cancelled().await;
        RoleReport {
            result: ExecutionResult {
                agent: AgentKind::Claude,
                outcome: Outcome::Failure(ErrorCode::Cancelled),
                exit: ExitStatusInfo::cancelled(),
                model_reported: Some("sonnet".to_owned()),
                external_session_id: None,
                permission_mode: None,
                response_text: None,
                usage: TokenUsage::default(),
                quota: None,
                permission_denials: Vec::new(),
                denied_tool_rules: Vec::new(),
                list_price_equivalent_usd: None,
                duration_ms: 10,
                stderr_tail: String::new(),
                error_detail: None,
            },
            agent: AgentKind::Claude,
            model_slug: "sonnet".to_owned(),
            turns: None,
            fell_back: false,
        }
    }
}

#[derive(Default)]
struct FakeControls {
    rows: Mutex<Vec<ControlRow>>,
    next_id: Mutex<i64>,
}

impl ControlQueue for FakeControls {
    fn enqueue(&self, job: &JobId, c: Control, origin: ControlOrigin) -> Result<i64> {
        let mut id_g = self.next_id.lock().unwrap();
        *id_g += 1;
        let id = *id_g;
        self.rows.lock().unwrap().push(ControlRow {
            id,
            job: job.clone(),
            control: c,
            origin,
        });
        Ok(id)
    }

    fn pending(&self, job: &JobId) -> Result<Vec<ControlRow>> {
        Ok(self
            .rows
            .lock()
            .unwrap()
            .iter()
            .filter(|r| &r.job == job)
            .cloned()
            .collect())
    }

    fn consume(&self, id: i64) -> Result<()> {
        self.rows.lock().unwrap().retain(|r| r.id != id);
        Ok(())
    }
}

#[derive(Default)]
struct FakeLedger {
    states: Mutex<HashMap<(ProjectId, String), IdempotencyState>>,
    completed: Mutex<Vec<String>>,
    restarted: Mutex<Vec<String>>,
}

impl FakeLedger {
    fn preset(&self, project: &ProjectId, key: &str, state: IdempotencyState) {
        self.states
            .lock()
            .unwrap()
            .insert((project.clone(), key.to_owned()), state);
    }
}

impl IdempotencyLedger for FakeLedger {
    fn begin(
        &self,
        project: &ProjectId,
        key: &str,
        _job: &JobId,
        _step: &StepId,
    ) -> Result<IdempotencyState> {
        let mut g = self.states.lock().unwrap();
        let st = g
            .get(&(project.clone(), key.to_owned()))
            .copied()
            .unwrap_or(IdempotencyState::Fresh);
        if st == IdempotencyState::Fresh {
            g.insert(
                (project.clone(), key.to_owned()),
                IdempotencyState::Uncertain,
            );
        }
        Ok(st)
    }

    fn restart(&self, project: &ProjectId, key: &str, _job: &JobId, _step: &StepId) -> Result<()> {
        self.restarted.lock().unwrap().push(key.to_owned());
        self.states.lock().unwrap().insert(
            (project.clone(), key.to_owned()),
            IdempotencyState::Uncertain,
        );
        Ok(())
    }

    fn complete(&self, project: &ProjectId, key: &str) -> Result<()> {
        self.completed.lock().unwrap().push(key.to_owned());
        self.states.lock().unwrap().insert(
            (project.clone(), key.to_owned()),
            IdempotencyState::AlreadyDone,
        );
        Ok(())
    }
}

#[derive(Default)]
struct FakeNotifier {
    sent: Mutex<Vec<NotifyEvent>>,
    fail_with: Mutex<Option<ErrorCode>>,
}

impl FakeNotifier {
    fn failing(code: ErrorCode) -> Self {
        Self {
            sent: Mutex::new(Vec::new()),
            fail_with: Mutex::new(Some(code)),
        }
    }

    fn sent(&self) -> Vec<NotifyEvent> {
        self.sent.lock().unwrap().clone()
    }
}

impl Notifier for FakeNotifier {
    fn notify(&self, ev: &NotifyEvent) -> Result<()> {
        if let Some(code) = *self.fail_with.lock().unwrap() {
            return Err(MaestroError::new(code, "simulated notify failure"));
        }
        self.sent.lock().unwrap().push(ev.clone());
        Ok(())
    }
}

fn ok_role_report(text: &str) -> RoleReport {
    RoleReport {
        result: ExecutionResult {
            agent: AgentKind::Claude,
            outcome: Outcome::Success,
            exit: ExitStatusInfo::exited(0),
            model_reported: Some("haiku".to_owned()),
            external_session_id: Some("sess-1".to_owned()),
            permission_mode: Some("default".to_owned()),
            response_text: Some(text.to_owned()),
            usage: TokenUsage {
                input: 10,
                output: 5,
                cache_read: 0,
                cache_creation: 0,
                thinking: 0,
                total: 15,
            },
            quota: None,
            permission_denials: Vec::new(),
            denied_tool_rules: Vec::new(),
            list_price_equivalent_usd: None,
            duration_ms: 50,
            stderr_tail: String::new(),
            error_detail: None,
        },
        agent: AgentKind::Claude,
        model_slug: "haiku".to_owned(),
        turns: Some(1),
        fell_back: false,
    }
}

fn fail_role_report(code: ErrorCode, denials: Vec<String>) -> RoleReport {
    RoleReport {
        result: ExecutionResult {
            agent: AgentKind::Claude,
            outcome: Outcome::Failure(code),
            exit: ExitStatusInfo::exited(1),
            model_reported: Some("haiku".to_owned()),
            external_session_id: Some("sess-denied".to_owned()),
            permission_mode: Some("default".to_owned()),
            response_text: None,
            usage: TokenUsage {
                input: 5,
                output: 0,
                cache_read: 0,
                cache_creation: 0,
                thinking: 0,
                total: 5,
            },
            quota: None,
            permission_denials: denials,
            denied_tool_rules: Vec::new(),
            list_price_equivalent_usd: None,
            duration_ms: 30,
            stderr_tail: String::new(),
            error_detail: None,
        },
        agent: AgentKind::Claude,
        model_slug: "haiku".to_owned(),
        turns: Some(1),
        fell_back: false,
    }
}

fn test_guard(repo_root: &Path) -> ProfileGuard {
    let allowlist = Allowlist {
        profile: Profile::Personal,
        binaries: vec![
            "claude".to_owned(),
            "agy".to_owned(),
            "git".to_owned(),
            "test".to_owned(),
            "cargo".to_owned(),
        ],
        mcp: vec!["context7".to_owned()],
        repos: vec![format!("{}/*", repo_root.parent().unwrap().display())],
        workflow_dirs: vec![
            "workflows/personal".to_owned(),
            "crates/maestro-engine/tests/fixtures/exec".to_owned(),
        ],
    };
    ProfileGuard::new(Profile::Personal, allowlist)
        .unwrap()
        .with_base_dir(repo_root)
}

fn test_env(repo_root: &Path, job_str: &str) -> JobEnv {
    let project = ProjectConfig {
        id: ProjectId::new("proj").unwrap(),
        name: "Test Proj".to_owned(),
        profile: Profile::Personal,
        repo: repo_root.to_string_lossy().into_owned(),
        default_branch: "main".to_owned(),
        workflows: vec![],
        router: None,
        mcp: vec![],
        budget: None,
        layout: "default".to_owned(),
        memory: None,
        notify: None,
        check: None,
    };
    JobEnv {
        profile: Profile::Personal,
        project,
        repo_root: repo_root.to_path_buf(),
        job: JobId::new(job_str).unwrap(),
        guard: test_guard(repo_root),
    }
}

fn parse_inline_plan(yaml: &str, repo_root: &Path) -> maestro_engine::RunPlan {
    let guard = test_guard(repo_root);
    let origin = repo_root.join("workflows/personal/inline.yaml");
    let ctx = ValidationContext {
        guard: &guard,
        allowed_dirs: &[repo_root.join("workflows/personal")],
    };
    let wf = parse_and_validate(yaml, &origin, &ctx).expect("inline workflow must validate");
    let (plan, _) = preflight(&wf, RunInputs::default(), &guard).expect("preflight must succeed");
    plan
}

fn init_git_repo(repo: &Path) {
    fs::create_dir_all(repo).unwrap();
    assert!(Command::new("git")
        .args(["init"])
        .current_dir(repo)
        .output()
        .unwrap()
        .status
        .success());
    assert!(Command::new("git")
        .args(["config", "user.email", "t@example.com"])
        .current_dir(repo)
        .output()
        .unwrap()
        .status
        .success());
    assert!(Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(repo)
        .output()
        .unwrap()
        .status
        .success());
    fs::write(repo.join("README.md"), "hi\n").unwrap();
    assert!(Command::new("git")
        .args(["add", "README.md"])
        .current_dir(repo)
        .output()
        .unwrap()
        .status
        .success());
    assert!(Command::new("git")
        .args(["commit", "-m", "init"])
        .current_dir(repo)
        .output()
        .unwrap()
        .status
        .success());
}

fn make_deps(
    shell: Arc<dyn Executor>,
    roles: Arc<dyn RoleBackend>,
) -> (
    JobDeps,
    Arc<MemSink>,
    Arc<FakeControls>,
    Arc<FakeLedger>,
    Arc<FakeNotifier>,
) {
    let sink = Arc::new(MemSink::default());
    let controls = Arc::new(FakeControls::default());
    let idempotency = Arc::new(FakeLedger::default());
    let notifier = Arc::new(FakeNotifier::default());
    let deps = JobDeps {
        sink: sink.clone(),
        shell,
        roles,
        controls: controls.clone(),
        idempotency: idempotency.clone(),
        notifier: notifier.clone(),
    };
    (deps, sink, controls, idempotency, notifier)
}

#[tokio::test]
async fn run_step_records_exit_out_artifact_and_log_lines() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    fs::write(repo.join("untracked.txt"), "x").unwrap();

    let yaml = r#"
name: run-test
profile: personal
steps:
  - id: status
    run: git status --short
    out: status.txt
"#;
    let plan = parse_inline_plan(yaml, &repo);
    let shell = Arc::new(RealExecutor::new().with_env(EnvPolicy::Minimal { extra: vec![] }));
    let roles = Arc::new(FakeRoleBackend::new(vec![]));
    let (deps, sink, _, _, _) = make_deps(shell, roles);

    let report = run_job(
        plan,
        test_env(&repo, "j-run-1"),
        deps,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(report.status, JobStatus::Done);

    let artifact = fs::read_to_string(repo.join(".maestro/j-run-1/status.txt")).unwrap();
    assert!(artifact.contains("untracked.txt"));

    let events = sink.events();
    assert!(events
        .iter()
        .any(|e| matches!(&e.event, Event::LogLine { agent: None, text } if text.contains("untracked.txt"))));
    assert!(events
        .iter()
        .any(|e| matches!(&e.event, Event::ArtifactWritten { rel_path, .. } if rel_path == ".maestro/j-run-1/status.txt")));
    assert!(events.iter().any(|e| matches!(
        &e.event,
        Event::StepFinished {
            outcome: Outcome::Success,
            exit_code: Some(0),
            detail: None,
        }
    )));
}

#[tokio::test]
async fn run_step_failure_blocks_job() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    let yaml = r#"
name: run-fail
profile: personal
steps:
  - id: check
    run: test -f missing.txt
"#;
    let plan = parse_inline_plan(yaml, &repo);
    let shell = Arc::new(FakeExecutor::from_lines(vec!["failed".into()], 1));
    let roles = Arc::new(FakeRoleBackend::new(vec![]));
    let (deps, _, _, _, _) = make_deps(shell, roles);

    let report = run_job(
        plan,
        test_env(&repo, "j-fail-1"),
        deps,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(report.status, JobStatus::Blocked);
    assert_eq!(report.failed_step, Some(StepId::new("check").unwrap()));
}

#[tokio::test]
async fn when_false_skips_with_step_skipped() {
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let guard = test_guard(&workspace_root);
    let path = workspace_root.join("crates/maestro-engine/tests/fixtures/exec/when.yaml");
    let ctx = ValidationContext {
        guard: &guard,
        allowed_dirs: &[],
    };
    let wf = load_workflow(&path, &ctx).unwrap();
    let (plan, _) = preflight(&wf, RunInputs::default(), &guard).unwrap();

    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    let shell = Arc::new(FakeExecutor::from_lines(vec!["ok".into()], 0));
    let roles = Arc::new(FakeRoleBackend::new(vec![]));
    let (deps, sink, _, _, _) = make_deps(shell.clone(), roles);

    let report = run_job(
        plan,
        test_env(&repo, "j-when-1"),
        deps,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(report.status, JobStatus::Done);
    assert_eq!(shell.spawn_count(), 1);
    assert!(sink.events().iter().any(|e| matches!(
        &e.event,
        Event::StepSkipped {
            reason: SkipReason::WhenFalse
        }
    )));
}

#[tokio::test]
async fn when_missing_field_blocks_workflow_invalid() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    let yaml = r#"
name: when-missing
profile: personal
steps:
  - id: first
    run: git status --short
  - id: second
    when: ${first.nonexistent_field} == true
    run: git status --short
"#;
    let plan = parse_inline_plan(yaml, &repo);
    let shell = Arc::new(FakeExecutor::from_lines(vec![], 0));
    let roles = Arc::new(FakeRoleBackend::new(vec![]));
    let (deps, _, _, _, _) = make_deps(shell, roles);

    let report = run_job(
        plan,
        test_env(&repo, "j-when-2"),
        deps,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(report.status, JobStatus::Blocked);
    assert_eq!(report.code, Some(ErrorCode::WorkflowInvalid));
}

#[tokio::test]
async fn role_step_writes_out_from_response_text() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    let yaml = r#"
name: role-out
profile: personal
steps:
  - id: sum
    role: summarize
    out: summary.md
"#;
    let plan = parse_inline_plan(yaml, &repo);
    let shell = Arc::new(FakeExecutor::from_lines(vec![], 0));
    let roles = Arc::new(FakeRoleBackend::new(vec![ok_role_report(
        "# Summary\nAll good.",
    )]));
    let (deps, _, _, _, _) = make_deps(shell, roles);

    let report = run_job(
        plan,
        test_env(&repo, "j-role-1"),
        deps,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(report.status, JobStatus::Done);
    let out = fs::read_to_string(repo.join(".maestro/j-role-1/summary.md")).unwrap();
    assert_eq!(out, "# Summary\nAll good.");
}

#[tokio::test]
async fn role_json_out_invalid_or_schema_mismatch_is_output_invalid() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    fs::write(
        repo.join("out.schema.json"),
        r#"{"type":"object","required":["ok"],"properties":{"ok":{"type":"boolean"}}}"#,
    )
    .unwrap();

    let yaml = r#"
name: role-json
profile: personal
steps:
  - id: cls
    role: classify
    out: result.json
    output_schema: out.schema.json
"#;
    let plan = parse_inline_plan(yaml, &repo);
    let shell = Arc::new(FakeExecutor::from_lines(vec![], 0));

    // Invalid JSON
    let roles1 = Arc::new(FakeRoleBackend::new(vec![ok_role_report("not json")]));
    let (deps1, _, _, _, _) = make_deps(shell.clone(), roles1);
    let r1 = run_job(
        plan.clone(),
        test_env(&repo, "j-json-1"),
        deps1,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(r1.status, JobStatus::Blocked);
    assert_eq!(r1.code, Some(ErrorCode::OutputInvalid));

    // Valid JSON, schema mismatch
    let roles2 = Arc::new(FakeRoleBackend::new(vec![ok_role_report(r#"{"wrong":1}"#)]));
    let (deps2, _, _, _, _) = make_deps(shell, roles2);
    let r2 = run_job(
        plan,
        test_env(&repo, "j-json-2"),
        deps2,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(r2.status, JobStatus::Blocked);
    assert_eq!(r2.code, Some(ErrorCode::OutputInvalid));
}

#[tokio::test]
async fn approval_step_waits_for_approve_control() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    let yaml = r#"
name: approve-ok
profile: personal
steps:
  - id: gate
    approval: { show: summary.md, action: "Proceed?" }
"#;
    let plan = parse_inline_plan(yaml, &repo);
    let shell = Arc::new(FakeExecutor::from_lines(vec![], 0));
    let roles = Arc::new(FakeRoleBackend::new(vec![]));
    let (deps, _, controls, _, _) = make_deps(shell, roles);

    let job = JobId::new("j-app-1").unwrap();
    let aid = approval_id(&job, &StepId::new("gate").unwrap(), 1);
    let controls_bg = controls.clone();
    let job_bg = job.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        controls_bg
            .enqueue(
                &job_bg,
                Control::Approve { approval_id: aid },
                ControlOrigin::Cli,
            )
            .unwrap();
    });

    let report = run_job(
        plan,
        test_env(&repo, "j-app-1"),
        deps,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(report.status, JobStatus::Done);
}

#[tokio::test]
async fn approval_rejected_blocks_job() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    let yaml = r#"
name: approve-rej
profile: personal
steps:
  - id: gate
    approval: { show: summary.md }
"#;
    let plan = parse_inline_plan(yaml, &repo);
    let shell = Arc::new(FakeExecutor::from_lines(vec![], 0));
    let roles = Arc::new(FakeRoleBackend::new(vec![]));
    let (deps, _, controls, _, _) = make_deps(shell, roles);

    let job = JobId::new("j-app-2").unwrap();
    let aid = approval_id(&job, &StepId::new("gate").unwrap(), 1);
    controls
        .enqueue(
            &job,
            Control::Reject { approval_id: aid },
            ControlOrigin::Tui,
        )
        .unwrap();

    let report = run_job(
        plan,
        test_env(&repo, "j-app-2"),
        deps,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(report.status, JobStatus::Blocked);
    assert_eq!(report.code, Some(ErrorCode::PolicyDenied));
}

#[tokio::test]
async fn permission_denied_waits_then_reruns_once_with_resume() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    let yaml = r#"
name: perm-deny
profile: personal
steps:
  - id: impl
    role: implement
    out: handoff.md
"#;
    let plan = parse_inline_plan(yaml, &repo);
    let shell = Arc::new(FakeExecutor::from_lines(vec![], 0));
    let mut denied_report = fail_role_report(
        ErrorCode::PolicyDenied,
        vec!["Bash(cargo test:*)".to_owned()],
    );
    denied_report.result.denied_tool_rules = vec!["Bash(cargo test:*)".to_owned()];
    let roles = Arc::new(FakeRoleBackend::new(vec![
        denied_report,
        ok_role_report("done after approval"),
    ]));
    let (deps, sink, controls, _, _) = make_deps(shell, roles.clone());

    let job = JobId::new("j-perm-1").unwrap();
    let aid = approval_id(&job, &StepId::new("impl").unwrap(), 1);
    let controls_bg = controls.clone();
    let job_bg = job.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        controls_bg
            .enqueue(
                &job_bg,
                Control::Approve { approval_id: aid },
                ControlOrigin::Cli,
            )
            .unwrap();
    });

    let report = run_job(
        plan,
        test_env(&repo, "j-perm-1"),
        deps,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(report.status, JobStatus::Done);

    let reqs = roles.requests();
    assert_eq!(reqs.len(), 2);
    assert!(reqs[0].resume.is_none());
    assert_eq!(
        reqs[1].resume.as_ref().map(|r| r.external_id.as_str()),
        Some("sess-denied")
    );
    assert_eq!(
        reqs[1].extra_allowed_tools,
        vec!["Bash(cargo test:*)".to_owned()]
    );
    assert!(sink
        .events()
        .iter()
        .any(|e| matches!(&e.event, Event::PermissionDenied { tools, .. } if tools == &vec!["Bash(cargo test:*)".to_owned()])));
}

#[tokio::test]
async fn on_fail_reruns_target_then_step_max_one() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    let yaml = r#"
name: on-fail-test
profile: personal
steps:
  - id: fix
    role: implement
    out: fix.md
  - id: check
    run: test -f fixed.txt
    on_fail: { retry_with: fix, max: 3, context: [test_failures:trim(10)] }
"#;
    let plan = parse_inline_plan(yaml, &repo);
    // First check fails (1), fix runs (2nd time overall), second check still fails -> blocked (no 2nd retry!)
    let shell = Arc::new(FakeExecutor::from_lines(vec!["fail".into()], 1));
    let roles = Arc::new(FakeRoleBackend::new(vec![
        ok_role_report("initial"),
        ok_role_report("retry fix"),
    ]));
    let (deps, _, _, _, _) = make_deps(shell.clone(), roles.clone());

    let report = run_job(
        plan,
        test_env(&repo, "j-retry-1"),
        deps,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(report.status, JobStatus::Blocked);
    assert_eq!(shell.spawn_count(), 2);
    let reqs = roles.requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(
        reqs[1].resume.as_ref().map(|r| r.external_id.as_str()),
        Some("sess-1")
    );
}

#[tokio::test]
async fn budget_exceeded_never_retries() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    let yaml = r#"
name: budget-no-retry
profile: personal
steps:
  - id: prep
    role: summarize
    out: s.md
  - id: work
    role: implement
    on_fail: { retry_with: prep, max: 1 }
"#;
    let plan = parse_inline_plan(yaml, &repo);
    let shell = Arc::new(FakeExecutor::from_lines(vec![], 0));
    let roles = Arc::new(FakeRoleBackend::new(vec![
        ok_role_report("s"),
        fail_role_report(ErrorCode::BudgetExceeded, vec![]),
    ]));
    let (deps, _, _, _, _) = make_deps(shell, roles.clone());

    let report = run_job(
        plan,
        test_env(&repo, "j-budget-1"),
        deps,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(report.status, JobStatus::Blocked);
    assert_eq!(report.code, Some(ErrorCode::BudgetExceeded));
    assert_eq!(roles.requests().len(), 2);
}

#[tokio::test]
async fn quota_after_fallback_blocks_and_notifies() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    let yaml = r#"
name: quota-block
profile: personal
steps:
  - id: spec
    role: spec
"#;
    let plan = parse_inline_plan(yaml, &repo);
    let shell = Arc::new(FakeExecutor::from_lines(vec![], 0));
    let mut quota_fail = fail_role_report(ErrorCode::QuotaExhausted, vec![]);
    quota_fail.fell_back = true;
    let roles = Arc::new(FakeRoleBackend::new(vec![quota_fail]));
    let (deps, _, _, _, notifier) = make_deps(shell, roles);

    let report = run_job(
        plan,
        test_env(&repo, "j-quota-1"),
        deps,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(report.status, JobStatus::Blocked);
    assert_eq!(report.code, Some(ErrorCode::QuotaExhausted));

    let sent = notifier.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].kind, NotifyKind::JobBlocked);
    assert_eq!(sent[0].code, Some(ErrorCode::QuotaExhausted));
}

#[tokio::test]
async fn idempotency_done_skips_and_uncertain_asks_approval() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    let yaml = r#"
name: idem-test
profile: personal
steps:
  - id: done-step
    run: git status --short
    idempotency: key-done
  - id: uncertain-step
    run: git status --short
    idempotency: key-uncertain
"#;
    let plan = parse_inline_plan(yaml, &repo);
    let shell = Arc::new(FakeExecutor::from_lines(vec!["ok".into()], 0));
    let roles = Arc::new(FakeRoleBackend::new(vec![]));
    let (deps, sink, controls, ledger, _) = make_deps(shell.clone(), roles);

    let proj = ProjectId::new("proj").unwrap();
    ledger.preset(&proj, "key-done", IdempotencyState::AlreadyDone);
    ledger.preset(&proj, "key-uncertain", IdempotencyState::Uncertain);

    let job = JobId::new("j-idem-1").unwrap();
    let aid = approval_id(&job, &StepId::new("uncertain-step").unwrap(), 1);
    let controls_bg = controls.clone();
    let job_bg = job.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        controls_bg
            .enqueue(
                &job_bg,
                Control::Approve { approval_id: aid },
                ControlOrigin::Cli,
            )
            .unwrap();
    });

    let report = run_job(
        plan,
        test_env(&repo, "j-idem-1"),
        deps,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(report.status, JobStatus::Done);
    assert_eq!(shell.spawn_count(), 1);
    assert_eq!(
        ledger.restarted.lock().unwrap().as_slice(),
        &["key-uncertain"]
    );
    assert!(sink.events().iter().any(|e| matches!(
        &e.event,
        Event::StepSkipped {
            reason: SkipReason::Idempotent
        }
    )));
}

#[tokio::test]
async fn cancel_stops_job_and_runs_no_further_steps() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    let yaml = r#"
name: cancel-test
profile: personal
steps:
  - id: first
    role: spec
  - id: second
    run: git status --short
"#;
    let plan = parse_inline_plan(yaml, &repo);
    let shell = Arc::new(FakeExecutor::from_lines(vec![], 0));
    let roles = Arc::new(SlowCancelRoleBackend::new());
    let (deps, _, _, _, _) = make_deps(shell.clone(), roles);

    let cancel = CancellationToken::new();
    let cancel_bg = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        cancel_bg.cancel();
    });

    let report = run_job(plan, test_env(&repo, "j-cancel-1"), deps, cancel).await;
    assert_eq!(report.status, JobStatus::Cancelled);
    assert_eq!(shell.spawn_count(), 0);
}

#[tokio::test]
async fn notifies_only_waiting_approval_fallback_blocked_done() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    let yaml = r#"
name: notify-kinds
profile: personal
steps:
  - id: s1
    run: git status --short
  - id: gate
    approval: { show: s1, notify: ntfy }
  - id: gate-silent
    approval: { show: s1, notify: none }
"#;
    let plan = parse_inline_plan(yaml, &repo);
    let shell = Arc::new(FakeExecutor::from_lines(vec![], 0));
    let roles = Arc::new(FakeRoleBackend::new(vec![]));
    let (deps, _, controls, _, notifier) = make_deps(shell, roles);

    let job = JobId::new("j-notif-1").unwrap();
    let aid1 = approval_id(&job, &StepId::new("gate").unwrap(), 1);
    let aid2 = approval_id(&job, &StepId::new("gate-silent").unwrap(), 2);
    controls
        .enqueue(
            &job,
            Control::Approve { approval_id: aid1 },
            ControlOrigin::Cli,
        )
        .unwrap();
    controls
        .enqueue(
            &job,
            Control::Approve { approval_id: aid2 },
            ControlOrigin::Cli,
        )
        .unwrap();

    let report = run_job(
        plan,
        test_env(&repo, "j-notif-1"),
        deps,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(report.status, JobStatus::Done);

    let kinds: Vec<NotifyKind> = notifier.sent().into_iter().map(|n| n.kind).collect();
    assert_eq!(
        kinds,
        vec![NotifyKind::WaitingApproval, NotifyKind::JobDone]
    );
}

#[tokio::test]
async fn notify_failure_is_warning_and_job_continues() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    let yaml = r#"
name: notify-fail
profile: personal
steps:
  - id: s1
    run: git status --short
"#;
    let plan = parse_inline_plan(yaml, &repo);
    let shell = Arc::new(FakeExecutor::from_lines(vec![], 0));
    let roles = Arc::new(FakeRoleBackend::new(vec![]));
    let sink = Arc::new(MemSink::default());
    let notifier = Arc::new(FakeNotifier::failing(ErrorCode::Network));
    let deps = JobDeps {
        sink: sink.clone(),
        shell,
        roles,
        controls: Arc::new(FakeControls::default()),
        idempotency: Arc::new(FakeLedger::default()),
        notifier,
    };

    let report = run_job(
        plan,
        test_env(&repo, "j-nfail-1"),
        deps,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(report.status, JobStatus::Done);
    let events = sink.events();
    assert!(events.iter().any(|e| matches!(
        &e.event,
        Event::NotificationSent {
            delivered: false,
            ..
        }
    )));
    assert!(events.iter().any(|e| matches!(
        &e.event,
        Event::Warning {
            code: ErrorCode::Network,
            ..
        }
    )));
}

#[tokio::test]
async fn artifacts_under_dot_maestro_job_with_own_gitignore() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    fs::write(repo.join(".gitignore"), "target/\n").unwrap();

    let yaml = r#"
name: gitignore-test
profile: personal
steps:
  - id: s1
    run: git status --short
    out: out.txt
"#;
    let plan = parse_inline_plan(yaml, &repo);
    let shell = Arc::new(FakeExecutor::from_lines(vec!["hello".into()], 0));
    let roles = Arc::new(FakeRoleBackend::new(vec![]));
    let (deps, _, _, _, _) = make_deps(shell, roles);

    let report = run_job(
        plan,
        test_env(&repo, "j-art-1"),
        deps,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(report.status, JobStatus::Done);
    assert_eq!(
        fs::read_to_string(repo.join(".gitignore")).unwrap(),
        "target/\n"
    );
    assert_eq!(
        fs::read_to_string(repo.join(".maestro/.gitignore")).unwrap(),
        "*\n"
    );
    assert_eq!(
        fs::read_to_string(repo.join(".maestro/j-art-1/out.txt")).unwrap(),
        "hello"
    );
}

#[tokio::test]
async fn checkpoint_written_before_role_step_without_transcript() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    let yaml = r#"
name: ckpt-test
profile: personal
steps:
  - id: s1
    run: git status --short
    out: status.txt
  - id: s2
    role: summarize
    context: [status.txt]
    out: summary.md
"#;
    let plan = parse_inline_plan(yaml, &repo);
    let shell = Arc::new(FakeExecutor::from_lines(vec!["M file.rs".into()], 0));
    let roles = Arc::new(FakeRoleBackend::new(vec![ok_role_report(
        "SECRET_TRANSCRIPT_TEXT",
    )]));
    let (deps, _, _, _, _) = make_deps(shell, roles.clone());

    let report = run_job(
        plan,
        test_env(&repo, "j-ckpt-1"),
        deps,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(report.status, JobStatus::Done);

    let reqs = roles.requests();
    assert_eq!(reqs.len(), 1);
    let ckpt_raw = fs::read_to_string(&reqs[0].checkpoint).unwrap();
    assert!(!ckpt_raw.contains("SECRET_TRANSCRIPT_TEXT"));
    assert!(ckpt_raw.contains("\"previous\": null"));
    assert!(ckpt_raw.contains("\"ref\": \"status.txt\""));
}

#[tokio::test]
async fn fallback_failure_with_retryable_code_blocks_without_on_fail() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    let yaml = r#"
name: fallback-no-on-fail
profile: personal
steps:
  - id: prep
    role: summarize
    out: s.md
  - id: work
    role: implement
    on_fail: { retry_with: prep, max: 1 }
"#;
    let plan = parse_inline_plan(yaml, &repo);
    let shell = Arc::new(FakeExecutor::from_lines(vec![], 0));
    let mut fb_fail = fail_role_report(ErrorCode::Unknown, vec![]);
    fb_fail.fell_back = true;
    let roles = Arc::new(FakeRoleBackend::new(vec![ok_role_report("s"), fb_fail]));
    let (deps, _, _, _, notifier) = make_deps(shell, roles.clone());

    let report = run_job(
        plan,
        test_env(&repo, "j-fb-noretry-1"),
        deps,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(report.status, JobStatus::Blocked);
    assert_eq!(report.code, Some(ErrorCode::Unknown));
    assert_eq!(report.failed_step, Some(StepId::new("work").unwrap()));
    assert_eq!(roles.requests().len(), 2);

    let sent = notifier.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].kind, NotifyKind::JobBlocked);
    assert_eq!(sent[0].code, Some(ErrorCode::Unknown));
}

struct FailOnStepStatusSink;

impl EventSink for FailOnStepStatusSink {
    fn append(&self, e: EventEnvelope) -> Result<i64> {
        if matches!(e.event, Event::StepStatusChanged { .. }) {
            return Err(MaestroError::new(
                ErrorCode::StoreError,
                "simulated step status append error",
            ));
        }
        Ok(1)
    }
}

#[tokio::test]
async fn emit_step_status_error_propagates_and_blocks_job() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    let yaml = r#"
name: sink-err-test
profile: personal
steps:
  - id: s1
    run: git status --short
"#;
    let plan = parse_inline_plan(yaml, &repo);
    let shell = Arc::new(FakeExecutor::from_lines(vec!["ok".into()], 0));
    let roles = Arc::new(FakeRoleBackend::new(vec![]));
    let deps = JobDeps {
        sink: Arc::new(FailOnStepStatusSink),
        shell: shell.clone(),
        roles,
        controls: Arc::new(FakeControls::default()),
        idempotency: Arc::new(FakeLedger::default()),
        notifier: Arc::new(FakeNotifier::default()),
    };

    let report = run_job(
        plan,
        test_env(&repo, "j-sink-err-1"),
        deps,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(report.status, JobStatus::Blocked);
    assert_eq!(report.code, Some(ErrorCode::StoreError));
    assert_eq!(shell.spawn_count(), 0);
}

#[tokio::test]
async fn step_finished_sanitizes_error_detail_and_ntfy_never_includes_free_text() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    let yaml = r#"
name: budget-detail-test
profile: personal
steps:
  - id: plan
    role: spec
    out: plan.md
"#;
    let plan = parse_inline_plan(yaml, &repo);
    let shell = Arc::new(FakeExecutor::from_lines(vec![], 0));

    // 1. Turns budget exceeded with multiline/control chars in error_detail.
    let mut turns_fail = fail_role_report(ErrorCode::BudgetExceeded, vec![]);
    turns_fail.result.error_detail =
        Some("step exceeded turns budget: 11 > 10\n\x07AGENT_SECRET_LINE".to_owned());
    let roles1 = Arc::new(FakeRoleBackend::new(vec![turns_fail]));
    let (deps1, sink1, _, _, notifier1) = make_deps(shell.clone(), roles1);

    let r1 = run_job(
        plan.clone(),
        test_env(&repo, "j-det-1"),
        deps1,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(r1.status, JobStatus::Blocked);
    assert_eq!(r1.code, Some(ErrorCode::BudgetExceeded));

    let sf1 = sink1
        .events()
        .into_iter()
        .find_map(|e| match e.event {
            Event::StepFinished {
                outcome: Outcome::Failure(ErrorCode::BudgetExceeded),
                detail,
                ..
            } => detail,
            _ => None,
        })
        .expect("StepFinished detail expected");
    assert_eq!(sf1, "step exceeded turns budget: 11 > 10");
    for ev in sink1.events() {
        let json = serde_json::to_string(&ev).unwrap();
        assert!(
            !json.contains("AGENT_SECRET_LINE"),
            "event log must never persist trailing free agent text: {json}"
        );
    }

    let sent1 = notifier1.sent();
    assert_eq!(sent1.len(), 1);
    assert_eq!(sent1[0].kind, NotifyKind::JobBlocked);
    assert_eq!(
        sent1[0].reason.as_deref(),
        Some("presupuesto excedido (turnos 11 > 10)")
    );
    assert!(
        !sent1[0]
            .reason
            .as_deref()
            .unwrap_or("")
            .contains("AGENT_SECRET_LINE"),
        "ntfy reason must never contain free agent text"
    );

    // 2. Unknown error with free agent text (> 200 chars): free text is NEVER persisted in
    // StepFinished.detail (stored as None), and ntfy reason contains only lowercased ErrorCode.
    let mut unknown_fail = fail_role_report(ErrorCode::Unknown, vec![]);
    unknown_fail.result.error_detail = Some(format!("SECRET_FREE_TEXT_{}", "x".repeat(250)));
    let roles2 = Arc::new(FakeRoleBackend::new(vec![unknown_fail]));
    let (deps2, sink2, _, _, notifier2) = make_deps(shell.clone(), roles2);

    let r2 = run_job(
        plan.clone(),
        test_env(&repo, "j-det-2"),
        deps2,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(r2.status, JobStatus::Blocked);
    let sf2 = sink2
        .events()
        .into_iter()
        .find(|e| {
            matches!(
                e.event,
                Event::StepFinished {
                    outcome: Outcome::Failure(ErrorCode::Unknown),
                    ..
                }
            )
        })
        .expect("StepFinished event expected");
    assert!(
        matches!(sf2.event, Event::StepFinished { detail: None, .. }),
        "free agent text must not be persisted in StepFinished.detail, got: {:?}",
        sf2.event
    );
    for ev in sink2.events() {
        let json = serde_json::to_string(&ev).unwrap();
        assert!(
            !json.contains("SECRET_FREE_TEXT_"),
            "event log must never persist free agent text: {json}"
        );
    }

    let sent2 = notifier2.sent();
    assert_eq!(sent2.len(), 1);
    assert_eq!(sent2[0].reason.as_deref(), Some("unknown"));

    // 3. PolicyDenied with adapter stderr / command path must also persist detail = None.
    let mut policy_fail = fail_role_report(ErrorCode::PolicyDenied, vec![]);
    policy_fail.result.error_detail =
        Some("claude permission denied: Bash(cat /etc/secret)".to_owned());
    let roles3 = Arc::new(FakeRoleBackend::new(vec![policy_fail]));
    let (deps3, sink3, _, _, notifier3) = make_deps(shell, roles3);

    let r3 = run_job(
        plan,
        test_env(&repo, "j-det-3"),
        deps3,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(r3.status, JobStatus::Blocked);
    for ev in sink3.events() {
        let json = serde_json::to_string(&ev).unwrap();
        assert!(
            !json.contains("/etc/secret"),
            "event log must never persist adapter stderr/paths: {json}"
        );
    }
    assert_eq!(
        notifier3.sent()[0].reason.as_deref(),
        Some("permiso denegado")
    );
}
