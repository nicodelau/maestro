use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use maestro_adapters::{
    Adapter, AgyAdapter, ClaudeAdapter, Invocation, AGY_QUOTA_EXHAUSTED_DETAIL,
};
use maestro_core::{
    AgentKind, Allowlist, Control, ControlOrigin, ControlQueue, ErrorCode, Event, ExitStatusInfo,
    JobId, JobStatus, Notifier, NotifyEvent, NotifyKind, Outcome, Profile, ProfileGuard,
    ProjectConfig, ProjectId, ResumeRequest, RoleBackend, RoleRequest, SessionRegistry, StepBudget,
    StepId,
};
use maestro_engine::{
    parse_and_validate, preflight, run_job, JobDeps, JobEnv, RunInputs, ValidationContext,
};
use maestro_notify::{Detail, NotifyConfig, NtfyNotifier, RecordingTransport, UreqTransport};
use maestro_router::{
    candidates, next_candidate, validate_allowed_tool, Dispatcher, Role, RouterConfig,
};
use maestro_store::Store;
use maestro_supervisor::{
    AgyPermits, ClaudePermits, Executor, FakeExecutor, McpCatalog, ProcessSlots, ScriptedCall,
    ScriptedExecutor, SlotLimits, Supervisor, SupervisorConfig,
};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

fn fixtures_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures")
}

fn router_yaml_personal() -> RouterConfig {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../profiles/personal/router.yaml");
    let raw = fs::read_to_string(path).unwrap();
    RouterConfig::from_yaml(&raw).unwrap()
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

fn make_supervisor(
    executor: Arc<dyn Executor>,
    store: Arc<Store>,
    state_dir: &Path,
) -> Arc<Supervisor> {
    Arc::new(Supervisor::new(
        executor,
        store.clone(),
        store,
        test_guard(),
        Arc::new(AgyPermits::new(3, 2).unwrap()),
        Arc::new(ClaudePermits::new(1).unwrap()),
        McpCatalog::empty(),
        state_dir.to_path_buf(),
        SupervisorConfig::default(),
    ))
}

fn make_notifier() -> (Arc<RecordingTransport>, Arc<dyn Notifier>) {
    let transport = Arc::new(RecordingTransport::new());
    let cfg = NotifyConfig::new(
        true,
        "https://ntfy.sh",
        "mae-0123456789abcdef0123456789abcdef",
        Detail::Minimal,
        None,
    );
    let notifier: Arc<dyn Notifier> = Arc::new(NtfyNotifier::new(cfg, transport.clone()));
    (transport, notifier)
}

fn sample_request(dir: &Path, project: &str, role: &str) -> RoleRequest {
    RoleRequest {
        project: ProjectId::new(project).unwrap(),
        workflow: "hello-e2e".to_owned(),
        job: JobId::new("j20261126-081500-3fa9").unwrap(),
        step: StepId::new("step-1").unwrap(),
        role: role.to_owned(),
        attempt: 1,
        prompt: "Original prompt for step".to_owned(),
        mcp: vec![],
        budget: StepBudget {
            tokens: Some(80_000),
            turns: Some(3),
            minutes: 5,
        },
        cwd: dir.to_path_buf(),
        repos: vec![],
        checkpoint: dir.join("checkpoint.json"),
        resume: None,
        extra_allowed_tools: vec![],
    }
}

#[tokio::test]
async fn spec_routes_claude_top_with_strict_mcp_and_default_mode() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let exec = Arc::new(
        ScriptedExecutor::new(
            &fixtures_root(),
            vec![ScriptedCall {
                program: "claude".to_owned(),
                fixture_id: "claude/ok".to_owned(),
                exit_code: None,
                on_spawn: None,
            }],
        )
        .unwrap(),
    );
    let sup = make_supervisor(exec.clone(), store.clone(), dir.path());
    let (_, notifier) = make_notifier();
    let dispatcher = Dispatcher::new(
        router_yaml_personal(),
        sup,
        notifier,
        store,
        Profile::Personal,
    );

    let report = dispatcher
        .run_role(
            sample_request(dir.path(), "proj-spec", "spec"),
            CancellationToken::new(),
        )
        .await;

    assert!(report.result.is_success());
    assert_eq!(report.agent, AgentKind::Claude);
    assert_eq!(report.model_slug, "opus");
    assert!(!report.fell_back);

    let spawned = exec.spawned();
    assert_eq!(spawned.len(), 1);
    assert_eq!(spawned[0].program, "claude");
    assert!(spawned[0].args.contains(&"--strict-mcp-config".to_owned()));
    assert!(spawned[0]
        .args
        .windows(2)
        .any(|w| w == ["--permission-mode", "default"]));
    assert!(spawned[0].args.windows(2).any(|w| w == ["--model", "opus"]));
    assert!(spawned[0]
        .args
        .windows(2)
        .any(|w| w == ["--allowedTools", "Read,Grep,Glob"]));
}

#[tokio::test]
async fn summarize_routes_claude_cheap() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let exec = Arc::new(
        ScriptedExecutor::new(
            &fixtures_root(),
            vec![ScriptedCall {
                program: "claude".to_owned(),
                fixture_id: "claude/ok".to_owned(),
                exit_code: None,
                on_spawn: None,
            }],
        )
        .unwrap(),
    );
    let sup = make_supervisor(exec.clone(), store.clone(), dir.path());
    let (_, notifier) = make_notifier();
    let dispatcher = Dispatcher::new(
        router_yaml_personal(),
        sup,
        notifier,
        store,
        Profile::Personal,
    );

    let report = dispatcher
        .run_role(
            sample_request(dir.path(), "proj-sum", "summarize"),
            CancellationToken::new(),
        )
        .await;

    assert!(report.result.is_success());
    assert_eq!(report.agent, AgentKind::Claude);
    assert_eq!(report.model_slug, "haiku");
    let spawned = exec.spawned();
    assert_eq!(spawned.len(), 1);
    assert!(spawned[0]
        .args
        .windows(2)
        .any(|w| w == ["--model", "haiku"]));
}

