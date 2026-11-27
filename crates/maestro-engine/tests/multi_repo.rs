use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use maestro_core::{
    AgentKind, Allowlist, Control, ControlOrigin, ControlQueue, ControlRow, ErrorCode, Event,
    EventEnvelope, EventSink, ExecutionResult, ExitStatusInfo, IdempotencyLedger, IdempotencyState,
    JobId, JobStatus, Notifier, NotifyEvent, NotifyKind, Outcome, Profile, ProfileGuard,
    ProjectConfig, ProjectId, RepoConfig, RepoMount, Result, RoleBackend, RoleReport, RoleRequest,
    SkipReason, StepId, TokenUsage,
};
use maestro_engine::exec::approval::format_permission_approval_for_repos;
use maestro_engine::exec::context::{
    build_context_bundle, role_template, ContextRequest, ITEM_MAX_BYTES,
};
use maestro_engine::{
    load_workflow, parse_and_validate, preflight, preflight_with_repos, run_job, JobDeps, JobEnv,
    JobRepo, Role, RunInputs, ValidationContext,
};
use maestro_supervisor::{EnvPolicy, FakeExecutor, RealExecutor};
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
        let mut g = self.events.lock().unwrap();
        let seq = i64::try_from(g.len() + 1).unwrap_or(i64::MAX);
        e.seq = Some(seq);
        g.push(e);
        Ok(seq)
    }
}

#[derive(Default)]
struct FakeControls {
    rows: Mutex<Vec<ControlRow>>,
}

