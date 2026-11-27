use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use maestro_adapters::{AgyAdapter, ClaudeAdapter};
use maestro_core::{
    countable_tokens, AgentKind, Allowlist, ErrorCode, Event, JobId, Outcome, Profile,
    ProfileGuard, ProjectId, SessionRegistry, StepId, TokenUsage,
};
use maestro_store::Store;
use maestro_supervisor::{
    billable_tokens, AgyPermits, ClaudePermits, Executor, FakeExecutor, LlmPolicy, McpCatalog,
    PermissionMode, ScriptedCall, ScriptedExecutor, StepRun, Supervisor, SupervisorConfig,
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

fn make_supervisor(executor: Arc<dyn Executor>, store: Arc<Store>, state_dir: &Path) -> Supervisor {
    Supervisor::new(
        executor,
        store.clone(),
        store,
        test_guard(),
        Arc::new(AgyPermits::new(3, 2).unwrap()),
        Arc::new(ClaudePermits::new(1).unwrap()),
        McpCatalog::empty(),
        state_dir.to_path_buf(),
        SupervisorConfig::default(),
    )
}

#[tokio::test]
async fn text_delta_never_reaches_event_log() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());

    // 1. Standard claude/ok fixture produces zero LogLine events from TextDelta.
    let exec_ok = Arc::new(FakeExecutor::from_manifest(&fixtures_root(), "claude/ok").unwrap());
    let sup_ok = make_supervisor(exec_ok, store.clone(), dir.path());
    let project_ok = ProjectId::new("proj-delta-ok").unwrap();
    let report_ok = sup_ok
        .run_step_with(
            StepRun {
                project: project_ok.clone(),
                job: JobId::new("job-delta-1").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(ClaudeAdapter),
                prompt: "hello".to_owned(),
                model_slug: "claude-opus-5-5".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
            },
            LlmPolicy::default(),
            CancellationToken::new(),
        )
        .await;
    assert!(report_ok.result.is_success());
    let events_ok = store.events_for_project(&project_ok, 0, 200).unwrap();
    assert!(!events_ok
        .iter()
        .any(|env| matches!(env.event, Event::LogLine { .. })));

    // 2. Explicit unique TextDelta marker never appears in any persisted event.
    let marker = "UNIQUE_TEXT_DELTA_NEVER_IN_EVENT_LOG_9876";
    let lines = vec![
        r#"{"type":"system","subtype":"init","session_id":"s-delta","model":"claude-opus-5-5","permissionMode":"default","apiKeySource":"none"}"#.to_owned(),
        format!(
            r#"{{"type":"assistant","message":{{"model":"claude-opus-5-5","role":"assistant","content":[{{"type":"text","text":"{marker}"}}]}},"session_id":"s-delta"}}"#
        ),
        format!(
            r#"{{"type":"result","subtype":"success","is_error":false,"num_turns":1,"session_id":"s-delta","result":"{marker}","usage":{{"input_tokens":10,"output_tokens":5}},"permission_denials":[]}}"#
        ),
    ];
    let exec_marker = Arc::new(FakeExecutor::from_lines(lines, 0));
    let sup_marker = make_supervisor(exec_marker, store.clone(), dir.path());
    let project_marker = ProjectId::new("proj-delta-marker").unwrap();
    let report_marker = sup_marker
        .run_step_with(
            StepRun {
                project: project_marker.clone(),
                job: JobId::new("job-delta-2").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(ClaudeAdapter),
                prompt: "hello".to_owned(),
                model_slug: "claude-opus-5-5".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
            },
            LlmPolicy::default(),
            CancellationToken::new(),
        )
        .await;
    assert!(report_marker.result.is_success());
    assert_eq!(report_marker.result.response_text.as_deref(), Some(marker));

    let events_marker = store.events_for_project(&project_marker, 0, 200).unwrap();
    assert!(!events_marker.is_empty());
    for env in &events_marker {
        let json = serde_json::to_string(env).unwrap();
        assert!(
            !json.contains(marker),
            "text delta leaked into event log: {json}"
        );
    }
}