#[tokio::test]
async fn implement_routes_agy_neon_without_mcp_config() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let exec = Arc::new(
        ScriptedExecutor::new(
            &fixtures_root(),
            vec![ScriptedCall {
                program: "agy".to_owned(),
                fixture_id: "agy/neon-xhigh-ok".to_owned(),
                exit_code: None,
                on_spawn: None,
            }],
        )
        .unwrap(),
    );
    let sup = make_supervisor(exec.clone(), store.clone(), dir.path());
    let (_, notifier) = make_notifier();
    let dispatcher = Dispatcher::new(
        router_yaml_personal(),
        sup,
        notifier,
        store,
        Profile::Personal,
    );

    let report = dispatcher
        .run_role(
            sample_request(dir.path(), "proj-impl", "implement"),
            CancellationToken::new(),
        )
        .await;

    assert!(report.result.is_success());
    assert_eq!(report.agent, AgentKind::Agy);
    assert_eq!(report.model_slug, "gemini-4-neon-xhigh");
    let spawned = exec.spawned();
    assert_eq!(spawned.len(), 1);
    assert_eq!(spawned[0].program, "agy");
    assert!(!spawned[0].args.iter().any(|a| a.contains("mcp-config")));
}

#[tokio::test]
async fn quota_429_falls_back_same_step_to_agy_neon() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let exec = Arc::new(
        ScriptedExecutor::new(
            &fixtures_root(),
            vec![
                ScriptedCall {
                    program: "claude".to_owned(),
                    fixture_id: "synthetic/claude/quota-429".to_owned(),
                    exit_code: None,
                    on_spawn: None,
                },
                ScriptedCall {
                    program: "agy".to_owned(),
                    fixture_id: "agy/neon-xhigh-ok".to_owned(),
                    exit_code: None,
                    on_spawn: None,
                },
            ],
        )
        .unwrap(),
    );
    let sup = make_supervisor(exec.clone(), store.clone(), dir.path());
    let (_, notifier) = make_notifier();
    let dispatcher = Dispatcher::new(
        router_yaml_personal(),
        sup,
        notifier,
        store,
        Profile::Personal,
    );

    let report = dispatcher
        .run_role(
            sample_request(dir.path(), "proj-q429", "spec"),
            CancellationToken::new(),
        )
        .await;

    assert!(report.result.is_success());
    assert!(report.fell_back);
    assert_eq!(report.agent, AgentKind::Agy);
    assert_eq!(report.model_slug, "gemini-4-neon-xhigh");
    let spawned = exec.spawned();
    assert_eq!(spawned.len(), 2);
    assert_eq!(spawned[0].program, "claude");
    assert_eq!(spawned[1].program, "agy");
}

#[tokio::test]
async fn rate_limit_rejected_falls_back() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let exec = Arc::new(
        ScriptedExecutor::new(
            &fixtures_root(),
            vec![
                ScriptedCall {
                    program: "claude".to_owned(),
                    fixture_id: "synthetic/claude/rate-limit-rejected".to_owned(),
                    exit_code: None,
                    on_spawn: None,
                },
                ScriptedCall {
                    program: "agy".to_owned(),
                    fixture_id: "agy/neon-xhigh-ok".to_owned(),
                    exit_code: None,
                    on_spawn: None,
                },
            ],
        )
        .unwrap(),
    );
    let sup = make_supervisor(exec.clone(), store.clone(), dir.path());
    let (_, notifier) = make_notifier();
    let dispatcher = Dispatcher::new(
        router_yaml_personal(),
        sup,
        notifier,
        store,
        Profile::Personal,
    );

    let report = dispatcher
        .run_role(
            sample_request(dir.path(), "proj-rl", "review"),
            CancellationToken::new(),
        )
        .await;

    assert!(report.result.is_success());
    assert!(report.fell_back);
    assert_eq!(report.agent, AgentKind::Agy);
}

#[tokio::test]
async fn fallback_notifies_once_and_emits_fallback_triggered() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let exec = Arc::new(
        ScriptedExecutor::new(
            &fixtures_root(),
            vec![
                ScriptedCall {
                    program: "claude".to_owned(),
                    fixture_id: "synthetic/claude/quota-429".to_owned(),
                    exit_code: None,
                    on_spawn: None,
                },
                ScriptedCall {
                    program: "agy".to_owned(),
                    fixture_id: "agy/neon-xhigh-ok".to_owned(),
                    exit_code: None,
                    on_spawn: None,
                },
            ],
        )
        .unwrap(),
    );
    let sup = make_supervisor(exec, store.clone(), dir.path());
    let (transport, notifier) = make_notifier();
    let dispatcher = Dispatcher::new(
        router_yaml_personal(),
        sup,
        notifier,
        store.clone(),
        Profile::Personal,
    );

    let req = sample_request(dir.path(), "proj-fb-ev", "spec");
    let project = req.project.clone();
    let report = dispatcher.run_role(req, CancellationToken::new()).await;
    assert!(report.result.is_success());

    let reqs = transport.requests();
    assert_eq!(reqs.len(), 1);
    assert!(reqs[0].body.contains("fallback"));

    let events = store.events_for_project(&project, 0, 200).unwrap();
    assert!(events.iter().any(|env| matches!(
        &env.event,
        Event::FallbackTriggered {
            from: AgentKind::Claude,
            to: AgentKind::Agy,
            code: ErrorCode::QuotaExhausted,
            ..
        }
    )));
}

