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
#[path = "../src/tui_runner.rs"]
mod tui_runner;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use maestro_core::{
    approval_id, now_ms, Event, EventEnvelope, EventSink, JobId, JobStatus, Profile, ProjectId,
    Result, StepId,
};
use maestro_store::Store;
use maestro_tui::{App, Keymap, ModalState, PENDING_LAUNCH_TIMEOUT};
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use tempfile::tempdir;

use crate::config_loader::load_profile;
use crate::paths::{write_job_ref, ConfigPaths, REQUEST_GONE_MSG};
use crate::project_cmd::create_project;
use crate::tui_runner::{
    build_app, dispatch_ui_commands_with, prepare_log_file, refresh_views_and_launches,
    refresh_views_from_store, write_request_file, BackgroundRunSpec, BackgroundSpawner,
    DetachedBackgroundSpawner, DispatchContext, ExitSlot, LaunchTracker,
};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root should canonicalize")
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

fn plain(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn type_str(app: &mut App, km: &mut Keymap, text: &str) {
    for ch in text.chars() {
        app.handle_key(km, plain(ch));
    }
}

fn render_text(app: &App) -> String {
    let backend = TestBackend::new(100, 30);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let buf = terminal.backend().buffer();
    let mut lines = Vec::with_capacity(usize::from(buf.area.height));
    for y in 0..buf.area.height {
        let mut row = String::with_capacity(usize::from(buf.area.width));
        for x in 0..buf.area.width {
            row.push_str(buf[(x, y)].symbol());
        }
        lines.push(row);
    }
    lines.join("\n")
}

#[derive(Default)]
struct RecordingSpawner {
    calls: Mutex<Vec<(BackgroundRunSpec, ExitSlot)>>,
}

impl RecordingSpawner {
    fn recorded(&self) -> Vec<BackgroundRunSpec> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .map(|(spec, _)| spec.clone())
            .collect()
    }

    fn exit_slot(&self, index: usize) -> Option<ExitSlot> {
        self.calls
            .lock()
            .unwrap()
            .get(index)
            .map(|(_, slot)| slot.clone())
    }
}

impl BackgroundSpawner for RecordingSpawner {
    fn spawn(&self, spec: &BackgroundRunSpec) -> Result<ExitSlot> {
        let slot = ExitSlot::new();
        self.calls
            .lock()
            .unwrap()
            .push((spec.clone(), slot.clone()));
        Ok(slot)
    }
}

fn assert_ts_project_rand_name(path: &Path, project: &str, ext: &str) {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap();
    let stem = name
        .strip_suffix(ext)
        .unwrap_or_else(|| panic!("expected extension '{ext}', got '{name}'"));
    let parts: Vec<&str> = stem.splitn(3, '-').collect();
    assert_eq!(
        parts.len(),
        3,
        "expected <ts>-<project>-<rand>{ext}, got '{name}'"
    );
    assert!(
        !parts[0].is_empty() && parts[0].chars().all(|c| c.is_ascii_digit()),
        "expected numeric timestamp prefix in '{name}'"
    );
    assert_eq!(
        parts[1], project,
        "expected project '{project}' in '{name}'"
    );
    assert!(
        !parts[2].is_empty() && parts[2].chars().all(|c| c.is_ascii_hexdigit()),
        "expected hex random suffix in '{name}'"
    );
}

#[test]
fn create_project_modal_creates_and_focuses_tab() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let alpha_repo = home.join("Projects/alpha");
    let beta_repo = home.join("Projects/beta");
    fs::create_dir_all(alpha_repo.join(".git")).unwrap();
    fs::create_dir_all(beta_repo.join(".git")).unwrap();

    let mut loaded = load_profile(Profile::Personal, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);

    let alpha_id = ProjectId::new("alpha").unwrap();
    create_project(
        &loaded,
        &paths,
        alpha_id,
        alpha_repo.to_str().unwrap(),
        None,
        None,
    )
    .unwrap();

    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    let spawner = RecordingSpawner::default();
    let tracker = LaunchTracker::new();
    let ctx = DispatchContext {
        store: &store,
        loaded: &loaded,
        paths: &paths,
        spawner: &spawner,
        tracker: &tracker,
    };

    let mut app = build_app(&loaded, &paths, None, false).unwrap();
    assert_eq!(app.tabs.len(), 1);
    assert_eq!(app.active, 0);

    let mut km = Keymap::default();
    app.handle_key(&mut km, ctrl('a'));
    app.handle_key(&mut km, plain('c'));
    assert!(matches!(app.modal, Some(ModalState::CreateProject { .. })));

    let modal_text = render_text(&app);
    assert!(modal_text.contains("NUEVO PROYECTO"));
    assert!(modal_text.contains("check (opc.):"));
    assert!(!modal_text.contains("no disponible en Fase 1"));

    type_str(&mut app, &mut km, "beta");
    app.handle_key(&mut km, key(KeyCode::Tab));
    type_str(&mut app, &mut km, beta_repo.to_str().unwrap());
    app.handle_key(&mut km, key(KeyCode::Enter));

    let errors = dispatch_ui_commands_with(&mut app, &ctx);
    assert!(errors.is_empty(), "unexpected create errors: {errors:?}");
    assert!(app.modal.is_none());

    let beta_id = ProjectId::new("beta").unwrap();
    assert!(paths.project_file(&beta_id).is_file());
    assert_eq!(app.tabs.len(), 2);
    assert_eq!(app.active, 1);
    assert_eq!(app.active_tab().map(|t| t.config.id.as_str()), Some("beta"));
    assert!(spawner.recorded().is_empty());

    // Project list is refreshed in picker as well.
    app.handle_key(&mut km, ctrl('a'));
    app.handle_key(&mut km, plain('w'));
    let picker_text = render_text(&app);
    assert!(picker_text.contains("beta"));
}

