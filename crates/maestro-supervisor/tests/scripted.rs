use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use maestro_adapters::{AgyAdapter, ClaudeAdapter};
use maestro_core::{
    Allowlist, ErrorCode, JobId, Outcome, Profile, ProfileGuard, ProjectId, StepId,
};
use maestro_store::Store;
use maestro_supervisor::{
    AgyPermits, ClaudePermits, LlmPolicy, McpCatalog, ScriptedCall, ScriptedExecutor, StepRun,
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

#[tokio::test]
async fn scripted_executor_maps_calls_and_runs_on_spawn() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());

    let claude_hook_hits = Arc::new(AtomicUsize::new(0));
    let claude_hits_clone = Arc::clone(&claude_hook_hits);
    let hello_path = dir.path().join("hello.txt");
    let hello_path_clone = hello_path.clone();

    let exec = Arc::new(
        ScriptedExecutor::new(
            &fixtures_root(),
            vec![
                ScriptedCall {
                    program: "claude".to_owned(),
                    fixture_id: "claude/ok".to_owned(),
                    exit_code: None,
                    on_spawn: Some(Arc::new(move |spec| {
                        assert_eq!(spec.program, "claude");
                        claude_hits_clone.fetch_add(1, Ordering::SeqCst);
                    })),
                },
                ScriptedCall {
                    program: "agy".to_owned(),
                    fixture_id: "agy/neon-xhigh-ok".to_owned(),
                    exit_code: Some(0),
                    on_spawn: Some(Arc::new(move |spec| {
                        assert_eq!(spec.program, "agy");
                        fs::write(&hello_path_clone, "hola maestro").expect("write hello.txt");
                    })),
                },
                ScriptedCall {
                    program: "claude".to_owned(),
                    fixture_id: "claude/resume".to_owned(),
                    exit_code: None,
                    on_spawn: None,
                },
            ],
        )
        .unwrap(),
    );

    let sup = Supervisor::new(
        exec.clone(),
        store.clone(),
        store,
        test_guard(),
        Arc::new(AgyPermits::new(3, 2).unwrap()),
        Arc::new(ClaudePermits::new(1).unwrap()),
        McpCatalog::empty(),
        dir.path().to_path_buf(),
        SupervisorConfig::default(),
    );

    let proj = ProjectId::new("proj-scripted").unwrap();
    let job = JobId::new("job-scripted-1").unwrap();

    // 1. First Claude call -> claude/ok
    let r1 = sup
        .run_step_with(
            StepRun {
                project: proj.clone(),
                job: job.clone(),
                step: StepId::new("summarize").unwrap(),
                adapter: Arc::new(ClaudeAdapter),
                prompt: "step 1".to_owned(),
                model_slug: "claude-opus-5-5".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
                repos: Vec::new(),
            },
            LlmPolicy::default(),
            CancellationToken::new(),
        )
        .await;
    assert!(r1.result.is_success());
    assert_eq!(r1.result.response_text.as_deref(), Some("OK"));
    assert_eq!(claude_hook_hits.load(Ordering::SeqCst), 1);

    // 2. First agy call -> agy/neon-xhigh-ok + on_spawn creates hello.txt
    let r2 = sup
        .run_step_with(
            StepRun {
                project: proj.clone(),
                job: job.clone(),
                step: StepId::new("implement").unwrap(),
                adapter: Arc::new(AgyAdapter),
                prompt: "step 2".to_owned(),
                model_slug: "gemini-4-neon-xhigh".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
                repos: Vec::new(),
            },
            LlmPolicy::default(),
            CancellationToken::new(),
        )
        .await;
    assert!(r2.result.is_success());
    assert_eq!(r2.result.response_text.as_deref(), Some("OK\n"));
    assert_eq!(fs::read_to_string(&hello_path).unwrap(), "hola maestro");

    // 3. Second Claude call -> claude/resume
    let r3 = sup
        .run_step_with(
            StepRun {
                project: proj.clone(),
                job: job.clone(),
                step: StepId::new("followup").unwrap(),
                adapter: Arc::new(ClaudeAdapter),
                prompt: "step 3".to_owned(),
                model_slug: "claude-opus-5-5".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
                repos: Vec::new(),
            },
            LlmPolicy::default(),
            CancellationToken::new(),
        )
        .await;
    assert!(r3.result.is_success());
    assert_eq!(r3.result.response_text.as_deref(), Some("OK2"));

    // 4. Exhausted program queue fails cleanly without panicking.
    let r4 = sup
        .run_step_with(
            StepRun {
                project: proj,
                job,
                step: StepId::new("extra").unwrap(),
                adapter: Arc::new(ClaudeAdapter),
                prompt: "step 4".to_owned(),
                model_slug: "claude-opus-5-5".to_owned(),
                resume: None,
                mcp_servers: vec![],
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
                repos: Vec::new(),
            },
            LlmPolicy::default(),
            CancellationToken::new(),
        )
        .await;
    assert_eq!(r4.result.outcome, Outcome::Failure(ErrorCode::Unknown));

    let spawned = exec.spawned();
    assert_eq!(spawned.len(), 3);
    assert_eq!(spawned[0].program, "claude");
    assert_eq!(spawned[1].program, "agy");
    assert_eq!(spawned[2].program, "claude");
}