#[tokio::test]
async fn fallback_prompt_has_checkpoint_no_transcript_no_resume() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let exec = Arc::new(
        ScriptedExecutor::new(
            &fixtures_root(),
            vec![
                ScriptedCall {
                    program: "claude".to_owned(),
                    fixture_id: "synthetic/claude/quota-429".to_owned(),
                    exit_code: None,
                    on_spawn: None,
                },
                ScriptedCall {
                    program: "agy".to_owned(),
                    fixture_id: "agy/neon-xhigh-ok".to_owned(),
                    exit_code: None,
                    on_spawn: None,
                },
            ],
        )
        .unwrap(),
    );
    let sup = make_supervisor(exec.clone(), store.clone(), dir.path());
    let (_, notifier) = make_notifier();
    let dispatcher = Dispatcher::new(
        router_yaml_personal(),
        sup,
        notifier,
        store.clone(),
        Profile::Personal,
    );

    let mut req = sample_request(dir.path(), "proj-ckpt", "spec");
    fs::write(
        &req.checkpoint,
        r#"{"version":1,"job":"j20261126-081500-3fa9","step":"step-1","role":"spec","attempt":1,"prompt_version":"sha256:abc123","context":[{"ref":"status.txt","sha256":"deadbeef","bytes":42}],"previous":null}"#,
    )
    .unwrap();
    store
        .record(
            AgentKind::Claude,
            "claude-sess-xyz",
            &req.project,
            &req.job,
            &req.step,
            "opus",
        )
        .unwrap();
    req.resume = Some(ResumeRequest {
        agent: AgentKind::Claude,
        external_id: "claude-sess-xyz".to_owned(),
    });

    let report = dispatcher.run_role(req, CancellationToken::new()).await;
    assert!(report.result.is_success());

    let spawned = exec.spawned();
    assert_eq!(spawned.len(), 2);

    // Candidate 0 used --resume, Candidate 1 (agy fallback) must NOT use --conversation.
    assert!(spawned[0].args.contains(&"--resume".to_owned()));
    assert!(!spawned[1].args.contains(&"--conversation".to_owned()));
    assert!(!spawned[1].args.contains(&"--resume".to_owned()));

    let agy_prompt = spawned[1]
        .prompt_arg_index
        .and_then(|idx| spawned[1].args.get(idx))
        .expect("agy prompt arg");
    assert!(agy_prompt.contains("Original prompt for step"));
    assert!(agy_prompt.contains("sha256:abc123"));
    assert!(agy_prompt.contains("QUOTA_EXHAUSTED"));
    assert!(!agy_prompt.contains("claude-sess-xyz"));
}

#[tokio::test]
async fn auth_policy_model_timeout_unknown_never_fall_back() {
    for (fixture_id, expected_code) in [
        ("synthetic/claude/auth-401", ErrorCode::AuthRequired),
        ("synthetic/claude/auth-403", ErrorCode::AuthRequired),
        ("claude/badmodel", ErrorCode::AdapterUnsupported),
        (
            "synthetic/claude/permission-denied",
            ErrorCode::PolicyDenied,
        ),
    ] {
        let dir = TempDir::new().unwrap();
        let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
        let exec = Arc::new(
            ScriptedExecutor::new(
                &fixtures_root(),
                vec![ScriptedCall {
                    program: "claude".to_owned(),
                    fixture_id: fixture_id.to_owned(),
                    exit_code: None,
                    on_spawn: None,
                }],
            )
            .unwrap(),
        );
        let sup = make_supervisor(exec.clone(), store.clone(), dir.path());
        let (transport, notifier) = make_notifier();
        let dispatcher = Dispatcher::new(
            router_yaml_personal(),
            sup,
            notifier,
            store,
            Profile::Personal,
        );

        let report = dispatcher
            .run_role(
                sample_request(dir.path(), "proj-nofb", "spec"),
                CancellationToken::new(),
            )
            .await;

        assert_eq!(
            report.result.outcome,
            Outcome::Failure(expected_code),
            "unexpected outcome for {fixture_id}"
        );
        assert!(!report.fell_back);
        assert_eq!(exec.spawned().len(), 1);
        assert!(transport.requests().is_empty());
    }

    let cfg = router_yaml_personal();
    for code in [ErrorCode::Timeout, ErrorCode::Unknown] {
        assert_eq!(next_candidate(&cfg, Role::Spec, 0, code), None);
    }
}

#[tokio::test]
async fn at_most_one_fallback_hop() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());

    let yaml = r#"
models:
  claude.top: opus
  agy.neon: gemini-4-neon-xhigh
  claude.cheap: haiku
roles:
  spec: [claude@claude.top, agy@agy.neon, claude@claude.cheap]
limits:
  agy_forbidden_flags: ["-c", "--continue", "--dangerously-skip-permissions"]
fallback_on: [QUOTA_EXHAUSTED]
"#;
    let cfg = RouterConfig::from_yaml(yaml).unwrap();

    // Even if candidate 1 also fails with QUOTA_EXHAUSTED, dispatcher stops after 1 hop (2 spawns total).
    let exec = Arc::new(
        ScriptedExecutor::new(
            &fixtures_root(),
            vec![
                ScriptedCall {
                    program: "claude".to_owned(),
                    fixture_id: "synthetic/claude/quota-429".to_owned(),
                    exit_code: None,
                    on_spawn: None,
                },
                ScriptedCall {
                    program: "agy".to_owned(),
                    fixture_id: "synthetic/agy/error-other".to_owned(),
                    exit_code: None,
                    on_spawn: None,
                },
            ],
        )
        .unwrap(),
    );
    let sup = make_supervisor(exec.clone(), store.clone(), dir.path());
    let (transport, notifier) = make_notifier();
    let dispatcher = Dispatcher::new(cfg, sup, notifier, store, Profile::Personal);

    let report = dispatcher
        .run_role(
            sample_request(dir.path(), "proj-onehop", "spec"),
            CancellationToken::new(),
        )
        .await;

    assert!(!report.result.is_success());
    assert!(report.fell_back);
    assert_eq!(exec.spawned().len(), 2);
    assert_eq!(transport.requests().len(), 1);
}

#[tokio::test]
async fn grok_candidate_unsupported_unless_enabled() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let yaml_disabled = r#"
models:
  claude.top: opus
roles:
  classify: [grok]
grok:
  enabled: false
limits:
  agy_forbidden_flags: ["-c", "--continue", "--dangerously-skip-permissions"]