#[test]
fn create_project_modal_shows_error_and_stays_open() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let alpha_repo = home.join("Projects/alpha");
    fs::create_dir_all(alpha_repo.join(".git")).unwrap();

    let mut loaded = load_profile(Profile::Personal, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);

    let alpha_id = ProjectId::new("alpha").unwrap();
    create_project(
        &loaded,
        &paths,
        alpha_id,
        alpha_repo.to_str().unwrap(),
        None,
        None,
    )
    .unwrap();

    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    let spawner = RecordingSpawner::default();
    let tracker = LaunchTracker::new();
    let ctx = DispatchContext {
        store: &store,
        loaded: &loaded,
        paths: &paths,
        spawner: &spawner,
        tracker: &tracker,
    };

    let mut app = build_app(&loaded, &paths, None, false).unwrap();
    let mut km = Keymap::default();

    // 1. Duplicate project ID keeps modal open with inline error.
    app.handle_key(&mut km, ctrl('a'));
    app.handle_key(&mut km, plain('c'));
    type_str(&mut app, &mut km, "alpha");
    app.handle_key(&mut km, key(KeyCode::Tab));
    type_str(&mut app, &mut km, alpha_repo.to_str().unwrap());
    app.handle_key(&mut km, key(KeyCode::Enter));

    let dup_errors = dispatch_ui_commands_with(&mut app, &ctx);
    assert!(!dup_errors.is_empty());
    assert!(matches!(
        app.modal,
        Some(ModalState::CreateProject {
            error: Some(ref msg),
            ..
        }) if !msg.is_empty()
    ));
    let rendered_dup = render_text(&app);
    assert!(
        rendered_dup.contains("error:"),
        "expected inline error in modal:\n{rendered_dup}"
    );
    assert_eq!(app.tabs.len(), 1);

    // 2. Invalid ID stays open with inline error without dispatching.
    app.handle_key(&mut km, key(KeyCode::Esc));
    assert!(app.modal.is_none());
    app.handle_key(&mut km, ctrl('a'));
    app.handle_key(&mut km, plain('c'));
    type_str(&mut app, &mut km, "Invalid_ID!");
    app.handle_key(&mut km, key(KeyCode::Tab));
    type_str(&mut app, &mut km, alpha_repo.to_str().unwrap());
    app.handle_key(&mut km, key(KeyCode::Enter));
    assert!(matches!(
        app.modal,
        Some(ModalState::CreateProject {
            error: Some(ref msg),
            ..
        }) if !msg.is_empty()
    ));
    assert!(app.take_commands().is_empty());

    // 3. Disallowed / missing path fails, keeps modal open, and creates no YAML file.
    app.handle_key(&mut km, key(KeyCode::Esc));
    app.handle_key(&mut km, ctrl('a'));
    app.handle_key(&mut km, plain('c'));
    type_str(&mut app, &mut km, "gamma");
    app.handle_key(&mut km, key(KeyCode::Tab));
    type_str(&mut app, &mut km, "/nonexistent/not-a-git-repo");
    app.handle_key(&mut km, key(KeyCode::Enter));

    let bad_path_errors = dispatch_ui_commands_with(&mut app, &ctx);
    assert!(!bad_path_errors.is_empty());
    assert!(matches!(
        app.modal,
        Some(ModalState::CreateProject { error: Some(_), .. })
    ));
    assert!(!paths
        .project_file(&ProjectId::new("gamma").unwrap())
        .exists());
    assert_eq!(app.tabs.len(), 1);
}

