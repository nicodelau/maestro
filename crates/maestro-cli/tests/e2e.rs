#[allow(dead_code)]
#[path = "../src/paths.rs"]
mod paths;

#[allow(dead_code)]
#[path = "../src/config_loader.rs"]
mod config_loader;

#[allow(dead_code)]
#[path = "../src/validate_cmd.rs"]
mod validate_cmd;

#[allow(dead_code)]
#[path = "../src/project_cmd.rs"]
mod project_cmd;

#[allow(dead_code)]
#[path = "../src/tui_runner.rs"]
mod tui_runner;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use maestro_adapters::ClaudeAdapter;
use maestro_core::{
    now_ms, AgentKind, Event, EventEnvelope, EventSink, JobId, JobStatus, Profile, ProjectConfig,
    ProjectId, SessionRegistry, StepId,
};
use maestro_engine::ValidatedWorkflow;
use maestro_store::Store;
use maestro_supervisor::{
    AgyPermits, ClaudePermits, FakeExecutor, McpCatalog, StepRun, Supervisor, SupervisorConfig,
};
use maestro_tui::{App, Keymap, ProjectView, Session};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::Color;
use ratatui::Terminal;
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

use crate::config_loader::load_profile;
use crate::paths::ConfigPaths;
use crate::tui_runner::{build_app, refresh_views_from_store};
use crate::validate_cmd::validate_workflow;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root should canonicalize")
}

fn fixtures_root() -> PathBuf {
    repo_root().join("tests/fixtures")
}

fn isolated_paths(root: &Path, profile: Profile) -> ConfigPaths {
    ConfigPaths::from_xdg(
        Some(&root.join("xdg-config")),
        Some(&root.join("xdg-state")),
        Some(&root.join("home")),
        profile,
    )
    .expect("isolated XDG paths should resolve")
}

fn render_app(app: &App) -> Buffer {
    let backend = TestBackend::new(100, 30);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    terminal.backend().buffer().clone()
}

fn buffer_text(buf: &Buffer) -> String {
    let mut lines = Vec::with_capacity(usize::from(buf.area.height));
    for y in 0..buf.area.height {
        let mut row = String::with_capacity(usize::from(buf.area.width));
        for x in 0..buf.area.width {
            let sym = buf[(x, y)].symbol();
            if !sym.is_empty() {
                row.push_str(sym);
            }
        }
        lines.push(row);
    }
    lines.join("\n")
}

async fn execute_validated_step(
    validated: &ValidatedWorkflow,
    sup: &Supervisor,
    project: ProjectId,
    job: JobId,
    cwd: PathBuf,
) {
    if let Some(first) = validated.plan().steps.first() {
        let _ = sup
            .run_step(
                StepRun {
                    project,
                    job,
                    step: first.id.clone(),
                    adapter: Arc::new(ClaudeAdapter),
                    prompt: "validate-gated prompt".to_owned(),
                    model_slug: "claude-opus-5-5".to_owned(),
                    resume: None,
                    mcp_servers: Vec::new(),
                    timeout: Duration::from_secs(30),
                    cwd,
                },
                CancellationToken::new(),
            )
            .await;
    }
}

#[tokio::test]
async fn invalid_workflow_never_reaches_executor() {
    let root = repo_root();
    let dir = tempdir().unwrap();
    let paths = isolated_paths(dir.path(), Profile::Work);
    let loaded = load_profile(Profile::Work, &paths).unwrap();
    let store = Arc::new(Store::open(&paths.sqlite_db(), Profile::Work).unwrap());
    let exec = Arc::new(FakeExecutor::from_manifest(&fixtures_root(), "claude/ok").unwrap());

    let sup = Supervisor::new(
        exec.clone(),
        store.clone(),
        store,
        loaded.guard.clone().with_home(dir.path()),
        Arc::new(
            AgyPermits::new(
                loaded.profile.agy.max_procs,
                loaded.profile.agy.max_agy_per_project,
            )
            .unwrap(),
        ),
        Arc::new(ClaudePermits::new(loaded.profile.claude.max_procs).unwrap()),
        McpCatalog::empty(),
        paths.state_root.clone(),
        SupervisorConfig::default(),
    );

    let invalid_wf = root.join("crates/maestro-engine/tests/fixtures/invalid/many.yaml");
    let validation = validate_workflow(&invalid_wf, &loaded, &paths, Some(&root));

    match validation {
        Ok((validated, _warnings)) => {
            execute_validated_step(
                &validated,
                &sup,
                ProjectId::new("work-example").unwrap(),
                JobId::new("job-never").unwrap(),
                dir.path().to_path_buf(),
            )
            .await;
            panic!("invalid workflow must not validate");
        }
        Err(issues) => {
            assert!(
                issues.len() >= 5,
                "expected multiple issues, got {issues:?}"
            );
        }
    }

    assert_eq!(exec.spawn_count(), 0);
}

