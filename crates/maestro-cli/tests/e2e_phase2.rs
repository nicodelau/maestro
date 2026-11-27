#[allow(dead_code)]
#[path = "../src/paths.rs"]
mod paths;

#[allow(dead_code)]
#[path = "../src/config_loader.rs"]
mod config_loader;

#[allow(dead_code)]
#[path = "../src/project_cmd.rs"]
mod project_cmd;

#[allow(dead_code)]
#[path = "../src/validate_cmd.rs"]
mod validate_cmd;

#[allow(dead_code)]
#[path = "../src/wiring.rs"]
mod wiring;

#[allow(dead_code)]
#[path = "../src/signals.rs"]
mod signals;

#[allow(dead_code)]
#[path = "../src/run_cmd.rs"]
mod run_cmd;

#[allow(dead_code)]
#[path = "../src/approve_cmd.rs"]
mod approve_cmd;

#[allow(dead_code)]
#[path = "../src/notify_cmd.rs"]
mod notify_cmd;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use maestro_adapters::{assert_no_forbidden, CommandSpec};
use maestro_core::{
    AgentKind, Event, JobId, JobStatus, Profile, ProjectId, Result, RoleRequest, StepBudget,
    StepId, LOG_LINE_MAX_CHARS,
};
use maestro_notify::{load_or_init, RecordingTransport, MAX_BODY_CHARS};
use maestro_store::Store;
use maestro_supervisor::{
    EnvPolicy, Executor, FakeExecutor, RunningProcess, ScriptedCall, ScriptedExecutor,
};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

use crate::approve_cmd::run_approval_decision;
use crate::config_loader::load_profile;
use crate::notify_cmd::run_notify_test;
use crate::paths::ConfigPaths;
use crate::project_cmd::create_project;
use crate::run_cmd::{execute_run_with, RunOptions};
use crate::wiring::{build_agent_executor, build_shell_executor, ActiveGroups, JobBackends};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root should canonicalize")
}

fn fixtures_root() -> PathBuf {
    repo_root().join("tests/fixtures")
}

fn supervisor_scripts_dir() -> PathBuf {
    repo_root().join("crates/maestro-supervisor/tests/scripts")
}

fn isolated_paths(root: &Path, profile: Profile) -> ConfigPaths {
    ConfigPaths::from_xdg(
        Some(&root.join("xdg-config")),
        Some(&root.join("xdg-state")),
        Some(&root.join("home")),
        profile,
    )
    .expect("isolated XDG paths should resolve")
    .with_maestro_home(repo_root())
}

fn init_git_repo(dir: &Path) {
    fs::create_dir_all(dir).expect("create repo dir");
    let init = Command::new("git")
        .current_dir(dir)
        .args(["init", "-q"])
        .output()
        .expect("git init should run");
    assert!(init.status.success());

    let commit = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=Maestro Test",
            "-c",
            "user.email=maestro@test.local",
            "commit",
            "--allow-empty",
            "-q",
            "-m",
            "init",
        ])
        .output()
        .expect("git commit should run");
    assert!(commit.status.success());
}

struct RecordingShellExecutor {
    inner: Arc<dyn Executor>,
    specs: Arc<Mutex<Vec<CommandSpec>>>,
}

#[async_trait]
impl Executor for RecordingShellExecutor {
    async fn spawn(&self, spec: &CommandSpec) -> Result<Box<dyn RunningProcess>> {
        if let Ok(mut guard) = self.specs.lock() {
            guard.push(spec.clone());
        }
        self.inner.spawn(spec).await
    }
}

async fn read_env_map(exec: &dyn Executor, script: &Path, cwd: &Path) -> BTreeMap<String, String> {
    let spec = CommandSpec {
        program: "sh".to_owned(),
        args: vec![script.to_string_lossy().into_owned()],
        stdin: None,
        cwd: cwd.to_path_buf(),
        prompt_arg_index: None,
        hard_timeout: Duration::from_secs(10),
    };
    let mut proc = exec.spawn(&spec).await.expect("spawn print_env.sh");
    let mut vars = BTreeMap::new();
    while let Some(line) = proc.next_stdout_line().await {
        if let Some((k, v)) = line.split_once('=') {
            vars.insert(k.to_owned(), v.to_owned());
        }
    }
    let exit = proc.wait().await;
    assert_eq!(exit.code, Some(0));
    vars
}