#[test]
fn request_submit_writes_0600_file_and_spawns_once_without_request_in_argv() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let alpha_repo = home.join("Projects/alpha");
    fs::create_dir_all(alpha_repo.join(".git")).unwrap();

    let mut loaded = load_profile(Profile::Personal, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);

    let alpha_id = ProjectId::new("alpha").unwrap();
    create_project(
        &loaded,
        &paths,
        alpha_id.clone(),
        alpha_repo.to_str().unwrap(),
        None,
        None,
    )
    .unwrap();

    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    let spawner = RecordingSpawner::default();
    let tracker = LaunchTracker::new();
    let ctx = DispatchContext {
        store: &store,
        loaded: &loaded,
        paths: &paths,
        spawner: &spawner,
        tracker: &tracker,
    };

    let mut app = build_app(&loaded, &paths, None, false).unwrap();
    let mut km = Keymap::default();

    let request_text = "arreglar quiet-req-sentinel-7731 en login";
    app.handle_key(&mut km, plain('i'));
    assert!(app.request_focused);
    type_str(&mut app, &mut km, request_text);
    assert!(!app.should_quit);
    assert!(app.modal.is_none());

    app.handle_key(&mut km, key(KeyCode::Enter));
    assert!(!app.request_focused);
    assert!(app.request_input.is_empty());

    let errors = dispatch_ui_commands_with(&mut app, &ctx);
    assert!(errors.is_empty(), "unexpected submit errors: {errors:?}");

    let calls = spawner.recorded();
    assert_eq!(calls.len(), 1, "expected exactly one background spawn");
    let spec = &calls[0];

    let expected_repo = repo_root().to_string_lossy().into_owned();
    assert_eq!(spec.args.len(), 10);
    assert_eq!(
        &spec.args[..9],
        &[
            "--profile",
            "personal",
            "--repo",
            expected_repo.as_str(),
            "run",
            "ask",
            "--project",
            "alpha",
            "--request-file",
        ]
    );

    // Request text must never appear in argv and no shell/tmux/bypass tokens may appear.
    for arg in &spec.args {
        assert!(!arg.contains("quiet-req-sentinel-7731"));
        assert!(!arg.contains("arreglar"));
        assert_ne!(arg, "-c");
        assert_ne!(arg, "tmux");
        assert_ne!(arg, "--dangerously-skip-permissions");
        assert_ne!(arg, "--continue");
    }

    let req_path = Path::new(&spec.args[9]);
    let requests_dir = paths.state_root.join("requests");
    assert!(req_path.starts_with(&requests_dir));
    assert_ts_project_rand_name(req_path, "alpha", ".md");

    let dir_mode = fs::metadata(&requests_dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700, "requests dir must be 0700");

    let file_mode = fs::metadata(req_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(file_mode, 0o600, "request file must be 0600");

    let saved = fs::read_to_string(req_path).unwrap();
    assert_eq!(saved, request_text);

    assert!(spec.log_path.starts_with(paths.state_root.join("logs")));
    assert_ts_project_rand_name(&spec.log_path, "alpha", ".log");

    // TUI displays "job lanzado" without leaking the request text anywhere.
    assert_eq!(app.status_notice.as_deref(), Some("job lanzado"));
    let rendered = render_text(&app);
    assert!(
        rendered.contains("job lanzado"),
        "expected 'job lanzado' in TUI:\n{rendered}"
    );
    assert!(!rendered.contains("quiet-req-sentinel-7731"));
    assert!(app.tabs[0].view.log.iter().any(|l| l == "job lanzado"));
    assert!(!app.tabs[0]
        .view
        .log
        .iter()
        .any(|l| l.contains("quiet-req-sentinel-7731")));

    // Event log must never receive the request text.
    let events = store.events_for_project(&alpha_id, 0, 500).unwrap();
    for env in &events {
        let json = serde_json::to_string(env).unwrap();
        assert!(!json.contains("quiet-req-sentinel-7731"));
    }
}

