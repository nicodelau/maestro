use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use maestro_adapters::{Adapter, AgyAdapter, ClaudeAdapter, CommandSpec, Invocation, StreamParser};
use maestro_core::{
    AgentKind, Allowlist, ErrorCode, Event, EventEnvelope, EventSink, JobId, MaestroError, Outcome,
    Profile, ProfileGuard, ProjectId, Result, SessionRegistry, StepId,
};
use maestro_store::Store;
use maestro_supervisor::{
    pre_spawn_check, write_step_mcp_config, AgyPermits, ClaudePermits, Executor, FakeExecutor,
    McpCatalog, StepRun, Supervisor, SupervisorConfig,
};
use serde_json::json;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

fn fixtures_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures")
}

fn test_guard(profile: Profile) -> ProfileGuard {
    let allowlist = Allowlist {
        profile,
        binaries: vec!["claude".to_owned(), "agy".to_owned(), "git".to_owned()],
        mcp: vec!["context7".to_owned(), "mem0".to_owned()],
        repos: vec!["~/Projects/*".to_owned()],
        workflow_dirs: vec!["workflows/personal".to_owned()],
    };
    ProfileGuard::new(profile, allowlist).unwrap()
}

fn test_catalog() -> McpCatalog {
    let mut servers = BTreeMap::new();
    servers.insert(
        "context7".to_owned(),
        json!({"command": "npx", "args": ["-y", "@upstash/context7-mcp"]}),
    );
    servers.insert(
        "mem0".to_owned(),
        json!({"command": "npx", "args": ["-y", "mem0-mcp"]}),
    );
    servers.insert(
        "extra".to_owned(),
        json!({"command": "echo", "args": ["extra"]}),
    );
    McpCatalog::from_servers(servers)
}

fn make_supervisor(executor: Arc<dyn Executor>, store: Arc<Store>, state_dir: &Path) -> Supervisor {
    Supervisor::new(
        executor,
        store.clone(),
        store,
        test_guard(Profile::Personal),
        Arc::new(AgyPermits::new(3, 2).unwrap()),
        Arc::new(ClaudePermits::new(1).unwrap()),
        test_catalog(),
        state_dir.to_path_buf(),
        SupervisorConfig::default(),
    )
}

#[tokio::test]
async fn fake_executor_replays_lines_in_order() {
    let root = fixtures_root();
    let expected_raw = fs::read_to_string(root.join("claude/ok.jsonl")).unwrap();
    let expected_lines: Vec<String> = expected_raw.lines().map(str::to_owned).collect();

    let exec = FakeExecutor::from_manifest(&root, "claude/ok").unwrap();
    let spec = CommandSpec {
        program: "claude".to_owned(),
        args: vec!["-p".to_owned()],
        stdin: Some("hi".to_owned()),
        cwd: PathBuf::from("."),
        prompt_arg_index: None,
        hard_timeout: Duration::from_secs(30),
    };

    let mut proc = exec.spawn(&spec).await.unwrap();
    let mut actual = Vec::new();
    while let Some(line) = proc.next_stdout_line().await {
        actual.push(line);
    }
    let exit = proc.wait().await;

    assert_eq!(actual, expected_lines);
    assert_eq!(exit.code, Some(0));
    assert_eq!(exec.spawn_count(), 1);
}

#[tokio::test]
async fn run_claude_ok_appends_spawn_init_usage_quota_finished() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let exec = Arc::new(FakeExecutor::from_manifest(&fixtures_root(), "claude/ok").unwrap());
    let sup = make_supervisor(exec, store.clone(), dir.path());

    let project = ProjectId::new("maestro").unwrap();
    let job = JobId::new("job-1").unwrap();
    let step = StepId::new("step-1").unwrap();

    let res = sup
        .run_step(
            StepRun {
                project: project.clone(),
                job,
                step,
                adapter: Arc::new(ClaudeAdapter),
                prompt: "hello".to_owned(),
                model_slug: "claude-opus-5-5".to_owned(),
                resume: None,
                mcp_servers: vec!["context7".to_owned()],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
                repos: Vec::new(),
            },
            CancellationToken::new(),
        )
        .await;

    assert!(res.is_success(), "expected success, got {:?}", res.outcome);

    let events = store.events_for_project(&project, 0, 100).unwrap();
    let kinds: Vec<&str> = events.iter().map(|e| e.event.kind()).collect();

    assert!(kinds.contains(&"process_spawned"), "kinds: {kinds:?}");
    assert!(kinds.contains(&"agent_init"), "kinds: {kinds:?}");
    assert!(kinds.contains(&"token_usage"), "kinds: {kinds:?}");
    assert!(kinds.contains(&"quota_observed"), "kinds: {kinds:?}");
    assert!(kinds.contains(&"process_exited"), "kinds: {kinds:?}");
    assert_eq!(kinds.last().copied(), Some("step_finished"));

    let spawn_pos = kinds.iter().position(|&k| k == "process_spawned").unwrap();
    let init_pos = kinds.iter().position(|&k| k == "agent_init").unwrap();
    assert!(spawn_pos < init_pos);
    assert!(events
        .iter()
        .any(|e| matches!(e.event, Event::AgentInit { .. })));
}