#[tokio::test]
async fn e2e_claude_fixture_to_store_to_tui_snapshot() {
    let dir = tempdir().unwrap();
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let loaded = load_profile(Profile::Personal, &paths).unwrap();
    let store = Arc::new(Store::open(&paths.sqlite_db(), Profile::Personal).unwrap());
    let exec = Arc::new(FakeExecutor::from_manifest(&fixtures_root(), "claude/ok").unwrap());

    let sup = Supervisor::new(
        exec.clone(),
        store.clone(),
        store.clone(),
        loaded.guard.clone().with_home(dir.path()),
        Arc::new(
            AgyPermits::new(
                loaded.profile.agy.max_procs,
                loaded.profile.agy.max_agy_per_project,
            )
            .unwrap(),
        ),
        Arc::new(ClaudePermits::new(loaded.profile.claude.max_procs).unwrap()),
        McpCatalog::empty(),
        paths.state_root.clone(),
        SupervisorConfig::default(),
    );

    let project_id = ProjectId::new("maestro").unwrap();
    let job_id = JobId::new("job-e2e-1").unwrap();
    let step_id = StepId::new("summarize").unwrap();
    let raw_prompt = "e2e-private-prompt-never-logged";

    store.create_job(&project_id, &job_id, "minimal").unwrap();
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: Profile::Personal,
            project: project_id.clone(),
            job: Some(job_id.clone()),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Queued,
                to: JobStatus::Running,
            },
        })
        .unwrap();
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: Profile::Personal,
            project: project_id.clone(),
            job: Some(job_id.clone()),
            step: Some(step_id.clone()),
            event: Event::StepStatusChanged {
                from: JobStatus::Queued,
                to: JobStatus::Running,
            },
        })
        .unwrap();

    let res = sup
        .run_step(
            StepRun {
                project: project_id.clone(),
                job: job_id.clone(),
                step: step_id,
                adapter: Arc::new(ClaudeAdapter),
                prompt: raw_prompt.to_owned(),
                model_slug: "claude-opus-5-5".to_owned(),
                resume: None,
                mcp_servers: Vec::new(),
                timeout: Duration::from_secs(30),
                cwd: dir.path().to_path_buf(),
            },
            CancellationToken::new(),
        )
        .await;

    assert!(res.is_success(), "expected success, got {:?}", res.outcome);
    assert_eq!(exec.spawn_count(), 1);
    let session_id = "00000000-0000-4000-8000-000000000001";
    assert!(store.is_recorded(AgentKind::Claude, session_id).unwrap());

    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: Profile::Personal,
            project: project_id.clone(),
            job: Some(job_id),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Running,
                to: JobStatus::Done,
            },
        })
        .unwrap();

    let events = store.events_for_project(&project_id, 0, 500).unwrap();
    assert!(!events.is_empty());
    for env in &events {
        let serialized = serde_json::to_string(env).unwrap();
        assert!(
            !serialized.contains(raw_prompt),
            "event log must not persist prompt"
        );
    }

    let view = ProjectView::fold(&project_id, &events);
    let project_cfg = ProjectConfig {
        id: project_id.clone(),
        name: "maestro".to_owned(),
        profile: Profile::Personal,
        repo: "~/Projects/maestro".to_owned(),
        default_branch: "main".to_owned(),
        workflows: vec!["side-project-feature".to_owned()],
        router: None,
        mcp: Vec::new(),
        budget: None,
        layout: "default".to_owned(),
        memory: None,
        notify: None,
    };

    let session = Session::default_for(Profile::Personal, std::slice::from_ref(&project_id));
    let views = vec![(project_cfg, view)];
    let app = App::new(Profile::Personal, loaded.theme.clone(), session, views);

    let buf = render_app(&app);
    assert_eq!(buf[(0, 0)].fg, Color::Rgb(0x2E, 0xC4, 0xB6));
    insta::assert_snapshot!(
        "e2e_claude_fixture_to_store_to_tui_snapshot",
        buffer_text(&buf)
    );
}