#[test]
fn second_submit_same_project_is_rejected() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let alpha_repo = home.join("Projects/alpha");
    let beta_repo = home.join("Projects/beta");
    fs::create_dir_all(alpha_repo.join(".git")).unwrap();
    fs::create_dir_all(beta_repo.join(".git")).unwrap();

    let mut loaded = load_profile(Profile::Personal, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);

    let alpha_id = ProjectId::new("alpha").unwrap();
    let beta_id = ProjectId::new("beta").unwrap();
    create_project(
        &loaded,
        &paths,
        alpha_id.clone(),
        alpha_repo.to_str().unwrap(),
        None,
        None,
    )
    .unwrap();
    create_project(
        &loaded,
        &paths,
        beta_id.clone(),
        beta_repo.to_str().unwrap(),
        None,
        None,
    )
    .unwrap();

    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    let spawner = RecordingSpawner::default();
    let tracker = LaunchTracker::new();
    let ctx = DispatchContext {
        store: &store,
        loaded: &loaded,
        paths: &paths,
        spawner: &spawner,
        tracker: &tracker,
    };

    let mut app = build_app(&loaded, &paths, None, false).unwrap();
    let mut km = Keymap::default();

    // 1. First submit on alpha succeeds.
    app.handle_key(&mut km, plain('i'));
    type_str(&mut app, &mut km, "primer pedido en alpha");
    app.handle_key(&mut km, key(KeyCode::Enter));
    assert!(dispatch_ui_commands_with(&mut app, &ctx).is_empty());
    assert_eq!(spawner.recorded().len(), 1);

    // 2. Projection records a live `ask` job (Running) for alpha.
    let job1 = JobId::new("j20261126-160000-aa01").unwrap();
    store
        .create_job_with_runner(&alpha_id, &job1, "ask", 4242)
        .unwrap();
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: Profile::Personal,
            project: alpha_id.clone(),
            job: Some(job1.clone()),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Queued,
                to: JobStatus::Running,
            },
        })
        .unwrap();
    refresh_views_from_store(&mut app, &store);

    // 3. Second submit on alpha is rejected with the exact user-facing message and no spawn.
    app.handle_key(&mut km, plain('i'));
    type_str(&mut app, &mut km, "segundo pedido bloqueado");
    app.handle_key(&mut km, key(KeyCode::Enter));
    let _ = dispatch_ui_commands_with(&mut app, &ctx);

    assert_eq!(
        app.status_notice.as_deref(),
        Some("ya hay un pedido corriendo en alpha")
    );
    assert!(render_text(&app).contains("ya hay un pedido corriendo en alpha"));
    assert_eq!(spawner.recorded().len(), 1);

    // 4. WaitingApproval is still live -> rejected as well.
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: Profile::Personal,
            project: alpha_id.clone(),
            job: Some(job1.clone()),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Running,
                to: JobStatus::WaitingApproval,
            },
        })
        .unwrap();
    refresh_views_from_store(&mut app, &store);
    app.handle_key(&mut km, plain('i'));
    type_str(&mut app, &mut km, "tercer pedido bloqueado");
    app.handle_key(&mut km, key(KeyCode::Enter));
    let _ = dispatch_ui_commands_with(&mut app, &ctx);
    assert_eq!(
        app.status_notice.as_deref(),
        Some("ya hay un pedido corriendo en alpha")
    );
    assert_eq!(spawner.recorded().len(), 1);

    // 5. Runner-side check also rejects when a live `ask` job exists in store before UI poll.
    let job_beta = JobId::new("j20261126-160001-bb02").unwrap();
    store
        .create_job_with_runner(&beta_id, &job_beta, "ask", 4243)
        .unwrap();
    app.handle_key(&mut km, ctrl('a'));
    app.handle_key(&mut km, plain('2'));
    app.handle_key(&mut km, plain('i'));
    type_str(&mut app, &mut km, "pedido beta sin refrescar");
    app.handle_key(&mut km, key(KeyCode::Enter));
    let beta_errs = dispatch_ui_commands_with(&mut app, &ctx);
    assert_eq!(beta_errs.len(), 1);
    assert_eq!(beta_errs[0].message, "ya hay un pedido corriendo en beta");
    assert_eq!(
        app.status_notice.as_deref(),
        Some("ya hay un pedido corriendo en beta")
    );
    assert_eq!(spawner.recorded().len(), 1);

    // 6. Once alpha's `ask` finishes (Done), a new submit succeeds.
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: Profile::Personal,
            project: alpha_id.clone(),
            job: Some(job1.clone()),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::WaitingApproval,
                to: JobStatus::Running,
            },
        })
        .unwrap();
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: Profile::Personal,
            project: alpha_id,
            job: Some(job1),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Running,
                to: JobStatus::Done,
            },
        })
        .unwrap();
    refresh_views_from_store(&mut app, &store);

    app.handle_key(&mut km, ctrl('a'));
    app.handle_key(&mut km, plain('1'));
    app.handle_key(&mut km, plain('i'));
    type_str(&mut app, &mut km, "pedido luego de terminar");
    app.handle_key(&mut km, key(KeyCode::Enter));
    assert!(dispatch_ui_commands_with(&mut app, &ctx).is_empty());
    assert_eq!(app.status_notice.as_deref(), Some("job lanzado"));
    assert_eq!(spawner.recorded().len(), 2);
}