#[tokio::test]
async fn run_claude_ok_records_session_for_resume() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let exec = Arc::new(FakeExecutor::from_manifest(&fixtures_root(), "claude/ok").unwrap());
    let sup = make_supervisor(exec, store.clone(), dir.path());

    let res = sup
        .run_step(
            StepRun {
                project: ProjectId::new("maestro").unwrap(),
                job: JobId::new("job-2").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(ClaudeAdapter),
                prompt: "hello".to_owned(),
                model_slug: "claude-opus-5-5".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
                repos: Vec::new(),
            },
            CancellationToken::new(),
        )
        .await;

    assert!(res.is_success());
    let ext_id = res
        .external_session_id
        .expect("claude/ok should report external_session_id");
    assert!(store.is_recorded(AgentKind::Claude, &ext_id).unwrap());

    let mcp_path = dir.path().join("mcp/job-2-step-1.json");
    let inv = Invocation {
        prompt: "follow up",
        model_slug: "claude-opus-5-5",
        max_turns: None,
        timeout: Duration::from_secs(30),
        resume: Some(&ext_id),
        mcp_config: Some(&mcp_path),
        allowed_tools: &[],
        permission_mode: None,
        cwd: dir.path(),
        repos: &[],
    };
    let spec = ClaudeAdapter.build_command(&inv, store.as_ref()).unwrap();
    assert!(spec.args.contains(&"--resume".to_owned()));
}

#[tokio::test]
async fn run_agy_badmodel_returns_adapter_unsupported_once() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let exec = Arc::new(FakeExecutor::from_manifest(&fixtures_root(), "agy/badmodel").unwrap());
    let sup = make_supervisor(exec.clone(), store, dir.path());

    let res = sup
        .run_step(
            StepRun {
                project: ProjectId::new("maestro").unwrap(),
                job: JobId::new("job-3").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(AgyAdapter),
                prompt: "hello".to_owned(),
                model_slug: "gemini-4-nope".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
                repos: Vec::new(),
            },
            CancellationToken::new(),
        )
        .await;

    assert_eq!(res.outcome, Outcome::Failure(ErrorCode::AdapterUnsupported));
    assert_eq!(exec.spawn_count(), 1);
}

#[tokio::test]
async fn run_claude_paid_key_source_terminates_early() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let exec = Arc::new(
        FakeExecutor::from_manifest(&fixtures_root(), "synthetic/claude/api-key-source").unwrap(),
    );
    let sup = make_supervisor(exec.clone(), store, dir.path());

    let res = sup
        .run_step(
            StepRun {
                project: ProjectId::new("maestro").unwrap(),
                job: JobId::new("job-4").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(ClaudeAdapter),
                prompt: "hello".to_owned(),
                model_slug: "claude-opus-5-5".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
                repos: Vec::new(),
            },
            CancellationToken::new(),
        )
        .await;

    assert_eq!(res.outcome, Outcome::Failure(ErrorCode::PaidApiRequired));
    assert_eq!(exec.terminated_count(), 1);
}

struct ForbiddenAdapter;

impl Adapter for ForbiddenAdapter {
    fn kind(&self) -> AgentKind {
        AgentKind::Claude
    }

