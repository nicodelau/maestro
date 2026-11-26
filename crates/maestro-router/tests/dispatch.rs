use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use maestro_core::{
    AgentKind, Allowlist, ErrorCode, Event, JobId, Notifier, Outcome, Profile, ProfileGuard,
    ProjectId, ResumeRequest, RoleBackend, RoleRequest, SessionRegistry, StepBudget, StepId,
};
use maestro_notify::{Detail, NotifyConfig, NtfyNotifier, RecordingTransport};
use maestro_router::{candidates, next_candidate, Dispatcher, Role, RouterConfig};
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