#[test]
fn request_and_log_dirs_have_strict_modes() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let alpha_repo = home.join("Projects/alpha");
    fs::create_dir_all(alpha_repo.join(".git")).unwrap();

    let mut loaded = load_profile(Profile::Personal, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);

    let alpha_id = ProjectId::new("alpha").unwrap();
    create_project(
        &loaded,
        &paths,
        alpha_id.clone(),
        alpha_repo.to_str().unwrap(),
        None,
        None,
    )
    .unwrap();

    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    let spawner = RecordingSpawner::default();
    let tracker = LaunchTracker::new();
    let ctx = DispatchContext {
        store: &store,
        loaded: &loaded,
        paths: &paths,
        spawner: &spawner,
        tracker: &tracker,
    };

    let mut app = build_app(&loaded, &paths, None, false).unwrap();
    let mut km = Keymap::default();

    app.handle_key(&mut km, plain('i'));
    type_str(&mut app, &mut km, "revisar permisos estrictos");
    app.handle_key(&mut km, key(KeyCode::Enter));
    assert!(dispatch_ui_commands_with(&mut app, &ctx).is_empty());

    let calls = spawner.recorded();
    assert_eq!(calls.len(), 1);
    let spec = &calls[0];
    let req_path = Path::new(&spec.args[9]);
    let requests_dir = paths.state_root.join("requests");
    let logs_dir = paths.state_root.join("logs");

    assert_eq!(
        fs::metadata(&requests_dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(req_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_ts_project_rand_name(req_path, "alpha", ".md");

    assert_eq!(
        fs::metadata(&logs_dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&spec.log_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_ts_project_rand_name(&spec.log_path, "alpha", ".log");

    // Repeated creations at the same timestamp produce distinct `<ts>-<project>-<rand>` files.
    let fixed_ts = 1_795_680_000_000;
    let r1 = write_request_file(&paths.state_root, &alpha_id, fixed_ts, "one").unwrap();
    let r2 = write_request_file(&paths.state_root, &alpha_id, fixed_ts, "two").unwrap();
    assert_ne!(r1, r2);
    assert_eq!(
        fs::metadata(&r1).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(&r2).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let l1 = prepare_log_file(&paths.state_root, &alpha_id, fixed_ts).unwrap();
    let l2 = prepare_log_file(&paths.state_root, &alpha_id, fixed_ts).unwrap();
    assert_ne!(l1, l2);
    assert_eq!(
        fs::metadata(&l1).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(&l2).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn approval_summary_from_store_shows_exact_command() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let alpha_repo = home.join("Projects/alpha");
    fs::create_dir_all(alpha_repo.join(".git")).unwrap();

    let mut loaded = load_profile(Profile::Personal, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);

    let alpha_id = ProjectId::new("alpha").unwrap();
    create_project(
        &loaded,
        &paths,
        alpha_id.clone(),
        alpha_repo.to_str().unwrap(),
        None,
        None,
    )
    .unwrap();

    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    let mut app = build_app(&loaded, &paths, None, false).unwrap();

    let job = JobId::new("j20261127-100000-aa01").unwrap();
    let step = StepId::new("implement").unwrap();
    let ts = now_ms();
    let exact_cmd = "comando: cargo test --workspace -- --nocapture";
    let exact_claude = "permiso: Bash(cargo test --workspace), Write(src/x.rs)";

    store
        .create_job_with_runner(&alpha_id, &job, "ask", 4242)
        .unwrap();
    for ev in [
        EventEnvelope {
            seq: None,
            ts_ms: ts,
            profile: Profile::Personal,
            project: alpha_id.clone(),
            job: Some(job.clone()),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Queued,
                to: JobStatus::Running,
            },
        },
        EventEnvelope {
            seq: None,
            ts_ms: ts + 10,
            profile: Profile::Personal,
            project: alpha_id.clone(),
            job: Some(job.clone()),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Running,
                to: JobStatus::WaitingApproval,
            },
        },
        EventEnvelope {
            seq: None,
            ts_ms: ts + 20,
            profile: Profile::Personal,
            project: alpha_id.clone(),
            job: Some(job.clone()),
            step: Some(step.clone()),
            event: Event::ApprovalRequested {
                id: approval_id(&job, &step, 1),
                summary: exact_cmd.to_owned(),
            },
        },
        EventEnvelope {
            seq: None,
            ts_ms: ts + 30,
            profile: Profile::Personal,
            project: alpha_id.clone(),
            job: Some(job.clone()),
            step: Some(step.clone()),
            event: Event::ApprovalRequested {
                id: approval_id(&job, &step, 2),
                summary: exact_claude.to_owned(),
            },
        },
    ] {
        store.append(ev).unwrap();
    }

    // Event log stays redacted while `pending_approvals` holds the exact command/rules.
    let events = store.events_for_project(&alpha_id, 0, 500).unwrap();
    let mut saw_redacted_cmd = false;
    let mut saw_redacted_claude = false;
    for env in &events {
        let json = serde_json::to_string(env).unwrap();
        assert!(
            !json.contains("cargo test --workspace"),
            "event log must remain redacted: {json}"
        );
        assert!(
            !json.contains("src/x.rs"),
            "event log must remain redacted: {json}"
        );
        if let Event::ApprovalRequested { summary, .. } = &env.event {
            if summary.starts_with("comando: <sha256:") {
                saw_redacted_cmd = true;
            }
            if summary.starts_with("permiso: Bash(<sha256:") {
                saw_redacted_claude = true;
            }
        }
    }
    assert!(saw_redacted_cmd);
    assert!(saw_redacted_claude);

    let pending = store.pending_approvals(Some(&alpha_id)).unwrap();
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0].summary, exact_cmd);
    assert_eq!(pending[1].summary, exact_claude);

    // Refreshing from store hydrates `view.approvals` summaries from `pending_approvals`.
    refresh_views_from_store(&mut app, &store);
    assert_eq!(app.tabs[0].view.approvals.len(), 2);
    assert_eq!(app.tabs[0].view.approvals[0].summary, exact_cmd);
    assert_eq!(app.tabs[0].view.approvals[1].summary, exact_claude);

    let rendered = render_text(&app);
    let compact = rendered
        .lines()
        .map(|l| l.trim_matches(|c| c == '│' || c == ' '))
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        compact.contains(exact_cmd),
        "approval bar must show exact command:\n{rendered}"
    );
    assert!(
        !rendered.contains("<sha256:"),
        "approval bar must not show sha256 hash:\n{rendered}"
    );

    // Confirm modal shows exact command as well.
    let mut km = Keymap::default();
    app.handle_key(&mut km, plain('a'));
    assert!(matches!(app.modal, Some(ModalState::ConfirmApprove { .. })));
    let modal_rendered = render_text(&app);
    assert!(
        modal_rendered.contains(exact_cmd),
        "confirm modal must show exact command:\n{modal_rendered}"
    );
    assert!(
        !modal_rendered.contains("<sha256:"),
        "confirm modal must not show sha256 hash:\n{modal_rendered}"
    );

    // Focusing second approval shows exact Claude permission rules.
    app.handle_key(&mut km, key(KeyCode::Esc));
    app.handle_key(&mut km, key(KeyCode::Down));
    let claude_rendered = render_text(&app);
    let claude_compact = claude_rendered
        .lines()
        .map(|l| l.trim_matches(|c| c == '│' || c == ' '))
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        claude_compact.contains(exact_claude),
        "approval bar must show exact Claude rules:\n{claude_rendered}"
    );
    assert!(
        !claude_rendered.contains("<sha256:"),
        "approval bar must not show sha256 hash:\n{claude_rendered}"
    );
}