impl ControlQueue for FakeControls {
    fn enqueue(&self, job: &JobId, c: Control, origin: ControlOrigin) -> Result<i64> {
        let mut g = self.rows.lock().unwrap();
        let id = i64::try_from(g.len() + 1).unwrap_or(1);
        g.push(ControlRow {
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
struct FakeLedger;

impl IdempotencyLedger for FakeLedger {
    fn begin(&self, _: &ProjectId, _: &str, _: &JobId, _: &StepId) -> Result<IdempotencyState> {
        Ok(IdempotencyState::Fresh)
    }
    fn restart(&self, _: &ProjectId, _: &str, _: &JobId, _: &StepId) -> Result<()> {
        Ok(())
    }
    fn complete(&self, _: &ProjectId, _: &str) -> Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct FakeNotifier {
    sent: Mutex<Vec<NotifyEvent>>,
}

impl FakeNotifier {
    fn sent(&self) -> Vec<NotifyEvent> {
        self.sent.lock().unwrap().clone()
    }
}

impl Notifier for FakeNotifier {
    fn notify(&self, ev: &NotifyEvent) -> Result<()> {
        self.sent.lock().unwrap().push(ev.clone());
        Ok(())
    }
}

type SideEffect = Arc<dyn Fn(&RoleRequest) + Send + Sync>;

struct HookedRoleBackend {
    responses: Mutex<VecDeque<RoleReport>>,
    requests: Mutex<Vec<RoleRequest>>,
    on_call: Option<SideEffect>,
}

impl HookedRoleBackend {
    fn new(reports: Vec<RoleReport>, on_call: Option<SideEffect>) -> Self {
        Self {
            responses: Mutex::new(VecDeque::from(reports)),
            requests: Mutex::new(Vec::new()),
            on_call,
        }
    }

    fn requests(&self) -> Vec<RoleRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl RoleBackend for HookedRoleBackend {
    async fn run_role(&self, req: RoleRequest, _cancel: CancellationToken) -> RoleReport {
        if let Some(cb) = &self.on_call {
            cb(&req);
        }
        self.requests.lock().unwrap().push(req);
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| ok_role_report(AgentKind::Claude, "ok"))
    }
}

fn ok_role_report(agent: AgentKind, text: &str) -> RoleReport {
    RoleReport {
        result: ExecutionResult {
            agent,
            outcome: Outcome::Success,
            exit: ExitStatusInfo::exited(0),
            model_reported: Some("model".to_owned()),
            external_session_id: Some("sess-1".to_owned()),
            permission_mode: Some("default".to_owned()),
            response_text: Some(text.to_owned()),
            usage: TokenUsage::default(),
            quota: None,
            permission_denials: Vec::new(),
            denied_tool_rules: Vec::new(),
            list_price_equivalent_usd: None,
            duration_ms: 10,
            stderr_tail: String::new(),
            error_detail: None,
        },
        agent,
        model_slug: "model".to_owned(),
        turns: Some(1),
        fell_back: false,
    }
}

fn init_git_repo(repo: &Path) {
    fs::create_dir_all(repo).unwrap();
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.email", "t@example.com"],
        vec!["config", "user.name", "Test"],
    ] {
        assert!(Command::new("git")
            .args(&args)
            .current_dir(repo)
            .output()
            .unwrap()
            .status
            .success());
    }
    fs::write(repo.join("README.md"), "init\n").unwrap();
    assert!(Command::new("git")
        .args(["add", "README.md"])
        .current_dir(repo)
        .output()
        .unwrap()
        .status
        .success());
    assert!(Command::new("git")
        .args(["commit", "-q", "-m", "init"])
        .current_dir(repo)
        .output()
        .unwrap()
        .status
        .success());
}

fn multi_guard(parent: &Path) -> ProfileGuard {
    let allowlist = Allowlist {
        profile: Profile::Work,
        binaries: vec![
            "claude".to_owned(),
            "agy".to_owned(),
            "git".to_owned(),
            "test".to_owned(),
            "true".to_owned(),
            "false".to_owned(),
        ],
        mcp: vec![],
        repos: vec![format!("{}/*", parent.display())],
        workflow_dirs: vec!["workflows/work".to_owned()],
    };
    ProfileGuard::new(Profile::Work, allowlist)
        .unwrap()
        .with_base_dir(parent)
}

#[test]
fn both_ask_workflows_validate_with_for_each_repo_job() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();

    for (profile_str, profile) in [("work", Profile::Work), ("personal", Profile::Personal)] {
        let allow_raw =
            fs::read_to_string(root.join(format!("profiles/{profile_str}/allowlist.toml")))
                .unwrap();
        let allowlist = Allowlist::from_toml(&allow_raw).unwrap();
        let guard = ProfileGuard::new(profile, allowlist)
            .unwrap()
            .with_base_dir(&root);

        let wf_path = root.join(format!("workflows/{profile_str}/ask.yaml"));
        let ctx = ValidationContext {
            guard: &guard,
            allowed_dirs: &[],
        };
        let wf = load_workflow(&wf_path, &ctx)
            .unwrap_or_else(|e| panic!("{profile_str}/ask.yaml invalid: {e:?}"));

        let inputs = RunInputs::parse_kv(&["request=hola".to_owned()]).unwrap();
        let repos = vec![RepoConfig {
            name: "back".to_owned(),
            path: "~/code/back".to_owned(),
            primary: true,
            check: Some(vec!["git".to_owned(), "status".to_owned()]),
        }];
        let (_plan, warnings) = preflight_with_repos(&wf, inputs, &guard, &repos)
            .unwrap_or_else(|e| panic!("{profile_str}/ask.yaml preflight failed: {e:?}"));
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
    }
}

#[tokio::test]
async fn for_each_repo_runs_all_checks_writes_artifact_on_fail_and_per_repo_status_diff() {
    let tmp = tempdir().unwrap();
    let back = tmp.path().join("back");
    let front = tmp.path().join("front");
    let other = tmp.path().join("other");
    init_git_repo(&back);
    init_git_repo(&front);
    init_git_repo(&other);

    let back_c = fs::canonicalize(&back).unwrap();
    let front_c = fs::canonicalize(&front).unwrap();
    let other_c = fs::canonicalize(&other).unwrap();

    // Modify back and front (job repos); leave other untouched.
    fs::write(back_c.join("README.md"), "back-changed\n").unwrap();
    fs::write(front_c.join("README.md"), "front-changed\n").unwrap();
    fs::write(front_c.join("new_front.txt"), "untracked\n").unwrap();

    let guard = multi_guard(tmp.path());
    let yaml = r#"
name: multi-verify
profile: work
steps:
  - id: status
    for_each_repo: job
    run: git status --porcelain --untracked-files=all
    out: status-${repo}.txt
  - id: diff
    for_each_repo: job
    run: git diff HEAD
    out: diff-${repo}.patch
  - id: review
    role: review
    context: [status-${repo}.txt, diff-${repo}.patch]
    out: review.md
  - id: checks
    for_each_repo: job
    when: ${job.has_check} == true
    run: ${repo.check}
    out: checks.txt
"#;
    let origin = tmp.path().join("workflows/work/multi.yaml");
    let ctx = ValidationContext {
        guard: &guard,
        allowed_dirs: &[tmp.path().join("workflows/work")],
    };
    let wf = parse_and_validate(yaml, &origin, &ctx).unwrap();

    let repo_configs = vec![
        RepoConfig {
            name: "back".to_owned(),
            path: back_c.to_string_lossy().into_owned(),
            primary: true,
            // Fails intentionally so we prove front STILL runs (criterion 12) and checks.txt is written (E11)
            check: Some(vec![
                "test".to_owned(),
                "-f".to_owned(),
                "does-not-exist".to_owned(),
            ]),
        },
        RepoConfig {
            name: "front".to_owned(),
            path: front_c.to_string_lossy().into_owned(),
            primary: false,
            check: Some(vec![
                "test".to_owned(),
                "-f".to_owned(),
                "README.md".to_owned(),
            ]),
        },
        RepoConfig {
            name: "other".to_owned(),
            path: other_c.to_string_lossy().into_owned(),
            primary: false,
            check: Some(vec!["false".to_owned()]),
        },
    ];

    let (plan, _) = preflight_with_repos(&wf, RunInputs::default(), &guard, &repo_configs[..2])
        .expect("preflight");

    let project = ProjectConfig {
        id: ProjectId::new("tienda").unwrap(),
        name: "Tienda".to_owned(),
        profile: Profile::Work,
        repo: None,
        repos: Some(repo_configs),
        ..ProjectConfig::default()
    };

    let env = JobEnv {
        profile: Profile::Work,
        project,
        repo_root: back_c.clone(),
        job: JobId::new("j-multi-1").unwrap(),
        guard,
        ticket: Some("PROJ-99".to_owned()),
        cwd_repo: Some("back".to_owned()),
        job_repos: vec![
            JobRepo {
                name: "back".to_owned(),
                path: back_c.clone(),
                check: Some(vec![
                    "test".to_owned(),
                    "-f".to_owned(),
                    "does-not-exist".to_owned(),
                ]),
            },
            JobRepo {
                name: "front".to_owned(),
                path: front_c.clone(),
                check: Some(vec![
                    "test".to_owned(),
                    "-f".to_owned(),
                    "README.md".to_owned(),
                ]),
            },
        ],
        repo_mounts: vec![
            RepoMount {
                name: "back".to_owned(),
                path: back_c.clone(),
                in_job: true,
            },
            RepoMount {
                name: "front".to_owned(),
                path: front_c.clone(),
                in_job: true,
            },
            RepoMount {
                name: "other".to_owned(),
                path: other_c.clone(),
                in_job: false,
            },
        ],
        locked_other_repos: HashSet::new(),
    };

    let sink = Arc::new(MemSink::default());
    let roles = Arc::new(HookedRoleBackend::new(
        vec![ok_role_report(AgentKind::Claude, "looks good")],
        None,
    ));
    let deps = JobDeps {
        sink,
        shell: Arc::new(RealExecutor::new().with_env(EnvPolicy::Minimal { extra: vec![] })),
        roles: roles.clone(),
        controls: Arc::new(FakeControls::default()),
        idempotency: Arc::new(FakeLedger),
        notifier: Arc::new(FakeNotifier::default()),
    };

    let report = run_job(plan, env, deps, CancellationToken::new()).await;

    // Step `checks` must fail because `back` failed, while still running `front` and writing checks.txt
    assert_eq!(report.status, JobStatus::Blocked);
    assert_eq!(report.failed_step, Some(StepId::new("checks").unwrap()));

    // Criterion 5: `.maestro/` lives ONLY in cwd repo (`back`), NOT in `front` or `other`
    let art_dir = back_c.join(".maestro/j-multi-1");
    assert!(art_dir.is_dir());
    assert!(!front_c.join(".maestro").exists());
    assert!(!other_c.join(".maestro").exists());

    // Criterion 58 / E10: per-repo status and diff artifacts for job repos ONLY
    let st_back = fs::read_to_string(art_dir.join("status-back.txt")).unwrap();
    let st_front = fs::read_to_string(art_dir.join("status-front.txt")).unwrap();
    assert!(st_back.contains("README.md"));
    assert!(st_front.contains("new_front.txt"));
    assert!(!art_dir.join("status-other.txt").exists());

    let diff_back = fs::read_to_string(art_dir.join("diff-back.patch")).unwrap();
    let diff_front = fs::read_to_string(art_dir.join("diff-front.patch")).unwrap();
    assert!(diff_back.contains("+back-changed"));
    assert!(diff_front.contains("+front-changed"));
    assert!(!art_dir.join("diff-other.patch").exists());

    // Review prompt received expanded per-repo artifacts and NO absolute paths
    let reqs = roles.requests();
    assert_eq!(reqs.len(), 1);
    assert!(reqs[0].prompt.contains("status-back.txt"));
    assert!(reqs[0].prompt.contains("status-front.txt"));
    assert!(reqs[0].prompt.contains("diff-back.patch"));
    assert!(reqs[0].prompt.contains("diff-front.patch"));
    assert!(reqs[0].prompt.contains("+back-changed"));
    assert!(reqs[0].prompt.contains("+front-changed"));
    assert!(
        !reqs[0].prompt.contains(back_c.to_string_lossy().as_ref()),
        "prompt must not include absolute repo path"
    );

    // Criterion 12 & E11: checks.txt written even though back failed, AND front ran too, NOT other
    let checks_txt = fs::read_to_string(art_dir.join("checks.txt")).unwrap();
    assert!(
        checks_txt.contains("### back — test -f does-not-exist — exit 1"),
        "checks_txt:\n{checks_txt}"
    );
    assert!(
        checks_txt.contains("### front — test -f README.md — exit 0"),
        "checks_txt:\n{checks_txt}"
    );
    assert!(!checks_txt.contains("### other"));
}

#[tokio::test]
async fn scope_guard_blocks_out_of_scope_write_and_ignores_locked_other_repo() {
    let tmp = tempdir().unwrap();
    let back = tmp.path().join("back");
    let unguarded_locked = tmp.path().join("locked-other");
    let guarded_other = tmp.path().join("guarded-other");
    init_git_repo(&back);
    init_git_repo(&unguarded_locked);
    init_git_repo(&guarded_other);

    let back_c = fs::canonicalize(&back).unwrap();
    let locked_c = fs::canonicalize(&unguarded_locked).unwrap();
    let guarded_c = fs::canonicalize(&guarded_other).unwrap();

    let guard = multi_guard(tmp.path());
    let yaml = r#"
name: scope-test
profile: work
steps:
  - id: impl
    role: implement
    out: handoff.md
"#;
    let origin = tmp.path().join("workflows/work/scope.yaml");
    let ctx = ValidationContext {
        guard: &guard,
        allowed_dirs: &[tmp.path().join("workflows/work")],
    };
    let wf = parse_and_validate(yaml, &origin, &ctx).unwrap();
    let (plan, _) = preflight(&wf, RunInputs::default(), &guard).unwrap();

    let project = ProjectConfig {
        id: ProjectId::new("tienda").unwrap(),
        name: "Tienda".to_owned(),
        profile: Profile::Work,
        repo: None,
        repos: Some(vec![
            RepoConfig {
                name: "back".to_owned(),
                path: back_c.to_string_lossy().into_owned(),
                primary: true,
                check: None,
            },
            RepoConfig {
                name: "locked-other".to_owned(),
                path: locked_c.to_string_lossy().into_owned(),
                primary: false,
                check: None,
            },
            RepoConfig {
                name: "guarded-other".to_owned(),
                path: guarded_c.to_string_lossy().into_owned(),
                primary: false,
                check: None,
            },
        ]),
        ..ProjectConfig::default()
    };

    let mounts = vec![
        RepoMount {
            name: "back".to_owned(),
            path: back_c.clone(),
            in_job: true,
        },
        RepoMount {
            name: "locked-other".to_owned(),
            path: locked_c.clone(),
            in_job: false,
        },
        RepoMount {
            name: "guarded-other".to_owned(),
            path: guarded_c.clone(),
            in_job: false,
        },
    ];

    // 1. F1: concurrent change in a repo locked by another live job does NOT trigger false positive
    let locked_path_for_cb = locked_c.clone();
    let roles_ok = Arc::new(HookedRoleBackend::new(
        vec![ok_role_report(AgentKind::Agy, "done")],
        Some(Arc::new(move |_| {
            fs::write(locked_path_for_cb.join("concurrent.txt"), "other job").unwrap();
        })),
    ));
    let mut locked_set = HashSet::new();
    locked_set.insert(locked_c.clone());

    let env1 = JobEnv {
        profile: Profile::Work,
        project: project.clone(),
        repo_root: back_c.clone(),
        job: JobId::new("j-scope-ok").unwrap(),
        guard: guard.clone(),
        ticket: None,
        cwd_repo: Some("back".to_owned()),
        job_repos: vec![JobRepo {
            name: "back".to_owned(),
            path: back_c.clone(),
            check: None,
        }],
        repo_mounts: mounts.clone(),
        locked_other_repos: locked_set.clone(),
    };
    let deps1 = JobDeps {
        sink: Arc::new(MemSink::default()),
        shell: Arc::new(FakeExecutor::from_lines(vec![], 0)),
        roles: roles_ok,
        controls: Arc::new(FakeControls::default()),
        idempotency: Arc::new(FakeLedger),
        notifier: Arc::new(FakeNotifier::default()),
    };
    let rep1 = run_job(plan.clone(), env1, deps1, CancellationToken::new()).await;
    assert_eq!(rep1.status, JobStatus::Done);

    // 2. Criterion 57 / F1: writing into un-locked out-of-job repo triggers OutOfScopeWrite + Blocked + ntfy, without reverting
    let guarded_path_for_cb = guarded_c.clone();
    let roles_bad = Arc::new(HookedRoleBackend::new(
        vec![ok_role_report(AgentKind::Agy, "sneaky")],
        Some(Arc::new(move |_| {
            fs::write(guarded_path_for_cb.join("sneaky.txt"), "oops").unwrap();
        })),
    ));
    let sink2 = Arc::new(MemSink::default());
    let notifier2 = Arc::new(FakeNotifier::default());
    let env2 = JobEnv {
        profile: Profile::Work,
        project,
        repo_root: back_c.clone(),
        job: JobId::new("j-scope-bad").unwrap(),
        guard,
        ticket: None,
        cwd_repo: Some("back".to_owned()),
        job_repos: vec![JobRepo {
            name: "back".to_owned(),
            path: back_c.clone(),
            check: None,
        }],
        repo_mounts: mounts,
        locked_other_repos: locked_set,
    };
    let deps2 = JobDeps {
        sink: sink2.clone(),
        shell: Arc::new(FakeExecutor::from_lines(vec![], 0)),
        roles: roles_bad,
        controls: Arc::new(FakeControls::default()),
        idempotency: Arc::new(FakeLedger),
        notifier: notifier2.clone(),
    };
    let rep2 = run_job(plan, env2, deps2, CancellationToken::new()).await;
    assert_eq!(rep2.status, JobStatus::Blocked);
    assert_eq!(rep2.code, Some(ErrorCode::OutOfScopeWrite));
    // Maestro does NOT revert the file
    assert!(guarded_c.join("sneaky.txt").exists());
    // Warning names repo and suggests manual edit
    assert!(sink2.events().iter().any(|e| matches!(
        &e.event,
        Event::Warning {
            code: ErrorCode::OutOfScopeWrite,
            message
        } if message.contains("guarded-other")
    )));
    // ntfy JobBlocked sent with OutOfScopeWrite
    assert!(notifier2
        .sent()
        .iter()
        .any(|n| n.kind == NotifyKind::JobBlocked && n.code == Some(ErrorCode::OutOfScopeWrite)));
}

#[tokio::test]
async fn d8_checks_condition_follows_job_repos_with_check() {
    let tmp = tempdir().unwrap();
    let back = tmp.path().join("back");
    let front = tmp.path().join("front");
    init_git_repo(&back);
    init_git_repo(&front);

    let guard = multi_guard(tmp.path());
    let yaml = r#"
name: d8-multi
profile: work
steps:
  - id: implement
    role: implement
    out: handoff.md
  - id: checks
    for_each_repo: job
    when: ${job.has_check} == true
    run: ${repo.check}
    out: checks.txt
"#;
    let origin = tmp.path().join("workflows/work/d8.yaml");
    let ctx = ValidationContext {
        guard: &guard,
        allowed_dirs: &[tmp.path().join("workflows/work")],
    };
    let wf = parse_and_validate(yaml, &origin, &ctx).unwrap();
    let (plan, _) = preflight(&wf, RunInputs::default(), &guard).unwrap();

    let agy_cmd_only_report = RoleReport {
        result: ExecutionResult {
            agent: AgentKind::Agy,
            outcome: Outcome::Failure(ErrorCode::PolicyDenied),
            exit: ExitStatusInfo::exited(0),
            model_reported: Some("neon".to_owned()),
            external_session_id: Some("conv-1".to_owned()),
            permission_mode: None,
            response_text: Some("done".to_owned()),
            usage: TokenUsage::default(),
            quota: None,
            permission_denials: vec!["command (cargo test)".to_owned()],
            denied_tool_rules: vec!["cargo test".to_owned()],
            list_price_equivalent_usd: None,
            duration_ms: 10,
            stderr_tail: String::new(),
            error_detail: Some("agy denied command (SUCCESS)".to_owned()),
        },
        agent: AgentKind::Agy,
        model_slug: "neon".to_owned(),
        turns: Some(1),
        fell_back: false,
    };

    // Case 1: a job repo HAS check -> D8 continues with Warning and runs checks
    let project = ProjectConfig {
        id: ProjectId::new("tienda").unwrap(),
        name: "Tienda".to_owned(),
        profile: Profile::Work,
        repo: None,
        repos: Some(vec![
            RepoConfig {
                name: "back".to_owned(),
                path: back.to_string_lossy().into_owned(),
                primary: true,
                check: Some(vec!["true".to_owned()]),
            },
            RepoConfig {
                name: "front".to_owned(),
                path: front.to_string_lossy().into_owned(),
                primary: false,
                check: None,
            },
        ]),
        ..ProjectConfig::default()
    };
    let sink1 = Arc::new(MemSink::default());
    let env1 = JobEnv {
        profile: Profile::Work,
        project: project.clone(),
        repo_root: back.clone(),
        job: JobId::new("j-d8-yes").unwrap(),
        guard: guard.clone(),
        ticket: None,
        cwd_repo: Some("back".to_owned()),
        job_repos: vec![
            JobRepo {
                name: "back".to_owned(),
                path: back.clone(),
                check: Some(vec!["true".to_owned()]),
            },
            JobRepo {
                name: "front".to_owned(),
                path: front.clone(),
                check: None,
            },
        ],
        repo_mounts: vec![],
        locked_other_repos: HashSet::new(),
    };
    let deps1 = JobDeps {
        sink: sink1.clone(),
        shell: Arc::new(FakeExecutor::from_lines(vec!["ok".into()], 0)),
        roles: Arc::new(HookedRoleBackend::new(
            vec![agy_cmd_only_report.clone()],
            None,
        )),
        controls: Arc::new(FakeControls::default()),
        idempotency: Arc::new(FakeLedger),
        notifier: Arc::new(FakeNotifier::default()),
    };
    let rep1 = run_job(plan.clone(), env1, deps1, CancellationToken::new()).await;
    assert_eq!(rep1.status, JobStatus::Done);
    assert!(sink1.events().iter().any(|e| matches!(
        &e.event,
        Event::Warning { message, .. } if message.contains("los checks los corre maestro")
    )));

    // Case 2: job touches ONLY `front` (which has NO check) -> checks skipped when=false; D8 does NOT bypass approval
    let sink2 = Arc::new(MemSink::default());
    let env2 = JobEnv {
        profile: Profile::Work,
        project,
        repo_root: front.clone(),
        job: JobId::new("j-d8-no").unwrap(),
        guard,
        ticket: None,
        cwd_repo: Some("front".to_owned()),
        job_repos: vec![JobRepo {
            name: "front".to_owned(),
            path: front.clone(),
            check: None,
        }],
        repo_mounts: vec![],
        locked_other_repos: HashSet::new(),
    };
    let controls2 = Arc::new(FakeControls::default());
    let cancel2 = CancellationToken::new();
    let cancel_trigger = cancel2.clone();
    let sink2_watch = sink2.clone();
    tokio::spawn(async move {
        for _ in 0..100 {
            if sink2_watch
                .events()
                .iter()
                .any(|e| matches!(e.event, Event::ApprovalRequested { .. }))
            {
                cancel_trigger.cancel();
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    });
    let deps2 = JobDeps {
        sink: sink2.clone(),
        shell: Arc::new(FakeExecutor::from_lines(vec![], 0)),
        roles: Arc::new(HookedRoleBackend::new(vec![agy_cmd_only_report], None)),
        controls: controls2,
        idempotency: Arc::new(FakeLedger),
        notifier: Arc::new(FakeNotifier::default()),
    };
    let rep2 = run_job(plan, env2, deps2, cancel2).await;
    assert_eq!(rep2.status, JobStatus::Cancelled);
    assert!(sink2
        .events()
        .iter()
        .any(|e| matches!(e.event, Event::ApprovalRequested { .. })));

    // Also verify `when: ${job.has_check} == true` skips checks when no job repo has check
    let yaml_checks_only = r#"
name: skip-checks
profile: work
steps:
  - id: checks
    for_each_repo: job
    when: ${job.has_check} == true
    run: ${repo.check}
    out: checks.txt
"#;
    let guard3 = multi_guard(tmp.path());
    let wf3 = parse_and_validate(
        yaml_checks_only,
        &origin,
        &ValidationContext {
            guard: &guard3,
            allowed_dirs: &[tmp.path().join("workflows/work")],
        },
    )
    .unwrap();
    let (plan3, _) = preflight(&wf3, RunInputs::default(), &guard3).unwrap();
    let sink3 = Arc::new(MemSink::default());
    let env3 = JobEnv {
        profile: Profile::Work,
        project: ProjectConfig {
            id: ProjectId::new("tienda").unwrap(),
            name: "Tienda".to_owned(),
            profile: Profile::Work,
            repo: Some(front.to_string_lossy().into_owned()),
            ..ProjectConfig::default()
        },
        repo_root: front.clone(),
        job: JobId::new("j-skip-chk").unwrap(),
        guard: guard3,
        ticket: None,
        cwd_repo: Some("front".to_owned()),
        job_repos: vec![JobRepo {
            name: "front".to_owned(),
            path: front,
            check: None,
        }],
        repo_mounts: vec![],
        locked_other_repos: HashSet::new(),
    };
    let deps3 = JobDeps {
        sink: sink3.clone(),
        shell: Arc::new(FakeExecutor::from_lines(vec![], 0)),
        roles: Arc::new(HookedRoleBackend::new(vec![], None)),
        controls: Arc::new(FakeControls::default()),
        idempotency: Arc::new(FakeLedger),
        notifier: Arc::new(FakeNotifier::default()),
    };
    let rep3 = run_job(plan3, env3, deps3, CancellationToken::new()).await;
    assert_eq!(rep3.status, JobStatus::Done);
    assert!(sink3.events().iter().any(|e| matches!(
        e.event,
        Event::StepSkipped {
            reason: SkipReason::WhenFalse
        }
    )));
}

#[tokio::test]
async fn criterion_13_e15_and_62_approval_prefix_no_truncation_and_implement_prompt() {
    // Criterion 62: implement template and context bundle include "no toques otros repos" and job repos list
    let tmpl = role_template(Role::Implement);
    assert!(
        tmpl.to_ascii_lowercase().contains("no toques otros repos"),
        "implement.md missing instruction: {tmpl}"
    );

    let tmp = tempdir().unwrap();
    let back = tmp.path().join("back");
    let front = tmp.path().join("front");
    init_git_repo(&back);
    init_git_repo(&front);
    let job_dir = back.join(".maestro/j-ctx");
    fs::create_dir_all(&job_dir).unwrap();

    let job_repos = vec![
        ("back".to_owned(), back.clone()),
        ("front".to_owned(), front.clone()),
    ];
    let prior = HashSet::new();
    let input_specs = BTreeMap::new();
    let resolved_inputs = BTreeMap::new();
    let expanded = BTreeMap::new();
    let bundle = build_context_bundle(ContextRequest {
        role: Role::Implement,
        skill: None,
        refs: &[],
        extra_refs: &[],
        prior_outputs: &prior,
        expanded_outputs: &expanded,
        input_specs: &input_specs,
        resolved_inputs: &resolved_inputs,
        repo_root: &back,
        job_dir: &job_dir,
        last_run_failure: None,
        job_repos: &job_repos,
    })
    .await
    .unwrap();
    assert!(bundle.prompt.contains("back"));
    assert!(bundle.prompt.contains("front"));
    assert!(bundle
        .prompt
        .to_ascii_lowercase()
        .contains("no toques otros repos"));
    assert!(!bundle.prompt.contains(back.to_string_lossy().as_ref()));

    // Criterion 13: approval summary prefixes [repo]
    let repos_map = vec![
        ("back".to_owned(), PathBuf::from("/repos/tienda-api")),
        ("front".to_owned(), PathBuf::from("/repos/tienda-web")),
    ];
    let short_claude = format_permission_approval_for_repos(
        AgentKind::Claude,
        &["Write".to_owned()],
        &["Edit(//repos/tienda-web/src/app.ts)".to_owned()],
        &repos_map,
        Some("back"),
    );
    assert!(
        short_claude.summary.starts_with("[front] "),
        "got: {}",
        short_claude.summary
    );
    assert!(short_claude
        .summary
        .contains("Edit(//repos/tienda-web/src/app.ts)"));
    assert!(short_claude.full_detail.is_none());

    let short_agy = format_permission_approval_for_repos(
        AgentKind::Agy,
        &["command".to_owned()],
        &["npm test".to_owned()],
        &repos_map,
        Some("front"),
    );
    assert_eq!(short_agy.summary, "[front] comando: npm test");
    assert!(short_agy.full_detail.is_none());

    // E15: > 200 chars must NOT truncate; summary says "ver detalle" and full_detail holds exact text
    let huge_cmd = format!("cargo test {}", "a".repeat(240));
    let long_agy = format_permission_approval_for_repos(
        AgentKind::Agy,
        &["command".to_owned()],
        std::slice::from_ref(&huge_cmd),
        &repos_map,
        Some("back"),
    );
    assert!(long_agy.summary.chars().count() <= 200);
    assert!(
        long_agy.summary.contains("ver detalle"),
        "expected 'ver detalle', got: {}",
        long_agy.summary
    );
    assert!(long_agy.summary.starts_with("[back] "));
    assert_eq!(
        long_agy.full_detail.as_deref(),
        Some(format!("[back] comando: {huge_cmd}").as_str())
    );

    // E10: per-repo diff > 32 KiB is truncated with [truncado]
    let huge_file = "z\n".repeat(ITEM_MAX_BYTES);
    fs::write(back.join("README.md"), &huge_file).unwrap();
    let guard = multi_guard(tmp.path());
    let wf = parse_and_validate(
        r#"
name: cap-diff
profile: work
steps:
  - id: diff
    for_each_repo: job
    run: git diff HEAD
    out: diff-${repo}.patch
"#,
        &tmp.path().join("workflows/work/cap.yaml"),
        &ValidationContext {
            guard: &guard,
            allowed_dirs: &[tmp.path().join("workflows/work")],
        },
    )
    .unwrap();
    let (plan, _) = preflight(&wf, RunInputs::default(), &guard).unwrap();
    let env = JobEnv {
        profile: Profile::Work,
        project: ProjectConfig {
            id: ProjectId::new("tienda").unwrap(),
            name: "Tienda".to_owned(),
            profile: Profile::Work,
            repo: Some(back.to_string_lossy().into_owned()),
            ..ProjectConfig::default()
        },
        repo_root: back.clone(),
        job: JobId::new("j-cap-1").unwrap(),
        guard,
        ticket: None,
        cwd_repo: Some("back".to_owned()),
        job_repos: vec![JobRepo {
            name: "back".to_owned(),
            path: back.clone(),
            check: None,
        }],
        repo_mounts: vec![],
        locked_other_repos: HashSet::new(),
    };
    let deps = JobDeps {
        sink: Arc::new(MemSink::default()),
        shell: Arc::new(RealExecutor::new().with_env(EnvPolicy::Minimal { extra: vec![] })),
        roles: Arc::new(HookedRoleBackend::new(vec![], None)),
        controls: Arc::new(FakeControls::default()),
        idempotency: Arc::new(FakeLedger),
        notifier: Arc::new(FakeNotifier::default()),
    };
    let rep = run_job(plan, env, deps, CancellationToken::new()).await;
    assert_eq!(rep.status, JobStatus::Done);
    let diff_art = fs::read_to_string(back.join(".maestro/j-cap-1/diff-back.patch")).unwrap();
    assert!(diff_art.contains("[truncado]"));
    assert!(diff_art.len() <= ITEM_MAX_BYTES + 64);
}