#[tokio::test]
async fn run_step_with_passes_policy_to_argv() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let exec = Arc::new(
        ScriptedExecutor::new(
            &fixtures_root(),
            vec![
                ScriptedCall {
                    program: "claude".to_owned(),
                    fixture_id: "claude/ok".to_owned(),
                    exit_code: None,
                    on_spawn: None,
                },
                ScriptedCall {
                    program: "claude".to_owned(),
                    fixture_id: "claude/ok".to_owned(),
                    exit_code: None,
                    on_spawn: None,
                },
            ],
        )
        .unwrap(),
    );
    let sup = make_supervisor(exec.clone(), store, dir.path());

    let custom_policy = LlmPolicy {
        allowed_tools: vec!["Read".to_owned(), "Grep".to_owned()],
        permission_mode: PermissionMode::Plan,
        max_turns: Some(5),
        budget_tokens: None,
        budget_turns: None,
    };
    let report1 = sup
        .run_step_with(
            StepRun {
                project: ProjectId::new("proj-pol").unwrap(),
                job: JobId::new("job-pol-1").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(ClaudeAdapter),
                prompt: "inspect".to_owned(),
                model_slug: "claude-opus-5-5".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
            },
            custom_policy,
            CancellationToken::new(),
        )
        .await;
    assert!(report1.result.is_success());

    let report2 = sup
        .run_step_with(
            StepRun {
                project: ProjectId::new("proj-pol").unwrap(),
                job: JobId::new("job-pol-2").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(ClaudeAdapter),
                prompt: "summarize".to_owned(),
                model_slug: "claude-opus-5-5".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
            },
            LlmPolicy::default(),
            CancellationToken::new(),
        )
        .await;
    assert!(report2.result.is_success());

    let spawned = exec.spawned();
    assert_eq!(spawned.len(), 2);

    assert!(spawned[0]
        .args
        .windows(2)
        .any(|w| w == ["--permission-mode", "plan"]));
    assert!(spawned[0]
        .args
        .windows(2)
        .any(|w| w == ["--allowedTools", "Read,Grep"]));
    assert!(spawned[0]
        .args
        .windows(2)
        .any(|w| w == ["--max-turns", "5"]));

    assert!(spawned[1]
        .args
        .windows(2)
        .any(|w| w == ["--permission-mode", "default"]));
    assert!(!spawned[1].args.iter().any(|a| a == "--allowedTools"));
    assert!(!spawned[1].args.iter().any(|a| a == "--max-turns"));
}

#[tokio::test]
async fn tokens_over_budget_mid_stream_is_budget_exceeded_and_kills_group() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());

    // claude/ok.jsonl has input=2, output=106, cache_creation=33520, cache_read=12328 (total=45956).
    // Excluding cache_read (Decision D4), billable tokens = 33628.
    let raw = fs::read_to_string(fixtures_root().join("claude/ok.jsonl")).unwrap();
    let mut lines: Vec<String> = raw.lines().map(str::to_owned).collect();
    for _ in 0..10 {
        lines.push(
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"trailing"}]}}"#
                .to_owned(),
        );
    }
    let exec_over =
        Arc::new(FakeExecutor::from_lines(lines, 0).with_line_delay(Duration::from_millis(10)));
    let sup_over = make_supervisor(exec_over.clone(), store.clone(), dir.path());

    let report_over = sup_over
        .run_step_with(
            StepRun {
                project: ProjectId::new("proj-budget").unwrap(),
                job: JobId::new("job-budget-over").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(ClaudeAdapter),
                prompt: "hello".to_owned(),
                model_slug: "claude-opus-5-5".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
            },
            LlmPolicy {
                budget_tokens: Some(10_000),
                ..LlmPolicy::default()
            },
            CancellationToken::new(),
        )
        .await;

    assert_eq!(
        report_over.result.outcome,
        Outcome::Failure(ErrorCode::BudgetExceeded)
    );
    assert!(report_over.budget_exceeded);
    assert_eq!(exec_over.terminated_count(), 1);

    // Decision D4: budget of 40_000 is above billable (33_628) though below total (45_956),
    // so the step succeeds because cache_read is excluded.
    let exec_d4 = Arc::new(FakeExecutor::from_manifest(&fixtures_root(), "claude/ok").unwrap());
    let sup_d4 = make_supervisor(exec_d4.clone(), store, dir.path());
    let report_d4 = sup_d4
        .run_step_with(
            StepRun {
                project: ProjectId::new("proj-budget").unwrap(),
                job: JobId::new("job-budget-d4").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(ClaudeAdapter),
                prompt: "hello".to_owned(),
                model_slug: "claude-opus-5-5".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
            },
            LlmPolicy {
                budget_tokens: Some(40_000),
                ..LlmPolicy::default()
            },
            CancellationToken::new(),
        )
        .await;

    assert!(
        report_d4.result.is_success(),
        "expected success when excluding cache_read, got {:?}",
        report_d4.result.outcome
    );
    assert!(!report_d4.budget_exceeded);
    assert_eq!(exec_d4.terminated_count(), 0);
}