#[test]
fn early_child_failure_before_job_created_shows_status_notice() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let alpha_repo = home.join("Projects/alpha");
    fs::create_dir_all(alpha_repo.join(".git")).unwrap();

    let mut loaded = load_profile(Profile::Personal, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);

    let alpha_id = ProjectId::new("alpha").unwrap();
    create_project(
        &loaded,
        &paths,
        alpha_id.clone(),
        alpha_repo.to_str().unwrap(),
        None,
        None,
    )
    .unwrap();

    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    let spawner = RecordingSpawner::default();
    let tracker = LaunchTracker::new();
    let ctx = DispatchContext {
        store: &store,
        loaded: &loaded,
        paths: &paths,
        spawner: &spawner,
        tracker: &tracker,
    };

    let mut app = build_app(&loaded, &paths, None, false).unwrap();
    let mut km = Keymap::default();

    // 1. Child exits non-zero (code 2) before creating any job -> status line alerts with log path.
    app.handle_key(&mut km, plain('i'));
    type_str(&mut app, &mut km, "pedido que falla al arrancar");
    app.handle_key(&mut km, key(KeyCode::Enter));
    assert!(dispatch_ui_commands_with(&mut app, &ctx).is_empty());
    assert_eq!(app.status_notice.as_deref(), Some("job lanzado"));
    assert!(app.has_pending_launch(&alpha_id));

    let log_path = spawner.recorded()[0].log_path.clone();
    spawner.exit_slot(0).unwrap().set(2);
    refresh_views_and_launches(&mut app, &store, &tracker);

    let expected = format!("falló al arrancar, ver {}", log_path.display());
    assert_eq!(app.status_notice.as_deref(), Some(expected.as_str()));
    assert!(render_text(&app).contains("falló al arrancar, ver "));
    assert!(app.tabs[0].view.log.iter().any(|l| l == &expected));
    assert!(
        !app.has_pending_launch(&alpha_id),
        "failed launch must clear pending marker"
    );

    // 2. If `JobCreated` WAS recorded and the job later exits non-zero (e.g. blocked = 3),
    //    do not display the startup failure notice.
    app.handle_key(&mut km, plain('i'));
    type_str(&mut app, &mut km, "pedido que si arranca y luego bloquea");
    app.handle_key(&mut km, key(KeyCode::Enter));
    assert!(dispatch_ui_commands_with(&mut app, &ctx).is_empty());
    assert_eq!(app.status_notice.as_deref(), Some("job lanzado"));

    let job = JobId::new("j20261127-101500-bb02").unwrap();
    let ts = now_ms();
    store
        .create_job_with_runner(&alpha_id, &job, "ask", 4242)
        .unwrap();
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: ts,
            profile: Profile::Personal,
            project: alpha_id.clone(),
            job: Some(job.clone()),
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
            ts_ms: ts + 10,
            profile: Profile::Personal,
            project: alpha_id.clone(),
            job: Some(job),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Running,
                to: JobStatus::Blocked,
            },
        })
        .unwrap();
    spawner.exit_slot(1).unwrap().set(3);
    refresh_views_and_launches(&mut app, &store, &tracker);
    assert!(
        !app.status_notice
            .as_deref()
            .unwrap_or("")
            .contains("falló al arrancar"),
        "blocked job after JobCreated must not be flagged as startup failure: {:?}",
        app.status_notice
    );

    // 3. Real DetachedBackgroundSpawner reaper thread records exit code != 0 for a failing child.
    let real_log = prepare_log_file(&paths.state_root, &alpha_id, now_ms()).unwrap();
    let failing_spec = BackgroundRunSpec {
        program: PathBuf::from(env!("CARGO_BIN_EXE_maestro")),
        args: vec!["--profile".to_owned(), "invalid-profile".to_owned()],
        log_path: real_log.clone(),
    };
    let baseline = app.tabs[0].view.last_seq;
    let slot = DetachedBackgroundSpawner.spawn(&failing_spec).unwrap();
    tracker.record(alpha_id.clone(), real_log.clone(), baseline, slot.clone());

    for _ in 0..250 {
        if slot.get().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        slot.get(),
        Some(2),
        "reaper thread must capture non-zero child exit code"
    );

    refresh_views_and_launches(&mut app, &store, &tracker);
    let expected_real = format!("falló al arrancar, ver {}", real_log.display());
    assert_eq!(app.status_notice.as_deref(), Some(expected_real.as_str()));
    assert!(
        !fs::read_to_string(&real_log).unwrap().trim().is_empty(),
        "child error must be captured in log file"
    );
}