fn spawn_auto_approver(db_path: PathBuf, project_id: ProjectId) -> tokio::task::JoinHandle<String> {
    tokio::spawn(async move {
        for _ in 0..200 {
            if db_path.exists() {
                if let Ok(store) = Store::open(&db_path, Profile::Personal) {
                    if let Ok(pending) = store.pending_approvals(Some(&project_id)) {
                        if let Some(apr) = pending.first() {
                            let res = run_approval_decision(&store, &apr.id, true);
                            assert_eq!(res.exit_code, 0, "approve stderr: {}", res.stderr);
                            return apr.id.clone();
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("timed out waiting for pending approval");
    })
}

#[tokio::test]
async fn wiring_agents_inherit_env_shell_minimal() {
    let dir = tempdir().unwrap();
    let job_id = JobId::new("j20261126-130000-00aa").unwrap();
    let artifacts_dir = dir.path().join("artifacts");
    let script = supervisor_scripts_dir().join("print_env.sh");

    let agent_exec = build_agent_executor();
    assert_eq!(agent_exec.env_policy(), &EnvPolicy::Inherit);

    let shell_exec = build_shell_executor(&job_id, &artifacts_dir);
    assert_eq!(
        shell_exec.env_policy(),
        &EnvPolicy::Minimal {
            extra: vec![
                ("MAESTRO_JOB".to_owned(), job_id.as_str().to_owned()),
                (
                    "MAESTRO_ARTIFACTS".to_owned(),
                    artifacts_dir.to_string_lossy().into_owned(),
                ),
            ],
        }
    );

    let agent_env = read_env_map(&agent_exec, &script, dir.path()).await;
    assert!(
        agent_env.contains_key("CARGO_MANIFEST_DIR"),
        "agent executor must inherit parent environment"
    );

    let shell_env = read_env_map(&shell_exec, &script, dir.path()).await;
    assert!(
        !shell_env.contains_key("CARGO_MANIFEST_DIR"),
        "shell executor must clear parent CARGO_MANIFEST_DIR"
    );
    assert!(
        !shell_env.contains_key("CARGO_PKG_NAME"),
        "shell executor must clear parent CARGO_PKG_NAME"
    );
    assert_eq!(shell_env.get("TERM").map(String::as_str), Some("dumb"));
    assert_eq!(
        shell_env.get("GIT_TERMINAL_PROMPT").map(String::as_str),
        Some("0")
    );
    assert_eq!(
        shell_env.get("MAESTRO_JOB").map(String::as_str),
        Some(job_id.as_str())
    );
    let art_str = artifacts_dir.to_string_lossy();
    assert_eq!(
        shell_env.get("MAESTRO_ARTIFACTS").map(String::as_str),
        Some(art_str.as_ref())
    );
    let path_val = shell_env.get("PATH").expect("sanitized PATH present");
    assert!(!path_val.is_empty());
    for entry in path_val.split(':') {
        assert!(
            Path::new(entry).is_absolute(),
            "non-absolute PATH entry leaked into shell env: {entry}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_no_spawned_argv_contains_forbidden_tokens_or_tmux() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let repo_dir = home.join("Projects/scratch");
    init_git_repo(&repo_dir);

    let mut loaded_reg = load_profile(Profile::Personal, &paths).unwrap();
    loaded_reg.guard = loaded_reg.guard.with_home(&home);
    let project_id = ProjectId::new("scratch").unwrap();
    create_project(
        &loaded_reg,
        &paths,
        project_id.clone(),
        "~/Projects/scratch",
        None,
        None,
    )
    .unwrap();
    let loaded = load_profile(Profile::Personal, &paths).unwrap();

    let hello_target = repo_dir.join("hello.txt");
    let scripted = Arc::new(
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
                    fixture_id: "agy/neon-xhigh-ok".to_owned(),
                    exit_code: None,
                    on_spawn: Some(Arc::new(move |_spec| {
                        fs::write(&hello_target, "hola maestro\n").unwrap();
                    })),
                },
            ],
        )
        .unwrap(),
    );
    let shell_specs: Arc<Mutex<Vec<CommandSpec>>> = Arc::new(Mutex::new(Vec::new()));
    let transport = Arc::new(RecordingTransport::new());

    let approver = spawn_auto_approver(paths.sqlite_db(), project_id.clone());

    let scripted_run = Arc::clone(&scripted);
    let shell_specs_run = Arc::clone(&shell_specs);
    let outcome = tokio::time::timeout(
        Duration::from_secs(15),
        execute_run_with(
            RunOptions {
                workflow: "hello-e2e",
                project: Some(&project_id),
                inputs: &[],
                cwd: &repo_dir,
                home: Some(&home),
                install_signals: false,
                exit_on_second_signal: false,
            },
            &loaded,
            &paths,
            CancellationToken::new(),
            move |job_id, artifacts_dir| {
                let active_groups = ActiveGroups::new();
                let real_shell =
                    active_groups.wrap_real_executor(build_shell_executor(job_id, artifacts_dir));
                let shell_executor = Arc::new(RecordingShellExecutor {
                    inner: real_shell,
                    specs: shell_specs_run,
                });
                JobBackends {
                    agent_executor: scripted_run,
                    shell_executor,
                    transport,
                    active_groups,
                }
            },
        ),
    )
    .await
    .expect("hello-e2e should complete")
    .unwrap();

    let _ = approver.await.unwrap();
    assert_eq!(outcome.exit_code, 0, "stderr: {}", outcome.stderr);
    assert_eq!(
        outcome.report.as_ref().map(|r| r.status),
        Some(JobStatus::Done)
    );

    // 1. Inspect every spawned LLM CommandSpec.
    let agent_specs = scripted.spawned();
    assert_eq!(agent_specs.len(), 2);

    let claude_spec = &agent_specs[0];
    assert_eq!(claude_spec.program, "claude");
    assert_no_forbidden(AgentKind::Claude, claude_spec).unwrap();
    assert!(claude_spec.args.iter().any(|a| a == "--strict-mcp-config"));
    assert!(claude_spec.args.iter().any(|a| a == "--mcp-config"));
    assert!(claude_spec
        .args
        .windows(2)
        .any(|w| w[0] == "--permission-mode" && w[1] == "default"));
    assert!(claude_spec
        .args
        .windows(2)
        .any(|w| w[0] == "--model" && w[1] == "haiku"));
    assert!(claude_spec.stdin.is_some());

    let agy_spec = &agent_specs[1];
    assert_eq!(agy_spec.program, "agy");
    assert_no_forbidden(AgentKind::Agy, agy_spec).unwrap();
    assert!(agy_spec
        .args
        .windows(2)
        .any(|w| w[0] == "--model" && w[1] == "gemini-4-neon-xhigh"));
    assert!(agy_spec.args.iter().any(|a| a == "--print-timeout"));
    assert!(!agy_spec
        .args
        .iter()
        .any(|a| a == "--mcp-config" || a == "--strict-mcp-config"));
    if let Some(prompt_idx) = agy_spec.prompt_arg_index {
        assert!(!agy_spec.args[prompt_idx].trim().starts_with("/model"));
    }

    // 2. Inspect every spawned shell CommandSpec.
    let recorded_shell = shell_specs.lock().unwrap().clone();
    assert_eq!(recorded_shell.len(), 2);
    for spec in &recorded_shell {
        let base = Path::new(&spec.program)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&spec.program);
        assert_ne!(base, "tmux");
        assert_ne!(base, "sh");
        assert_ne!(base, "claude");
        assert_ne!(base, "agy");
    }

    // 3. Inspect every ProcessSpawned event in the SQLite event log (§7.8).
    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    let events = store.events_for_project(&project_id, 0, 1000).unwrap();
    let forbidden_always = [
        "-c",
        "--continue",
        "--dangerously-skip-permissions",
        "--yolo",
        "bypassPermissions",
        "tmux",
    ];
    let mut spawned_events = 0usize;
    for env in &events {
        if let Event::ProcessSpawned { agent, argv, .. } = &env.event {
            spawned_events += 1;
            let tokens = argv.as_slice();
            assert!(
                tokens.iter().any(|t| t.starts_with("<prompt sha256:")),
                "ProcessSpawned argv must redact prompt with sha256: {tokens:?}"
            );
            for tok in tokens {
                for bad in forbidden_always {
                    assert!(
                        tok != bad && !tok.ends_with(&format!("={bad}")),
                        "forbidden token '{tok}' in ProcessSpawned for {agent}"
                    );
                }
                if *agent == AgentKind::Agy {
                    assert!(
                        tok != "--effort"
                            && !tok.starts_with("--effort=")
                            && tok != "--mode"
                            && !tok.starts_with("--mode="),
                        "forbidden agy flag '{tok}' in ProcessSpawned"
                    );
                }
            }
        }
    }
    assert_eq!(spawned_events, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_event_log_has_no_prompt_response_or_topic() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let repo_dir = home.join("Projects/scratch");
    init_git_repo(&repo_dir);

    let mut loaded_reg = load_profile(Profile::Personal, &paths).unwrap();
    loaded_reg.guard = loaded_reg.guard.with_home(&home);
    let project_id = ProjectId::new("scratch").unwrap();
    create_project(
        &loaded_reg,
        &paths,
        project_id.clone(),
        "~/Projects/scratch",
        None,
        None,
    )
    .unwrap();
    let loaded = load_profile(Profile::Personal, &paths).unwrap();

    // Initialize notify.toml with a random topic and an explicit bearer token sentinel (mode 0600).
    let init_cfg = load_or_init(&paths.config_root, Profile::Personal).unwrap();
    let topic = init_cfg.topic.clone();
    let token_sentinel = "tok-placeholder-never-logged-54321";
    let notify_path = paths.config_root.join("notify.toml");
    fs::write(
        &notify_path,
        format!(
            "enabled = true\nserver = \"{}\"\ntopic = \"{}\"\ndetail = \"names\"\ntoken = \"{}\"\n",
            init_cfg.server, topic, token_sentinel
        ),
    )
    .unwrap();
    fs::set_permissions(&notify_path, fs::Permissions::from_mode(0o600)).unwrap();

    // Verify NotifyConfig Debug redacts topic and token, and RoleRequest Debug redacts prompt.
    let cfg_reloaded = load_or_init(&paths.config_root, Profile::Personal).unwrap();
    let cfg_debug = format!("{cfg_reloaded:?}");
    assert!(!cfg_debug.contains(&topic));
    assert!(!cfg_debug.contains(token_sentinel));

    let prompt_sentinel = "prompt-sentinel-never-logged-98765";
    let role_req = RoleRequest {
        project: project_id.clone(),
        workflow: "hello-e2e".to_owned(),
        job: JobId::new("j20261126-140000-0001").unwrap(),
        step: StepId::new("implement").unwrap(),
        role: "implement".to_owned(),
        attempt: 1,
        prompt: prompt_sentinel.to_owned(),
        mcp: Vec::new(),
        budget: StepBudget::default(),
        cwd: repo_dir.clone(),
        checkpoint: repo_dir.join(".maestro/cp.json"),
        resume: None,
        extra_allowed_tools: Vec::new(),
    };
    let req_debug = format!("{role_req:?}");
    assert!(!req_debug.contains(prompt_sentinel));
    assert!(req_debug.contains("<prompt sha256:"));

    // 1. Run `notify test` and verify URL only hits stdout, never stderr or DB.
    let transport = Arc::new(RecordingTransport::new());
    let notify_out = run_notify_test(&paths, Profile::Personal, transport.clone());
    assert_eq!(notify_out.exit_code, 0);
    assert!(notify_out.stdout.contains(&topic));
    assert!(!notify_out.stdout.contains(token_sentinel));
    assert!(notify_out.stderr.is_empty());

    // 2. Run `hello-e2e` with a distinctive prompt input sentinel.
    let hello_target = repo_dir.join("hello.txt");
    let scripted = Arc::new(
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
                    fixture_id: "agy/neon-xhigh-ok".to_owned(),
                    exit_code: None,
                    on_spawn: Some(Arc::new(move |_spec| {
                        fs::write(&hello_target, "hola maestro\n").unwrap();
                    })),
                },
            ],
        )
        .unwrap(),
    );
    let approver = spawn_auto_approver(paths.sqlite_db(), project_id.clone());
    let run_inputs = vec![format!("task={prompt_sentinel}")];
    let transport_hello = Arc::clone(&transport);

    let hello_out = tokio::time::timeout(
        Duration::from_secs(15),
        execute_run_with(
            RunOptions {
                workflow: "hello-e2e",
                project: Some(&project_id),
                inputs: &run_inputs,
                cwd: &repo_dir,
                home: Some(&home),
                install_signals: false,
                exit_on_second_signal: false,
            },
            &loaded,
            &paths,
            CancellationToken::new(),
            move |job_id, artifacts_dir| {
                let active_groups = ActiveGroups::new();
                let shell_executor =
                    active_groups.wrap_real_executor(build_shell_executor(job_id, artifacts_dir));
                JobBackends {
                    agent_executor: scripted,
                    shell_executor,
                    transport: transport_hello,
                    active_groups,
                }
            },
        ),
    )
    .await
    .expect("hello-e2e should complete")
    .unwrap();
    let _ = approver.await.unwrap();
    assert_eq!(hello_out.exit_code, 0, "stderr: {}", hello_out.stderr);
    assert!(!hello_out.stderr.contains(&topic));
    assert!(!hello_out.stderr.contains(token_sentinel));

    // 3. Run a second role workflow with distinctive response_text and tool_input sentinels.
    let response_sentinel = "response-sentinel-body-never-logged-88822";
    let tool_input_sentinel = "tool-input-sentinel-never-logged-77733";
    fs::create_dir_all(paths.workflows_dir()).unwrap();
    fs::write(
        paths.workflows_dir().join("privacy-check.yaml"),
        concat!(
            "name: privacy-check\n",
            "profile: personal\n",
            "inputs:\n",
            "  note: { type: string, default: \"default\" }\n",
            "acceptance:\n",
            "  - \"¿Termina sin filtrar secretos?\"\n",
            "steps:\n",
            "  - id: summarize\n",
            "    role: summarize\n",
            "    context: [note]\n",
            "    out: out.md\n",
        ),
    )
    .unwrap();

    let claude_lines = vec![
        "{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"00000000-0000-4000-8000-000000000099\",\"model\":\"haiku\",\"permissionMode\":\"default\",\"apiKeySource\":\"none\"}".to_owned(),
        format!(
            "{{\"type\":\"assistant\",\"session_id\":\"00000000-0000-4000-8000-000000000099\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"name\":\"Read\",\"input\":{{\"path\":\"{tool_input_sentinel}\"}}}},{{\"type\":\"text\",\"text\":\"{response_sentinel}\"}}]}}}}"
        ),
        format!(
            "{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"num_turns\":1,\"session_id\":\"00000000-0000-4000-8000-000000000099\",\"result\":\"{response_sentinel}\",\"permission_denials\":[],\"usage\":{{\"input_tokens\":10,\"output_tokens\":20,\"cache_read_input_tokens\":0,\"cache_creation_input_tokens\":0}}}}"
        ),
    ];
    let custom_exec = Arc::new(FakeExecutor::from_lines(claude_lines, 0));
    let transport_privacy = Arc::clone(&transport);
    let privacy_inputs = vec![format!("note={prompt_sentinel}")];

    let privacy_out = execute_run_with(
        RunOptions {
            workflow: "privacy-check",
            project: Some(&project_id),
            inputs: &privacy_inputs,
            cwd: &repo_dir,
            home: Some(&home),
            install_signals: false,
            exit_on_second_signal: false,
        },
        &loaded,
        &paths,
        CancellationToken::new(),
        move |_job_id, _art| JobBackends {
            agent_executor: custom_exec,
            shell_executor: Arc::new(FakeExecutor::from_lines(Vec::new(), 0)),
            transport: transport_privacy,
            active_groups: ActiveGroups::new(),
        },
    )
    .await
    .unwrap();
    assert_eq!(privacy_out.exit_code, 0, "stderr: {}", privacy_out.stderr);
    let privacy_job = privacy_out.job_id.as_ref().expect("privacy job id");
    let out_path = repo_dir
        .join(".maestro")
        .join(privacy_job.as_str())
        .join("out.md");
    let out_content = fs::read_to_string(&out_path).unwrap();
    assert_eq!(out_content, response_sentinel);

    // 4. Audit every event in the SQLite event log: no prompt, response, tool_input, topic, or token.
    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    let events = store.events_for_project(&project_id, 0, 2000).unwrap();
    assert!(!events.is_empty());

    let mut saw_activity = false;
    let mut saw_notification = false;
    for env in &events {
        let json = serde_json::to_string(env).unwrap();
        assert!(
            !json.contains(prompt_sentinel),
            "event log leaked prompt: {json}"
        );
        assert!(
            !json.contains("You are acting in the"),
            "event log leaked role prompt template: {json}"
        );
        assert!(
            !json.contains(response_sentinel),
            "event log leaked response text: {json}"
        );
        assert!(
            !json.contains(tool_input_sentinel),
            "event log leaked tool_input: {json}"
        );
        assert!(
            !json.contains(&topic),
            "event log leaked ntfy topic: {json}"
        );
        assert!(
            !json.contains(token_sentinel),
            "event log leaked ntfy token: {json}"
        );

        match &env.event {
            Event::LogLine { text, .. } => {
                assert!(text.chars().count() <= LOG_LINE_MAX_CHARS);
                if text == "tool Read" {
                    saw_activity = true;
                }
            }
            Event::NotificationSent { .. } => {
                saw_notification = true;
            }
            _ => {}
        }
    }
    assert!(saw_activity, "expected redacted tool activity LogLine");
    assert!(saw_notification, "expected NotificationSent event");

    // 5. Audit all ntfy request bodies: bounded to 200 chars and free of prompt, response, topic, or token.
    let reqs = transport.requests();
    assert!(reqs.len() >= 3);
    for req in &reqs {
        assert!(req.body.chars().count() <= MAX_BODY_CHARS);
        assert!(!req.body.contains(prompt_sentinel));
        assert!(!req.body.contains(response_sentinel));
        assert!(!req.body.contains(tool_input_sentinel));
        assert!(!req.body.contains(&topic));
        assert!(!req.body.contains(token_sentinel));
    }
}