#[tokio::test]
async fn agy_turns_over_budget_post_hoc_is_budget_exceeded() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let exec =
        Arc::new(FakeExecutor::from_manifest(&fixtures_root(), "agy/resume-conversation").unwrap());
    let sup = make_supervisor(exec, store, dir.path());

    // agy/resume-conversation.jsonl reports num_turns = 2.
    let over = sup
        .run_step_with(
            StepRun {
                project: ProjectId::new("proj-turns").unwrap(),
                job: JobId::new("job-turns-1").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(AgyAdapter),
                prompt: "continue".to_owned(),
                model_slug: "gemini-4-hydrogen-medium".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
            },
            LlmPolicy {
                budget_turns: Some(1),
                ..LlmPolicy::default()
            },
            CancellationToken::new(),
        )
        .await;

    assert_eq!(over.turns, Some(2));
    assert!(over.budget_exceeded);
    assert_eq!(
        over.result.outcome,
        Outcome::Failure(ErrorCode::BudgetExceeded)
    );

    let within = sup
        .run_step_with(
            StepRun {
                project: ProjectId::new("proj-turns").unwrap(),
                job: JobId::new("job-turns-2").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(AgyAdapter),
                prompt: "continue".to_owned(),
                model_slug: "gemini-4-hydrogen-medium".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
            },
            LlmPolicy {
                budget_turns: Some(2),
                ..LlmPolicy::default()
            },
            CancellationToken::new(),
        )
        .await;

    assert_eq!(within.turns, Some(2));
    assert!(!within.budget_exceeded);
    assert!(within.result.is_success());
}

#[tokio::test]
async fn activity_log_lines_capped_at_200_per_step() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let exec = Arc::new(
        FakeExecutor::from_manifest(&fixtures_root(), "synthetic/claude/tool-activity").unwrap(),
    );
    let sup = make_supervisor(exec, store.clone(), dir.path());

    let project = ProjectId::new("proj-activity").unwrap();
    let report = sup
        .run_step_with(
            StepRun {
                project: project.clone(),
                job: JobId::new("job-act-1").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(ClaudeAdapter),
                prompt: "scan".to_owned(),
                model_slug: "claude-opus-5-5".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
            },
            LlmPolicy::default(),
            CancellationToken::new(),
        )
        .await;

    assert!(report.result.is_success());
    assert_eq!(report.turns, Some(3));

    let events = store.events_for_project(&project, 0, 500).unwrap();
    let log_lines: Vec<&str> = events
        .iter()
        .filter_map(|env| match &env.event {
            Event::LogLine {
                agent: Some(AgentKind::Claude),
                text,
            } => Some(text.as_str()),
            _ => None,
        })
        .collect();

    assert_eq!(log_lines.len(), 200);
    assert_eq!(log_lines[0], "tool Read");
    for line in &log_lines {
        assert!(!line.contains("arg_never_leak"));
    }
}