#[test]
fn pending_launch_blocks_duplicate_submit_until_job_created_or_timeout() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let alpha_repo = home.join("Projects/alpha");
    let beta_repo = home.join("Projects/beta");
    fs::create_dir_all(alpha_repo.join(".git")).unwrap();
    fs::create_dir_all(beta_repo.join(".git")).unwrap();

    let mut loaded = load_profile(Profile::Personal, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);

    let alpha_id = ProjectId::new("alpha").unwrap();
    let beta_id = ProjectId::new("beta").unwrap();
    create_project(
        &loaded,
        &paths,
        alpha_id.clone(),
        alpha_repo.to_str().unwrap(),
        None,
        None,
    )
    .unwrap();
    create_project(
        &loaded,
        &paths,
        beta_id.clone(),
        beta_repo.to_str().unwrap(),
        None,
        None,
    )
    .unwrap();

    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    let spawner = RecordingSpawner::default();
    let tracker = LaunchTracker::new();
    let ctx = DispatchContext {
        store: &store,
        loaded: &loaded,
        paths: &paths,
        spawner: &spawner,
        tracker: &tracker,
    };

    let mut app = build_app(&loaded, &paths, None, false).unwrap();
    let mut km = Keymap::default();

    // 1. First submit on alpha marks alpha as pending launch before any JobCreated appears.
    app.handle_key(&mut km, plain('i'));
    type_str(&mut app, &mut km, "primer pedido en alpha");
    app.handle_key(&mut km, key(KeyCode::Enter));
    assert!(dispatch_ui_commands_with(&mut app, &ctx).is_empty());
    assert_eq!(spawner.recorded().len(), 1);
    assert!(app.has_pending_launch(&alpha_id));
    assert!(!app.tabs[0].view.has_live_ask());

    // 2. Immediate second Enter on alpha (while JobCreated has NOT arrived yet) is blocked.
    app.handle_key(&mut km, plain('i'));
    type_str(&mut app, &mut km, "segundo pedido en carrera");
    app.handle_key(&mut km, key(KeyCode::Enter));
    assert!(dispatch_ui_commands_with(&mut app, &ctx).is_empty());
    assert_eq!(
        app.status_notice.as_deref(),
        Some("ya hay un pedido corriendo en alpha")
    );
    assert_eq!(spawner.recorded().len(), 1);

    // 3. Pending-launch marker is per project: beta can still launch immediately.
    app.handle_key(&mut km, ctrl('a'));
    app.handle_key(&mut km, plain('2'));
    let before_beta = Instant::now();
    app.handle_key(&mut km, plain('i'));
    type_str(&mut app, &mut km, "pedido independiente en beta");
    app.handle_key(&mut km, key(KeyCode::Enter));
    assert!(dispatch_ui_commands_with(&mut app, &ctx).is_empty());
    let after_beta = Instant::now();
    assert_eq!(spawner.recorded().len(), 2);
    assert!(app.has_pending_launch(&beta_id));

    // 4. JobCreated for alpha clears alpha's pending marker (leaving beta's intact).
    let job_alpha = JobId::new("j20261127-102000-cc03").unwrap();
    store
        .create_job_with_runner(&alpha_id, &job_alpha, "ask", 7777)
        .unwrap();
    refresh_views_from_store(&mut app, &store);
    assert!(!app.has_pending_launch(&alpha_id));
    assert!(app.tabs[0].view.has_live_ask());
    assert!(app.has_pending_launch(&beta_id));

    // 5. Without JobCreated, beta stays blocked until the 30 s timeout expires, then allows launch.
    assert_eq!(PENDING_LAUNCH_TIMEOUT, Duration::from_secs(30));
    assert!(app.has_pending_launch_at(&beta_id, before_beta + Duration::from_secs(29)));
    assert!(!app.has_pending_launch_at(&beta_id, after_beta + PENDING_LAUNCH_TIMEOUT));

    app.prune_expired_launches(after_beta + PENDING_LAUNCH_TIMEOUT);
    assert!(!app.has_pending_launch(&beta_id));

    app.handle_key(&mut km, plain('i'));
    type_str(&mut app, &mut km, "reintento en beta tras timeout");
    app.handle_key(&mut km, key(KeyCode::Enter));
    assert!(dispatch_ui_commands_with(&mut app, &ctx).is_empty());
    assert_eq!(spawner.recorded().len(), 3);
    assert_eq!(app.status_notice.as_deref(), Some("job lanzado"));
}

#[test]
fn background_spawn_inherits_custom_repo_flag() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let custom_repo = dir.path().join("custom-maestro-home");
    fs::create_dir_all(&custom_repo).unwrap();
    let paths =
        isolated_paths(dir.path(), Profile::Personal).with_maestro_home(custom_repo.clone());
    let alpha_repo = home.join("Projects/alpha");
    fs::create_dir_all(alpha_repo.join(".git")).unwrap();

    let mut loaded = load_profile(Profile::Personal, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);
    let alpha_id = ProjectId::new("alpha").unwrap();
    create_project(
        &loaded,
        &paths,
        alpha_id,
        alpha_repo.to_str().unwrap(),
        None,
        None,
    )
    .unwrap();

    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    let spawner = RecordingSpawner::default();
    let tracker = LaunchTracker::new();
    let ctx = DispatchContext {
        store: &store,
        loaded: &loaded,
        paths: &paths,
        spawner: &spawner,
        tracker: &tracker,
    };

    let mut app = build_app(&loaded, &paths, None, false).unwrap();
    let mut km = Keymap::default();
    app.handle_key(&mut km, plain('i'));
    type_str(&mut app, &mut km, "verificar herencia de repo");
    app.handle_key(&mut km, key(KeyCode::Enter));
    assert!(dispatch_ui_commands_with(&mut app, &ctx).is_empty());

    let calls = spawner.recorded();
    assert_eq!(calls.len(), 1);
    let repo_flag_pos = calls[0]
        .args
        .iter()
        .position(|a| a == "--repo")
        .expect("spawned child must receive --repo flag");
    assert_eq!(
        calls[0].args.get(repo_flag_pos + 1).map(String::as_str),
        custom_repo.to_str()
    );
}