#[test]
fn demo_mode_renders_without_spawning_processes() {
    let dir = tempdir().unwrap();

    let personal_paths = isolated_paths(dir.path(), Profile::Personal);
    let personal_loaded = load_profile(Profile::Personal, &personal_paths).unwrap();
    let mut app = build_app(&personal_loaded, &personal_paths, None, true).unwrap();
    let buf = render_app(&app);
    assert_eq!(buf[(0, 0)].fg, Color::Rgb(0x2E, 0xC4, 0xB6));
    let text = buffer_text(&buf);
    assert!(text.contains("MAESTRO · PERSONAL"));
    assert!(text.contains("1:maestro"));
    assert!(text.contains("2:blog"));
    assert!(text.contains("3:api"));
    assert!(text.contains("18.6k"));
    assert!(!personal_paths.sqlite_db().exists());

    let mut keymap = Keymap::default();
    let ctrl_a = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL);
    let _ = keymap.handle(ctrl_a);
    app.apply(keymap.handle(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE)));
    assert_eq!(app.active, 1);

    let _ = keymap.handle(ctrl_a);
    app.apply(keymap.handle(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE)));
    assert!(app.zoom);

    let work_paths = isolated_paths(dir.path(), Profile::Work);
    let work_loaded = load_profile(Profile::Work, &work_paths).unwrap();
    let work_app = build_app(&work_loaded, &work_paths, None, true).unwrap();
    let work_buf = render_app(&work_app);
    assert_eq!(work_buf[(0, 0)].fg, Color::Rgb(0xF5, 0xA6, 0x23));
    assert!(buffer_text(&work_buf).contains("MAESTRO · WORK"));
    assert!(!work_paths.sqlite_db().exists());
}

#[test]
fn tui_refresh_reads_incrementally_past_500_events_and_keeps_warnings() {
    let dir = tempdir().unwrap();
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let loaded = load_profile(Profile::Personal, &paths).unwrap();
    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    let project_id = ProjectId::new("maestro").unwrap();

    for idx in 1..=550 {
        store
            .append(EventEnvelope {
                seq: None,
                ts_ms: now_ms(),
                profile: Profile::Personal,
                project: project_id.clone(),
                job: None,
                step: None,
                event: Event::log_line(None, format!("line-{idx}")),
            })
            .unwrap();
    }

    let project_cfg = ProjectConfig {
        id: project_id.clone(),
        name: "maestro".to_owned(),
        profile: Profile::Personal,
        repo: "~/Projects/maestro".to_owned(),
        default_branch: "main".to_owned(),
        workflows: vec!["side-project-feature".to_owned()],
        router: None,
        mcp: Vec::new(),
        budget: None,
        layout: "default".to_owned(),
        memory: None,
        notify: None,
    };
    let session = Session::default_for(Profile::Personal, std::slice::from_ref(&project_id));
    let mut app = App::new(
        Profile::Personal,
        loaded.theme.clone(),
        session,
        vec![(project_cfg, ProjectView::default())],
    );

    refresh_views_from_store(&mut app, &store);
    assert_eq!(app.tabs[0].view.last_seq, 550);
    let log = &app.tabs[0].view.log;
    assert_eq!(log.back().map(String::as_str), Some("line-550"));

    app.tabs[0]
        .view
        .push_log_line("WARN startup warning".to_owned());
    refresh_views_from_store(&mut app, &store);
    let log = &app.tabs[0].view.log;
    assert!(log.iter().any(|l| l == "WARN startup warning"));

    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: Profile::Personal,
            project: project_id,
            job: None,
            step: None,
            event: Event::log_line(None, "line-551"),
        })
        .unwrap();
    refresh_views_from_store(&mut app, &store);
    assert_eq!(app.tabs[0].view.last_seq, 551);
    let log = &app.tabs[0].view.log;
    assert_eq!(log.back().map(String::as_str), Some("line-551"));
    assert!(log.iter().any(|l| l == "WARN startup warning"));
}