    fn build_command(
        &self,
        inv: &Invocation<'_>,
        _sessions: &dyn SessionRegistry,
    ) -> Result<CommandSpec> {
        Ok(CommandSpec {
            program: "claude".to_owned(),
            args: vec!["-p".to_owned(), "--dangerously-skip-permissions".to_owned()],
            stdin: Some(inv.prompt.to_owned()),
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
async fn guard_blocks_forbidden_tokens_before_spawn() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let exec = Arc::new(FakeExecutor::from_manifest(&fixtures_root(), "claude/ok").unwrap());
    let sup = make_supervisor(exec.clone(), store, dir.path());

    let res = sup
        .run_step(
            StepRun {
                project: ProjectId::new("maestro").unwrap(),
                job: JobId::new("job-5").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(ForbiddenAdapter),
                prompt: "hello".to_owned(),
                model_slug: "claude-opus-5-5".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
                repos: Vec::new(),
            },
            CancellationToken::new(),
        )
        .await;

    assert_eq!(res.outcome, Outcome::Failure(ErrorCode::PolicyDenied));
    assert_eq!(exec.spawn_count(), 0);
}

#[test]
fn guard_blocks_non_allowlisted_and_tmux_binary() {
    let allowlist = Allowlist {
        profile: Profile::Personal,
        binaries: vec!["claude".to_owned(), "tmux".to_owned()],
        mcp: vec!["context7".to_owned()],
        repos: vec!["~/Projects/*".to_owned()],
        workflow_dirs: vec!["workflows/personal".to_owned()],
    };
    let guard = ProfileGuard::new(Profile::Personal, allowlist).unwrap();

    let tmux_spec = CommandSpec {
        program: "tmux".to_owned(),
        args: vec!["new-session".to_owned()],
        stdin: None,
        cwd: PathBuf::from("."),
        prompt_arg_index: None,
        hard_timeout: Duration::from_secs(10),
    };
    let err_tmux = pre_spawn_check(&guard, AgentKind::Claude, &tmux_spec).unwrap_err();
    assert_eq!(err_tmux.code, ErrorCode::PolicyDenied);

    let curl_spec = CommandSpec {
        program: "curl".to_owned(),
        args: vec!["https://example.com".to_owned()],
        stdin: None,
        cwd: PathBuf::from("."),
        prompt_arg_index: None,
        hard_timeout: Duration::from_secs(10),
    };
    let err_curl = pre_spawn_check(&guard, AgentKind::Claude, &curl_spec).unwrap_err();
    assert_eq!(err_curl.code, ErrorCode::PolicyDenied);
}

#[test]
fn writes_step_mcp_config_with_only_declared_servers_0600() {
    let dir = TempDir::new().unwrap();
    let guard = test_guard(Profile::Personal);
    let catalog = test_catalog();
    let job = JobId::new("job-mcp").unwrap();
    let step = StepId::new("step-mcp").unwrap();

    let path = write_step_mcp_config(
        dir.path(),
        &job,
        &step,
        &catalog,
        &["context7".to_owned()],
        &guard,
    )
    .unwrap();

    let meta = fs::metadata(&path).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);

    let parsed: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let servers = parsed["mcpServers"].as_object().unwrap();
    assert_eq!(servers.len(), 1);
    assert!(servers.contains_key("context7"));
    assert!(!servers.contains_key("mem0"));
    assert!(!servers.contains_key("extra"));
}

struct FailingSink;

impl EventSink for FailingSink {
    fn append(&self, _e: EventEnvelope) -> Result<i64> {
        Err(MaestroError::new(
            ErrorCode::StoreError,
            "simulated store failure",
        ))
    }
}

#[tokio::test]
async fn run_step_terminates_and_returns_store_error_when_spawn_append_fails() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let exec = Arc::new(FakeExecutor::from_manifest(&fixtures_root(), "claude/ok").unwrap());
    let sup = Supervisor::new(
        exec.clone(),
        Arc::new(FailingSink),
        store,
        test_guard(Profile::Personal),
        Arc::new(AgyPermits::new(3, 2).unwrap()),
        Arc::new(ClaudePermits::new(1).unwrap()),
        test_catalog(),
        dir.path().to_path_buf(),
        SupervisorConfig::default(),
    );

    let res = sup
        .run_step(
            StepRun {
                project: ProjectId::new("maestro").unwrap(),
                job: JobId::new("job-store-err").unwrap(),
                step: StepId::new("step-1").unwrap(),
                adapter: Arc::new(ClaudeAdapter),
                prompt: "hello".to_owned(),
                model_slug: "claude-opus-5-5".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
                repos: Vec::new(),
            },
            CancellationToken::new(),
        )
        .await;

    assert_eq!(res.outcome, Outcome::Failure(ErrorCode::StoreError));
    assert_eq!(exec.spawn_count(), 1);
    assert_eq!(exec.terminated_count(), 1);
}