#[test]
fn key_r_dispatches_retry_spawn_and_enforces_guards() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let alpha_repo = home.join("Projects/alpha");
    fs::create_dir_all(alpha_repo.join(".git")).unwrap();

    let mut loaded = load_profile(Profile::Personal, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);
    let alpha_id = ProjectId::new("alpha").unwrap();
    create_project(
        &loaded,
        &paths,
        alpha_id.clone(),
        alpha_repo.to_str().unwrap(),
        None,
        None,
    )
    .unwrap();

    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    let blocked_job = JobId::new("j20261127-121014-e25d").unwrap();
    let step = StepId::new("plan").unwrap();
    let ts = now_ms();

    store
        .create_job_with_runner(&alpha_id, &blocked_job, "ask", 4242)
        .unwrap();
    for ev in [
        EventEnvelope {
            seq: None,
            ts_ms: ts,
            profile: Profile::Personal,
            project: alpha_id.clone(),
            job: Some(blocked_job.clone()),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Queued,
                to: JobStatus::Running,
            },
        },
        EventEnvelope {
            seq: None,
            ts_ms: ts + 10,
            profile: Profile::Personal,
            project: alpha_id.clone(),
            job: Some(blocked_job.clone()),
            step: Some(step),
            event: Event::StepFinished {
                outcome: maestro_core::Outcome::Failure(maestro_core::ErrorCode::BudgetExceeded),
                exit_code: Some(1),
                detail: Some("step exceeded turns budget: 11 > 10".to_owned()),
            },
        },
        EventEnvelope {
            seq: None,
            ts_ms: ts + 20,
            profile: Profile::Personal,
            project: alpha_id.clone(),
            job: Some(blocked_job.clone()),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Running,
                to: JobStatus::Blocked,
            },
        },
    ] {
        store.append(ev).unwrap();
    }

    let secret_text = "TUI_RETRY_SECRET_9911";
    let req_file = write_request_file(&paths.state_root, &alpha_id, ts, secret_text).unwrap();
    write_job_ref(&paths, &blocked_job, Some(&req_file), &[]).unwrap();

    let spawner = RecordingSpawner::default();
    let tracker = LaunchTracker::new();
    let ctx = DispatchContext {
        store: &store,
        loaded: &loaded,
        paths: &paths,
        spawner: &spawner,
        tracker: &tracker,
    };

    let mut app = build_app(&loaded, &paths, None, false).unwrap();
    let mut km = Keymap::default();

    // 1. Pressing `R` on a blocked job spawns `current_exe --profile personal --repo <repo> retry <job>`.
    app.handle_key(
        &mut km,
        KeyEvent::new(KeyCode::Char('R'), KeyModifiers::SHIFT),
    );
    let errs = dispatch_ui_commands_with(&mut app, &ctx);
    assert!(
        errs.is_empty(),
        "unexpected retry dispatch errors: {errs:?}"
    );

    let calls = spawner.recorded();
    assert_eq!(calls.len(), 1);
    let expected_repo = repo_root().to_string_lossy().into_owned();
    assert_eq!(
        calls[0].args,
        vec![
            "--profile",
            "personal",
            "--repo",
            expected_repo.as_str(),
            "retry",
            blocked_job.as_str(),
        ]
    );
    for arg in &calls[0].args {
        assert!(!arg.contains(secret_text));
    }
    assert!(calls[0].log_path.starts_with(paths.state_root.join("logs")));
    assert_eq!(
        fs::metadata(&calls[0].log_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert!(app.has_pending_launch(&alpha_id));
    assert_eq!(app.status_notice.as_deref(), Some("job reintentado"));

    // 2. If the saved request file is gone, pressing `R` spawns nothing and surfaces REQUEST_GONE_MSG.
    app.clear_pending_launch(&alpha_id);
    fs::remove_file(&req_file).unwrap();
    app.handle_key(
        &mut km,
        KeyEvent::new(KeyCode::Char('R'), KeyModifiers::SHIFT),
    );
    let missing_errs = dispatch_ui_commands_with(&mut app, &ctx);
    assert_eq!(missing_errs.len(), 1);
    assert_eq!(app.status_notice.as_deref(), Some(REQUEST_GONE_MSG));
    assert!(!app.has_pending_launch(&alpha_id));
    assert_eq!(spawner.recorded().len(), 1);

    // 3. One-live-ask-per-project rule: if another live `ask` job appears in store before refresh,
    //    dispatching `R` rejects with "ya hay un pedido corriendo en alpha" and spawns nothing.
    let req_file2 = write_request_file(&paths.state_root, &alpha_id, ts + 1, secret_text).unwrap();
    write_job_ref(&paths, &blocked_job, Some(&req_file2), &[]).unwrap();
    let live_job = JobId::new("j20261127-121500-live").unwrap();
    store
        .create_job_with_runner(&alpha_id, &live_job, "ask", 5151)
        .unwrap();

    app.handle_key(
        &mut km,
        KeyEvent::new(KeyCode::Char('R'), KeyModifiers::SHIFT),
    );
    let live_errs = dispatch_ui_commands_with(&mut app, &ctx);
    assert_eq!(live_errs.len(), 1);
    assert_eq!(
        app.status_notice.as_deref(),
        Some("ya hay un pedido corriendo en alpha")
    );
    assert!(!app.has_pending_launch(&alpha_id));
    assert_eq!(spawner.recorded().len(), 1);
}