fallback_on: [QUOTA_EXHAUSTED]
"#;
    let cfg = RouterConfig::from_yaml(yaml_disabled).unwrap();
    let list = candidates(&cfg, Role::Classify).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].agent, AgentKind::Grok);

    let exec = Arc::new(FakeExecutor::from_lines(vec![], 0));
    let sup = make_supervisor(exec.clone(), store.clone(), dir.path());
    let (_, notifier) = make_notifier();
    let dispatcher = Dispatcher::new(cfg, sup, notifier, store, Profile::Personal);

    let report = dispatcher
        .run_role(
            sample_request(dir.path(), "proj-grok", "classify"),
            CancellationToken::new(),
        )
        .await;

    assert_eq!(
        report.result.outcome,
        Outcome::Failure(ErrorCode::AdapterUnsupported)
    );
    assert_eq!(exec.spawn_count(), 0);
}

#[tokio::test]
async fn fallback_agy_counts_against_slots() {
    let dir = TempDir::new().unwrap();
    let lock_dir = dir.path().join("locks");
    let slots = Arc::new(
        ProcessSlots::open(
            &lock_dir,
            SlotLimits {
                agy_profile: 3,
                agy_project: 2,
                claude_profile: 1,
            },
        )
        .unwrap(),
    );

    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let exec = Arc::new(
        ScriptedExecutor::new(
            &fixtures_root(),
            vec![
                ScriptedCall {
                    program: "claude".to_owned(),
                    fixture_id: "synthetic/claude/quota-429".to_owned(),
                    exit_code: None,
                    on_spawn: None,
                },
                ScriptedCall {
                    program: "agy".to_owned(),
                    fixture_id: "agy/neon-xhigh-ok".to_owned(),
                    exit_code: None,
                    on_spawn: None,
                },
            ],
        )
        .unwrap(),
    );

    let sup = Arc::new(
        Supervisor::new(
            exec.clone(),
            store.clone(),
            store.clone(),
            test_guard(),
            Arc::new(AgyPermits::new(3, 2).unwrap()),
            Arc::new(ClaudePermits::new(1).unwrap()),
            McpCatalog::empty(),
            dir.path().to_path_buf(),
            SupervisorConfig::default(),
        )
        .with_slots(slots.clone()),
    );

    let (_, notifier) = make_notifier();
    let dispatcher = Arc::new(Dispatcher::new(
        router_yaml_personal(),
        sup,
        notifier,
        store,
        Profile::Personal,
    ));

    let project = ProjectId::new("proj-slots").unwrap();
    let cancel_holds = CancellationToken::new();
    let g1 = slots
        .acquire(AgentKind::Agy, &project, &cancel_holds)
        .await
        .unwrap();
    let g2 = slots
        .acquire(AgentKind::Agy, &project, &cancel_holds)
        .await
        .unwrap();

    let req = sample_request(dir.path(), "proj-slots", "spec");
    let disp_clone = dispatcher.clone();
    let handle =
        tokio::spawn(async move { disp_clone.run_role(req, CancellationToken::new()).await });

    // Claude runs immediately, then fallback to agy must wait on the 2/project agy slot cap.
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(exec.spawned().len(), 1);
    assert!(!handle.is_finished());

    drop(g1);
    let report = handle.await.unwrap();
    drop(g2);

    assert!(report.result.is_success());
    assert!(report.fell_back);
    assert_eq!(exec.spawned().len(), 2);
}

fn engine_guard(repo_root: &Path) -> ProfileGuard {
    let allowlist = Allowlist {
        profile: Profile::Personal,
        binaries: vec!["claude".to_owned(), "agy".to_owned(), "git".to_owned()],
        mcp: vec![],
        repos: vec![format!("{}/*", repo_root.parent().unwrap().display())],
        workflow_dirs: vec!["workflows/personal".to_owned()],
    };
    ProfileGuard::new(Profile::Personal, allowlist)
        .unwrap()
        .with_base_dir(repo_root)
}

fn engine_env(repo_root: &Path, project_str: &str, job_str: &str) -> JobEnv {
    let project = ProjectConfig {
        id: ProjectId::new(project_str).unwrap(),
        name: "Integration Proj".to_owned(),
        profile: Profile::Personal,
        repo: Some(repo_root.to_string_lossy().into_owned()),
        default_branch: "main".to_owned(),
        workflows: vec![],
        router: None,
        mcp: vec![],
        budget: None,
        layout: "default".to_owned(),
        memory: None,
        notify: None,
        ..Default::default()
    };
    JobEnv {
        profile: Profile::Personal,
        project,
        repo_root: repo_root.to_path_buf(),
        job: JobId::new(job_str).unwrap(),
        guard: engine_guard(repo_root),
        ticket: None,
        cwd_repo: None,
        job_repos: Vec::new(),
        repo_mounts: Vec::new(),
        locked_other_repos: std::collections::HashSet::new(),
    }
}

fn parse_engine_plan(yaml: &str, repo_root: &Path) -> maestro_engine::RunPlan {
    let guard = engine_guard(repo_root);
    let origin = repo_root.join("workflows/personal/inline.yaml");
    let ctx = ValidationContext {
        guard: &guard,
        allowed_dirs: &[repo_root.join("workflows/personal")],
    };
    let wf = parse_and_validate(yaml, &origin, &ctx).expect("inline workflow must validate");
    let (plan, _) = preflight(&wf, RunInputs::default(), &guard).expect("preflight must succeed");
    plan
}

#[tokio::test]
async fn approval_rerun_resumes_recorded_session_after_policy_denied() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    let yaml = r#"
name: perm-resume-e2e
profile: personal
steps:
  - id: plan
    role: spec
    out: plan.md