#[tokio::test]
async fn denials_emit_permission_denied_and_policy_denied() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());

    // 1. agy permission denial fixture
    let exec_agy = Arc::new(
        FakeExecutor::from_manifest(&fixtures_root(), "agy/permission-denied-command").unwrap(),
    );
    let sup_agy = make_supervisor(exec_agy, store.clone(), dir.path());
    let proj_agy = ProjectId::new("proj-deny-agy").unwrap();
    let report_agy = sup_agy
        .run_step_with(
            StepRun {
                project: proj_agy.clone(),
                job: JobId::new("job-deny-agy").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(AgyAdapter),
                prompt: "run cargo".to_owned(),
                model_slug: "gemini-4-hydrogen-medium".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
            },
            LlmPolicy::default(),
            CancellationToken::new(),
        )
        .await;

    assert_eq!(
        report_agy.result.outcome,
        Outcome::Failure(ErrorCode::PolicyDenied)
    );
    let agy_events = store.events_for_project(&proj_agy, 0, 200).unwrap();
    let agy_denied: Vec<(AgentKind, Vec<String>)> = agy_events
        .iter()
        .filter_map(|env| match &env.event {
            Event::PermissionDenied { agent, tools } => Some((*agent, tools.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(agy_denied.len(), 1);
    assert_eq!(agy_denied[0].0, AgentKind::Agy);
    assert_eq!(agy_denied[0].1, report_agy.result.permission_denials);
    assert!(agy_denied[0].1.iter().any(|t| t.contains("Bash")));

    // 2. claude synthetic permission denial fixture
    let exec_claude = Arc::new(
        FakeExecutor::from_manifest(&fixtures_root(), "synthetic/claude/permission-denied")
            .unwrap(),
    );
    let sup_claude = make_supervisor(exec_claude, store.clone(), dir.path());
    let proj_claude = ProjectId::new("proj-deny-claude").unwrap();
    let report_claude = sup_claude
        .run_step_with(
            StepRun {
                project: proj_claude.clone(),
                job: JobId::new("job-deny-claude").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(ClaudeAdapter),
                prompt: "run tests".to_owned(),
                model_slug: "claude-opus-5-5".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
            },
            LlmPolicy::default(),
            CancellationToken::new(),
        )
        .await;

    assert_eq!(
        report_claude.result.outcome,
        Outcome::Failure(ErrorCode::PolicyDenied)
    );
    let claude_events = store.events_for_project(&proj_claude, 0, 200).unwrap();
    let claude_denied: Vec<(AgentKind, Vec<String>)> = claude_events
        .iter()
        .filter_map(|env| match &env.event {
            Event::PermissionDenied { agent, tools } => Some((*agent, tools.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(claude_denied.len(), 1);
    assert_eq!(claude_denied[0].0, AgentKind::Claude);
    assert_eq!(claude_denied[0].1, vec!["Bash", "Write"]);
}

#[tokio::test]
async fn session_recorded_only_on_success_within_budget() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let session_id = "00000000-0000-4000-8000-000000000001";

    // 1. Over-budget run does NOT record the session.
    let exec_over = Arc::new(FakeExecutor::from_manifest(&fixtures_root(), "claude/ok").unwrap());
    let sup_over = make_supervisor(exec_over, store.clone(), dir.path());
    let over = sup_over
        .run_step_with(
            StepRun {
                project: ProjectId::new("proj-sess").unwrap(),
                job: JobId::new("job-sess-1").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(ClaudeAdapter),
                prompt: "hello".to_owned(),
                model_slug: "claude-opus-5-5".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
            },
            LlmPolicy {
                budget_tokens: Some(1_000),
                ..LlmPolicy::default()
            },
            CancellationToken::new(),
        )
        .await;
    assert_eq!(
        over.result.outcome,
        Outcome::Failure(ErrorCode::BudgetExceeded)
    );
    assert!(!store.is_recorded(AgentKind::Claude, session_id).unwrap());

    // 2. Non-resumable failure (AuthRequired) does NOT record the session.
    let exec_auth = Arc::new(
        FakeExecutor::from_manifest(&fixtures_root(), "synthetic/claude/auth-401").unwrap(),
    );
    let sup_auth = make_supervisor(exec_auth, store.clone(), dir.path());
    let auth_fail = sup_auth
        .run_step_with(
            StepRun {
                project: ProjectId::new("proj-sess").unwrap(),
                job: JobId::new("job-sess-2").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(ClaudeAdapter),
                prompt: "hello".to_owned(),
                model_slug: "claude-opus-5-5".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
            },
            LlmPolicy::default(),
            CancellationToken::new(),
        )
        .await;
    assert_eq!(
        auth_fail.result.outcome,
        Outcome::Failure(ErrorCode::AuthRequired)
    );
    assert!(!store.is_recorded(AgentKind::Claude, session_id).unwrap());

    // 3. Over-budget PolicyDenied run does NOT record the session.
    let exec_deny_over = Arc::new(
        FakeExecutor::from_manifest(&fixtures_root(), "synthetic/claude/permission-denied")
            .unwrap(),
    );
    let sup_deny_over = make_supervisor(exec_deny_over, store.clone(), dir.path());
    let deny_over = sup_deny_over
        .run_step_with(
            StepRun {
                project: ProjectId::new("proj-sess").unwrap(),
                job: JobId::new("job-sess-2b").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(ClaudeAdapter),
                prompt: "hello".to_owned(),
                model_slug: "claude-opus-5-5".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
            },
            LlmPolicy {
                budget_tokens: Some(10),
                ..LlmPolicy::default()
            },
            CancellationToken::new(),
        )
        .await;
    assert_eq!(
        deny_over.result.outcome,
        Outcome::Failure(ErrorCode::BudgetExceeded)
    );
    assert!(!store.is_recorded(AgentKind::Claude, session_id).unwrap());

    // 4. Within-budget PolicyDenied run with permission denials DOES record the session (B1)
    // so approval rerun can --resume it.
    let exec_deny = Arc::new(
        FakeExecutor::from_manifest(&fixtures_root(), "synthetic/claude/permission-denied")
            .unwrap(),
    );
    let sup_deny = make_supervisor(exec_deny, store.clone(), dir.path());
    let denied = sup_deny
        .run_step_with(
            StepRun {
                project: ProjectId::new("proj-sess").unwrap(),
                job: JobId::new("job-sess-2c").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(ClaudeAdapter),
                prompt: "hello".to_owned(),
                model_slug: "claude-opus-5-5".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
            },
            LlmPolicy::default(),
            CancellationToken::new(),
        )
        .await;
    assert_eq!(
        denied.result.outcome,
        Outcome::Failure(ErrorCode::PolicyDenied)
    );
    assert!(store.is_recorded(AgentKind::Claude, session_id).unwrap());

    // 5. Successful run within budget DOES record the session.
    let store_ok = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let exec_ok = Arc::new(FakeExecutor::from_manifest(&fixtures_root(), "claude/ok").unwrap());
    let sup_ok = make_supervisor(exec_ok, store_ok.clone(), dir.path());
    let ok = sup_ok
        .run_step_with(
            StepRun {
                project: ProjectId::new("proj-sess").unwrap(),
                job: JobId::new("job-sess-3").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(ClaudeAdapter),
                prompt: "hello".to_owned(),
                model_slug: "claude-opus-5-5".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
            },
            LlmPolicy {
                budget_tokens: Some(40_000),
                ..LlmPolicy::default()
            },
            CancellationToken::new(),
        )
        .await;
    assert!(ok.result.is_success());
    assert!(!ok.budget_exceeded);
    assert!(store_ok.is_recorded(AgentKind::Claude, session_id).unwrap());
}

#[tokio::test]
async fn budget_single_countable_tokens_rule() {
    let usage = TokenUsage {
        input: 1_000,
        output: 200,
        thinking: 5_000,
        cache_read: 10_000,
        cache_creation: 0,
        total: 16_200,
    };
    // Decision D4: total - cache_read; thinking tokens are NOT subtracted.
    assert_eq!(countable_tokens(&usage), 6_200);
    assert_eq!(billable_tokens(&usage), 6_200);

    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());

    let agy_lines = vec![
        r#"{"event":"init","conversation_id":"c-budget","init":{"model":"gemini-4-neon-xhigh","permission_mode":"default"}}"#.to_owned(),
        r#"{"event":"result","result":{"conversation_id":"c-budget","status":"SUCCESS","response":"ok","duration_seconds":1.0,"num_turns":1,"usage":{"input_tokens":1000,"output_tokens":200,"thinking_tokens":5000,"cache_read_tokens":10000,"total_tokens":16200},"finished_reason":"end_turn"}}"#.to_owned(),
    ];

    // Budget 4_000 < 6_200 countable tokens (includes thinking) -> BudgetExceeded.
    let exec_over = Arc::new(FakeExecutor::from_lines(agy_lines.clone(), 0));
    let sup_over = make_supervisor(exec_over, store.clone(), dir.path());
    let over = sup_over
        .run_step_with(
            StepRun {
                project: ProjectId::new("proj-d4").unwrap(),
                job: JobId::new("job-d4-1").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(AgyAdapter),
                prompt: "think".to_owned(),
                model_slug: "gemini-4-neon-xhigh".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
            },
            LlmPolicy {
                budget_tokens: Some(4_000),
                ..LlmPolicy::default()
            },
            CancellationToken::new(),
        )
        .await;
    assert_eq!(
        over.result.outcome,
        Outcome::Failure(ErrorCode::BudgetExceeded)
    );
    assert!(over.budget_exceeded);

    // Budget 7_000 >= 6_200 countable tokens -> Success.
    let exec_ok = Arc::new(FakeExecutor::from_lines(agy_lines, 0));
    let sup_ok = make_supervisor(exec_ok, store.clone(), dir.path());
    let ok = sup_ok
        .run_step_with(
            StepRun {
                project: ProjectId::new("proj-d4").unwrap(),
                job: JobId::new("job-d4-2").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(AgyAdapter),
                prompt: "think".to_owned(),
                model_slug: "gemini-4-neon-xhigh".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
            },
            LlmPolicy {
                budget_tokens: Some(7_000),
                ..LlmPolicy::default()
            },
            CancellationToken::new(),
        )
        .await;
    assert!(ok.result.is_success());
    assert!(!ok.budget_exceeded);

    // I4: Claude emits incremental Usage from assistant.message.usage so cutoff happens mid-stream.
    let claude_stream = vec![
        r#"{"type":"system","subtype":"init","session_id":"s-mid","model":"claude-opus-5-5","permissionMode":"default","apiKeySource":"none"}"#.to_owned(),
        r#"{"type":"assistant","message":{"id":"msg_1","model":"claude-opus-5-5","role":"assistant","content":[{"type":"text","text":"part 1"}],"usage":{"input_tokens":5000,"output_tokens":1000,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}},"session_id":"s-mid"}"#.to_owned(),
        r#"{"type":"assistant","message":{"id":"msg_2","model":"claude-opus-5-5","role":"assistant","content":[{"type":"text","text":"part 2"}],"usage":{"input_tokens":5000,"output_tokens":1000,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}},"session_id":"s-mid"}"#.to_owned(),
        r#"{"type":"assistant","message":{"id":"msg_3","model":"claude-opus-5-5","role":"assistant","content":[{"type":"text","text":"NEVER_REACHED"}],"usage":{"input_tokens":1000,"output_tokens":100,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}},"session_id":"s-mid"}"#.to_owned(),
        r#"{"type":"result","subtype":"success","is_error":false,"num_turns":3,"session_id":"s-mid","result":"NEVER_REACHED","usage":{"input_tokens":11000,"output_tokens":2100,"cache_read_input_tokens":0,"cache_creation_input_tokens":0},"permission_denials":[]}"#.to_owned(),
    ];
    let exec_mid = Arc::new(FakeExecutor::from_lines(claude_stream, 0));
    let sup_mid = make_supervisor(exec_mid.clone(), store, dir.path());
    let mid = sup_mid
        .run_step_with(
            StepRun {
                project: ProjectId::new("proj-d4").unwrap(),
                job: JobId::new("job-d4-3").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(ClaudeAdapter),
                prompt: "stream".to_owned(),
                model_slug: "claude-opus-5-5".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
            },
            LlmPolicy {
                budget_tokens: Some(10_000),
                ..LlmPolicy::default()
            },
            CancellationToken::new(),
        )
        .await;
    assert_eq!(
        mid.result.outcome,
        Outcome::Failure(ErrorCode::BudgetExceeded)
    );
    assert!(mid.budget_exceeded);
    assert_eq!(exec_mid.terminated_count(), 1);
}

#[tokio::test]
async fn d4_incident_27_11_high_cache_read_passes_tokens_and_blocks_on_turns_with_detail() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());

    // Exact 27/11 incident totals across events:
    // total = 568157, cache_read = 509744 -> countable = 58413 < 60000, num_turns = 11 > 10.
    let claude_stream = vec![
        r#"{"type":"system","subtype":"init","session_id":"s-inc","model":"opus","permissionMode":"default","apiKeySource":"none"}"#.to_owned(),
        r#"{"type":"assistant","message":{"id":"msg_1","model":"opus","role":"assistant","content":[{"type":"text","text":"step 1"}],"usage":{"input_tokens":1000,"output_tokens":2000,"cache_creation_input_tokens":30000,"cache_read_input_tokens":200000}},"session_id":"s-inc"}"#.to_owned(),
        r#"{"type":"assistant","message":{"id":"msg_2","model":"opus","role":"assistant","content":[{"type":"text","text":"step 2"}],"usage":{"input_tokens":1413,"output_tokens":4000,"cache_creation_input_tokens":20000,"cache_read_input_tokens":309744}},"session_id":"s-inc"}"#.to_owned(),
        r#"{"type":"result","subtype":"success","is_error":false,"num_turns":11,"session_id":"s-inc","result":"done","usage":{"input_tokens":2413,"output_tokens":6000,"cache_creation_input_tokens":50000,"cache_read_input_tokens":509744},"permission_denials":[]}"#.to_owned(),
    ];

    let exec = Arc::new(FakeExecutor::from_lines(claude_stream, 0));
    let sup = make_supervisor(exec.clone(), store.clone(), dir.path());
    let project = ProjectId::new("proj-inc").unwrap();
    let report = sup
        .run_step_with(
            StepRun {
                project: project.clone(),
                job: JobId::new("job-inc-2711").unwrap(),
                step: StepId::new("plan").unwrap(),
                adapter: Arc::new(ClaudeAdapter),
                prompt: "plan".to_owned(),
                model_slug: "opus".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
            },
            LlmPolicy {
                max_turns: Some(10),
                budget_tokens: Some(60_000),
                budget_turns: Some(10),
                ..LlmPolicy::default()
            },
            CancellationToken::new(),
        )
        .await;

    assert_eq!(report.result.usage.total, 568_157);
    assert_eq!(report.result.usage.cache_read, 509_744);
    assert_eq!(countable_tokens(&report.result.usage), 58_413);
    assert_eq!(
        report.result.outcome,
        Outcome::Failure(ErrorCode::BudgetExceeded)
    );
    assert_eq!(
        report.result.error_detail.as_deref(),
        Some("step exceeded turns budget: 11 > 10")
    );
    assert_eq!(exec.terminated_count(), 0);

    let events = store.events_for_project(&project, 0, 200).unwrap();
    assert!(events.iter().any(|env| matches!(
        &env.event,
        Event::StepFinished {
            outcome: Outcome::Failure(ErrorCode::BudgetExceeded),
            detail: Some(d),
            ..
        } if d == "step exceeded turns budget: 11 > 10"
    )));
}