"#;
    let plan = parse_engine_plan(yaml, &repo);

    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let exec = Arc::new(
        ScriptedExecutor::new(
            &fixtures_root(),
            vec![
                ScriptedCall {
                    program: "claude".to_owned(),
                    fixture_id: "synthetic/claude/permission-denied".to_owned(),
                    exit_code: None,
                    on_spawn: None,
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
    let sup = make_supervisor(exec.clone(), store.clone(), dir.path());
    let (_, notifier) = make_notifier();
    let dispatcher = Arc::new(Dispatcher::new(
        router_yaml_personal(),
        sup,
        notifier.clone(),
        store.clone(),
        Profile::Personal,
    ));

    let job = JobId::new("j-perm-e2e-1").unwrap();
    let project = ProjectId::new("proj-perm-e2e").unwrap();
    let store_bg = store.clone();
    let job_bg = job.clone();
    let bg = tokio::spawn(async move {
        for _ in 0..200 {
            let pending = store_bg.pending_approvals(None).unwrap();
            if let Some(row) = pending.into_iter().find(|r| r.job == job_bg) {
                assert!(row
                    .summary
                    .contains("Bash(cargo test --workspace --arg=NEVER_LEAK_INPUT_1)"));
                assert!(!row.summary.contains("NEVER_LEAK_INPUT_2"));
                assert!(!row.summary.contains("/tmp/never-leak-path.txt"));
                store_bg
                    .enqueue(
                        &job_bg,
                        Control::Approve {
                            approval_id: row.id,
                        },
                        ControlOrigin::Cli,
                    )
                    .unwrap();
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        false
    });

    let deps = JobDeps {
        sink: store.clone(),
        shell: Arc::new(FakeExecutor::from_lines(vec![], 0)),
        roles: dispatcher,
        controls: store.clone(),
        idempotency: store.clone(),
        notifier,
    };

    let report = run_job(
        plan,
        engine_env(&repo, project.as_str(), job.as_str()),
        deps,
        CancellationToken::new(),
    )
    .await;

    assert!(bg.await.unwrap(), "approval was never requested");
    assert_eq!(report.status, JobStatus::Done);

    let session_id = "00000000-0000-4000-8000-000000000001";
    assert!(store.is_recorded(AgentKind::Claude, session_id).unwrap());

    let spawned = exec.spawned();
    assert_eq!(spawned.len(), 2);
    assert_eq!(spawned[0].program, "claude");
    assert_eq!(spawned[1].program, "claude");
    assert!(spawned[1]
        .args
        .windows(2)
        .any(|w| w == ["--resume", session_id]));

    let allowed_idx = spawned[1]
        .args
        .iter()
        .position(|a| a == "--allowedTools")
        .expect("--allowedTools present on rerun");
    let allowed_val = &spawned[1].args[allowed_idx + 1];
    let allowed_list: Vec<&str> = allowed_val.split(',').collect();
    assert!(allowed_list.contains(&"Read"));
    assert!(allowed_list.contains(&"Bash(cargo test --workspace --arg=NEVER_LEAK_INPUT_1)"));
    assert!(!allowed_list.contains(&"Bash"));
    assert!(!allowed_list.contains(&"Write"));
    assert!(!allowed_val.contains("/tmp/never-leak-path.txt"));

    let rerun_stdin = spawned[1].stdin.as_deref().unwrap_or("");
    assert!(
        rerun_stdin.contains("permission granted") && rerun_stdin.contains("continue"),
        "expected non-empty continuation prompt on stdin, got '{rerun_stdin}'"
    );

    assert_eq!(
        fs::read_to_string(repo.join(".maestro/j-perm-e2e-1/plan.md")).unwrap(),
        "OK2"
    );
    assert_eq!(store.job(&job).unwrap().unwrap().status, JobStatus::Done);

    let events = store.events_for_project(&project, 0, 500).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.event, Event::JobCreated { .. }))
            .count(),
        1
    );
    assert!(events.iter().any(|e| matches!(
        &e.event,
        Event::PermissionDenied {
            agent: AgentKind::Claude,
            tools,
        } if tools == &vec!["Bash".to_owned(), "Write".to_owned()]
    )));
    for ev in &events {
        let json = serde_json::to_string(ev).unwrap();
        assert!(
            !json.contains("NEVER_LEAK_INPUT"),
            "event leaked input: {json}"
        );
        assert!(
            !json.contains("/tmp/never-leak-path.txt"),
            "event leaked denied path: {json}"
        );
    }
    assert!(events.iter().any(|e| matches!(
        &e.event,
        Event::ProcessSpawned { argv, .. }
            if argv.as_slice().iter().any(|a| a.contains("Bash(<sha256:"))
    )));
}

#[tokio::test]
async fn ntfy_transport_error_never_contains_topic() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);

    let secret_topic = "mae-deadbeef0123456789abcdef01234567";
    let secret_token = "tk_secret_never_leak_9999";
    let cfg = NotifyConfig::new(
        true,
        format!("http://{addr}"),
        secret_topic,
        Detail::Minimal,
        Some(secret_token.to_owned()),
    );
    let notifier: Arc<dyn Notifier> =
        Arc::new(NtfyNotifier::new(cfg, Arc::new(UreqTransport::new())));

    let project = ProjectId::new("proj-ntfy-noleak").unwrap();
    let direct_err = notifier
        .notify(&NotifyEvent {
            kind: NotifyKind::Test,
            profile: Profile::Personal,
            project: project.clone(),
            workflow: "wf".to_owned(),
            job: JobId::new("j-ntfy-1").unwrap(),
            step: None,
            code: None,
            approval_id: None,
            tokens_total: None,
            ticket: None,
        })
        .expect_err("closed loopback port must return a network transport error");
    assert_eq!(direct_err.code, ErrorCode::Network);
    assert!(
        !direct_err.message.contains(secret_topic),
        "transport error leaked topic: {}",
        direct_err.message
    );
    assert!(
        !direct_err.message.contains(secret_token),
        "transport error leaked token: {}",
        direct_err.message
    );

    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let exec = Arc::new(
        ScriptedExecutor::new(
            &fixtures_root(),
            vec![
                ScriptedCall {
                    program: "claude".to_owned(),
                    fixture_id: "synthetic/claude/quota-429".to_owned(),
                    exit_code: None,
                    on_spawn: None,
                },
                ScriptedCall {
                    program: "agy".to_owned(),
                    fixture_id: "agy/neon-xhigh-ok".to_owned(),
                    exit_code: None,
                    on_spawn: None,
                },
            ],
        )
        .unwrap(),
    );
    let sup = make_supervisor(exec, store.clone(), dir.path());
    let dispatcher = Dispatcher::new(
        router_yaml_personal(),
        sup,
        notifier,
        store.clone(),
        Profile::Personal,
    );

    let req = sample_request(dir.path(), project.as_str(), "spec");
    let report = dispatcher.run_role(req, CancellationToken::new()).await;
    assert!(report.result.is_success());
    assert!(report.fell_back);

    let events = store.events_for_project(&project, 0, 200).unwrap();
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
    for ev in &events {
        let json = serde_json::to_string(ev).unwrap();
        assert!(!json.contains(secret_topic), "event leaked topic: {json}");
        assert!(!json.contains(secret_token), "event leaked token: {json}");
    }
}

#[tokio::test]
async fn agy_resource_exhausted_detail_and_not_retried() {
    let stdout = fs::read_to_string(fixtures_root().join("agy/quota-exhausted.jsonl")).unwrap();
    let stderr =
        fs::read_to_string(fixtures_root().join("agy/quota-exhausted.stderr.txt")).unwrap();
    let mut parser = AgyAdapter.new_parser("gemini-4-neon-xhigh");
    for line in stdout.lines() {
        let _ = parser.feed_line(line);
    }
    let parsed = parser.finish(ExitStatusInfo::exited(3), &stderr, 1_000);
    assert_eq!(parsed.outcome, Outcome::Failure(ErrorCode::Unknown));
    assert_eq!(
        parsed.error_detail.as_deref(),
        Some(AGY_QUOTA_EXHAUSTED_DETAIL)
    );
    assert_eq!(AGY_QUOTA_EXHAUSTED_DETAIL, "agy quota exhausted (429)");

    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    let yaml = r#"
name: agy-429-no-retry
profile: personal
steps:
  - id: prep
    role: summarize
    out: prep.md
  - id: work
    role: implement
    on_fail: { retry_with: prep, max: 1 }
"#;
    let plan = parse_engine_plan(yaml, &repo);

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
                    program: "agy".to_owned(),
                    fixture_id: "agy/quota-exhausted".to_owned(),
                    exit_code: None,
                    on_spawn: None,
                },
            ],
        )
        .unwrap(),
    );
    let sup = make_supervisor(exec.clone(), store.clone(), dir.path());
    let (_, notifier) = make_notifier();
    let dispatcher = Arc::new(Dispatcher::new(
        router_yaml_personal(),
        sup,
        notifier.clone(),
        store.clone(),
        Profile::Personal,
    ));

    let deps = JobDeps {
        sink: store.clone(),
        shell: Arc::new(FakeExecutor::from_lines(vec![], 0)),
        roles: dispatcher,
        controls: store.clone(),
        idempotency: store,
        notifier,
    };

    let report = run_job(
        plan,
        engine_env(&repo, "proj-agy-429", "j-agy-429-1"),
        deps,
        CancellationToken::new(),
    )
    .await;

    assert_eq!(report.status, JobStatus::Blocked);
    assert_eq!(report.code, Some(ErrorCode::Unknown));
    assert_eq!(report.failed_step, Some(StepId::new("work").unwrap()));
    assert_eq!(exec.spawned().len(), 2);
}

#[tokio::test]
async fn fallback_to_disabled_grok_preserves_primary_error() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let yaml = r#"
models:
  claude.top: opus
roles:
  spec: [claude@claude.top, grok]
grok:
  enabled: false
limits:
  agy_forbidden_flags: ["-c", "--continue", "--dangerously-skip-permissions"]
fallback_on: [QUOTA_EXHAUSTED]
"#;
    let cfg = RouterConfig::from_yaml(yaml).unwrap();
    let exec = Arc::new(
        ScriptedExecutor::new(
            &fixtures_root(),
            vec![ScriptedCall {
                program: "claude".to_owned(),
                fixture_id: "synthetic/claude/quota-429".to_owned(),
                exit_code: None,
                on_spawn: None,
            }],
        )
        .unwrap(),
    );
    let sup = make_supervisor(exec.clone(), store.clone(), dir.path());
    let (_, notifier) = make_notifier();
    let dispatcher = Dispatcher::new(cfg, sup, notifier, store, Profile::Personal);

    let report = dispatcher
        .run_role(
            sample_request(dir.path(), "proj-m2-grok", "spec"),
            CancellationToken::new(),
        )
        .await;

    assert_eq!(
        report.result.outcome,
        Outcome::Failure(ErrorCode::QuotaExhausted)
    );
    assert_eq!(report.agent, AgentKind::Claude);
    assert!(!report.fell_back);
    assert_eq!(exec.spawned().len(), 1);
}

#[tokio::test]
async fn approval_rm_glob_is_blocked_not_prefix() {
    // 1. Parser must NOT fall back to prefix wildcards like `Bash(rm:*)` or `Bash(gh pr:*)`.
    let mut parser = ClaudeAdapter.new_parser("opus");
    parser.feed_line(
        r#"{"type":"system","subtype":"init","cwd":"/repo","model":"opus","session_id":"00000000-0000-4000-8000-000000000010","permissionMode":"default","apiKeySource":"none"}"#,
    );
    parser.feed_line(
        r#"{"type":"result","subtype":"success","is_error":false,"num_turns":1,"session_id":"00000000-0000-4000-8000-000000000010","result":"denied","usage":{"input_tokens":10,"output_tokens":5},"permission_denials":[{"tool_name":"Bash","tool_input":{"command":"rm -rf x/*"}},{"tool_name":"Bash","tool_input":{"command":"gh pr merge 1 (x)"}}]}"#,
    );
    let parsed = parser.finish(ExitStatusInfo::exited(0), "", 20);
    assert_eq!(parsed.outcome, Outcome::Failure(ErrorCode::PolicyDenied));
    assert_eq!(parsed.permission_denials, vec!["Bash", "Bash"]);
    assert!(
        parsed.denied_tool_rules.is_empty(),
        "expected no prefix rule, got {:?}",
        parsed.denied_tool_rules
    );

    // 2. Approving an un-representable Bash glob denial blocks directly without re-running Claude.
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    let yaml = r#"
name: perm-rm-glob
profile: personal
steps:
  - id: plan
    role: spec
    out: plan.md
"#;
    let plan = parse_engine_plan(yaml, &repo);

    let init_line = r#"{"type":"system","subtype":"init","cwd":"/repo","session_id":"00000000-0000-4000-8000-000000000011","model":"opus","permissionMode":"default","apiKeySource":"none"}"#;
    let result_line = r#"{"type":"result","subtype":"success","is_error":false,"num_turns":1,"session_id":"00000000-0000-4000-8000-000000000011","result":"denied","usage":{"input_tokens":15,"output_tokens":5},"permission_denials":[{"tool_name":"Bash","tool_input":{"command":"rm -rf x/*"}}]}"#;
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let exec = Arc::new(FakeExecutor::from_lines(
        vec![init_line.to_owned(), result_line.to_owned()],
        0,
    ));
    let sup = make_supervisor(exec.clone(), store.clone(), dir.path());
    let (_, notifier) = make_notifier();
    let dispatcher = Arc::new(Dispatcher::new(
        router_yaml_personal(),
        sup,
        notifier.clone(),
        store.clone(),
        Profile::Personal,
    ));

    let job = JobId::new("j-perm-rm-1").unwrap();
    let project = ProjectId::new("proj-perm-rm").unwrap();
    let store_bg = store.clone();
    let job_bg = job.clone();
    let bg = tokio::spawn(async move {
        for _ in 0..200 {
            let pending = store_bg.pending_approvals(None).unwrap();
            if let Some(row) = pending.into_iter().find(|r| r.job == job_bg) {
                store_bg
                    .enqueue(
                        &job_bg,
                        Control::Approve {
                            approval_id: row.id,
                        },
                        ControlOrigin::Cli,
                    )
                    .unwrap();
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        false
    });

    let deps = JobDeps {
        sink: store.clone(),
        shell: Arc::new(FakeExecutor::from_lines(vec![], 0)),
        roles: dispatcher,
        controls: store.clone(),
        idempotency: store.clone(),
        notifier,
    };

    let report = run_job(
        plan,
        engine_env(&repo, project.as_str(), job.as_str()),
        deps,
        CancellationToken::new(),
    )
    .await;

    assert!(bg.await.unwrap(), "approval was never requested");
    assert_eq!(report.status, JobStatus::Blocked);
    assert_eq!(report.code, Some(ErrorCode::PolicyDenied));
    assert_eq!(
        exec.spawn_count(),
        1,
        "must not re-run Claude when denied_tool_rules is empty"
    );
    assert_eq!(store.job(&job).unwrap().unwrap().status, JobStatus::Blocked);
}

#[tokio::test]
async fn approval_multiedit_and_webfetch_bare_are_blocked() {
    let dir = TempDir::new().unwrap();
    let store_check = Store::open_in_memory(Profile::Personal).unwrap();
    let mcp = dir.path().join("mcp.json");

    // 1. Bare non-read tools are rejected by both router and adapter validators; Read/Grep/Glob pass.
    for tool in ["MultiEdit", "NotebookEdit", "WebFetch"] {
        let err_router = validate_allowed_tool(tool).unwrap_err();
        assert_eq!(err_router.code, ErrorCode::ConfigInvalid);

        let allowed = vec![tool.to_owned()];
        let inv = Invocation {
            prompt: "continue",
            model_slug: "opus",
            max_turns: Some(3),
            timeout: Duration::from_secs(60),
            resume: None,
            mcp_config: Some(&mcp),
            allowed_tools: &allowed,
            permission_mode: Some("default"),
            cwd: dir.path(),
            repos: &[],
        };
        let err_adapter = ClaudeAdapter.build_command(&inv, &store_check).unwrap_err();
        assert_eq!(err_adapter.code, ErrorCode::PolicyDenied);
    }

    for read_tool in ["Read", "Grep", "Glob"] {
        assert!(validate_allowed_tool(read_tool).is_ok());
        let allowed = vec![read_tool.to_owned()];
        let inv = Invocation {
            prompt: "inspect",
            model_slug: "opus",
            max_turns: Some(3),
            timeout: Duration::from_secs(60),
            resume: None,
            mcp_config: Some(&mcp),
            allowed_tools: &allowed,
            permission_mode: Some("default"),
            cwd: dir.path(),
            repos: &[],
        };
        assert!(ClaudeAdapter.build_command(&inv, &store_check).is_ok());
    }

    // 2. MultiEdit and WebFetch denials yield empty denied_tool_rules and block without re-running.
    let cases = [
        (
            "MultiEdit",
            r#"{"file_path":"src/lib.rs","edits":[]}"#,
            "proj-me",
            "j-perm-me-1",
        ),
        (
            "WebFetch",
            r#"{"url":"https://example.com"}"#,
            "proj-wf",
            "j-perm-wf-1",
        ),
    ];

    for (tool_name, tool_input_json, project_str, job_str) in cases {
        let init_line = r#"{"type":"system","subtype":"init","cwd":"/repo","session_id":"00000000-0000-4000-8000-000000000012","model":"opus","permissionMode":"default","apiKeySource":"none"}"#;
        let result_line = format!(
            r#"{{"type":"result","subtype":"success","is_error":false,"num_turns":1,"session_id":"00000000-0000-4000-8000-000000000012","result":"denied","usage":{{"input_tokens":10,"output_tokens":5}},"permission_denials":[{{"tool_name":"{tool_name}","tool_input":{tool_input_json}}}]}}"#
        );

        let mut parser = ClaudeAdapter.new_parser("opus");
        parser.feed_line(init_line);
        parser.feed_line(&result_line);
        let parsed = parser.finish(ExitStatusInfo::exited(0), "", 15);
        assert_eq!(parsed.outcome, Outcome::Failure(ErrorCode::PolicyDenied));
        assert_eq!(parsed.permission_denials, vec![tool_name]);
        assert!(
            parsed.denied_tool_rules.is_empty(),
            "bare {tool_name} must not produce a rule, got {:?}",
            parsed.denied_tool_rules
        );

        let case_dir = TempDir::new().unwrap();
        let repo = case_dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();

        let yaml = r#"
name: perm-bare-deny
profile: personal
steps:
  - id: plan
    role: spec
    out: plan.md
"#;
        let plan = parse_engine_plan(yaml, &repo);

        let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
        let exec = Arc::new(FakeExecutor::from_lines(
            vec![init_line.to_owned(), result_line],
            0,
        ));
        let sup = make_supervisor(exec.clone(), store.clone(), case_dir.path());
        let (_, notifier) = make_notifier();
        let dispatcher = Arc::new(Dispatcher::new(
            router_yaml_personal(),
            sup,
            notifier.clone(),
            store.clone(),
            Profile::Personal,
        ));

        let job = JobId::new(job_str).unwrap();
        let project = ProjectId::new(project_str).unwrap();
        let store_bg = store.clone();
        let job_bg = job.clone();
        let bg = tokio::spawn(async move {
            for _ in 0..200 {
                let pending = store_bg.pending_approvals(None).unwrap();
                if let Some(row) = pending.into_iter().find(|r| r.job == job_bg) {
                    store_bg
                        .enqueue(
                            &job_bg,
                            Control::Approve {
                                approval_id: row.id,
                            },
                            ControlOrigin::Cli,
                        )
                        .unwrap();
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            false
        });

        let deps = JobDeps {
            sink: store.clone(),
            shell: Arc::new(FakeExecutor::from_lines(vec![], 0)),
            roles: dispatcher,
            controls: store.clone(),
            idempotency: store.clone(),
            notifier,
        };

        let report = run_job(
            plan,
            engine_env(&repo, project.as_str(), job.as_str()),
            deps,
            CancellationToken::new(),
        )
        .await;

        assert!(
            bg.await.unwrap(),
            "approval was never requested for {tool_name}"
        );
        assert_eq!(report.status, JobStatus::Blocked);
        assert_eq!(report.code, Some(ErrorCode::PolicyDenied));
        assert_eq!(
            exec.spawn_count(),
            1,
            "must not re-run Claude for bare {tool_name}"
        );
        assert_eq!(store.job(&job).unwrap().unwrap().status, JobStatus::Blocked);
    }
}

#[tokio::test]
async fn dispatcher_converts_legacy_write_rule_and_validates_against_job_roots() {
    let dir = TempDir::new().unwrap();
    let back = dir.path().join("back");
    let front = dir.path().join("front");
    let other = dir.path().join("other");
    fs::create_dir_all(&back).unwrap();
    fs::create_dir_all(&front).unwrap();
    fs::create_dir_all(&other).unwrap();
    let back_c = fs::canonicalize(&back).unwrap();
    let front_c = fs::canonicalize(&front).unwrap();
    let other_c = fs::canonicalize(&other).unwrap();

    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let exec = Arc::new(
        ScriptedExecutor::new(
            &fixtures_root(),
            vec![ScriptedCall {
                program: "claude".to_owned(),
                fixture_id: "claude/ok".to_owned(),
                exit_code: None,
                on_spawn: None,
            }],
        )
        .unwrap(),
    );
    let sup = make_supervisor(exec.clone(), store.clone(), dir.path());
    let (_, notifier) = make_notifier();
    let dispatcher = Dispatcher::new(
        router_yaml_personal(),
        sup,
        notifier,
        store,
        Profile::Personal,
    );

    let mut req = sample_request(&back_c, "proj-f6", "spec");
    req.repos = vec![
        maestro_core::RepoMount {
            name: "back".to_owned(),
            path: back_c.clone(),
            in_job: true,
        },
        maestro_core::RepoMount {
            name: "front".to_owned(),
            path: front_c.clone(),
            in_job: true,
        },
        maestro_core::RepoMount {
            name: "other".to_owned(),
            path: other_c.clone(),
            in_job: false,
        },
    ];
    req.extra_allowed_tools = vec![
        "Write(src/lib.rs)".to_owned(),
        format!(
            "Edit(//{}/app.ts)",
            front_c.to_string_lossy().trim_start_matches('/')
        ),
    ];

    let report = dispatcher
        .run_role(req.clone(), CancellationToken::new())
        .await;
    assert!(report.result.is_success());
    let spawned = exec.spawned();
    assert_eq!(spawned.len(), 1);
    let expected_back = format!(
        "Edit(//{}/src/lib.rs)",
        back_c.to_string_lossy().trim_start_matches('/')
    );
    let expected_front = format!(
        "Edit(//{}/app.ts)",
        front_c.to_string_lossy().trim_start_matches('/')
    );
    let allowed_idx = spawned[0]
        .args
        .iter()
        .position(|a| a == "--allowedTools")
        .expect("--allowedTools present");
    let allowed_val = &spawned[0].args[allowed_idx + 1];
    assert!(allowed_val.contains(&expected_back), "got {allowed_val}");
    assert!(allowed_val.contains(&expected_front), "got {allowed_val}");
    assert!(spawned[0]
        .args
        .windows(2)
        .any(|w| w == ["--permission-mode", "default"]));

    // Out-of-job Edit(//...) is rejected before spawn
    let mut bad_req = req;
    bad_req.extra_allowed_tools = vec![format!(
        "Edit(//{}/nope.rs)",
        other_c.to_string_lossy().trim_start_matches('/')
    )];
    let bad_report = dispatcher.run_role(bad_req, CancellationToken::new()).await;
    assert_eq!(
        bad_report.result.outcome,
        Outcome::Failure(ErrorCode::PolicyDenied)
    );
    assert_eq!(exec.spawned().len(), 1);
}
