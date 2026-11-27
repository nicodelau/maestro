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

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use maestro_core::{
    now_ms, Event, EventEnvelope, EventSink, JobId, JobStatus, Profile, ProjectId, Result,
};
use maestro_store::Store;
use maestro_tui::{App, Keymap, ModalState};
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use tempfile::tempdir;

use crate::config_loader::load_profile;
use crate::paths::ConfigPaths;
use crate::project_cmd::create_project;
use crate::tui_runner::{
    build_app, dispatch_ui_commands_with, prepare_log_file, refresh_views_from_store,
    write_request_file, BackgroundRunSpec, BackgroundSpawner, DispatchContext,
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
    calls: Mutex<Vec<BackgroundRunSpec>>,
}

impl RecordingSpawner {
    fn recorded(&self) -> Vec<BackgroundRunSpec> {
        self.calls.lock().unwrap().clone()
    }
}

impl BackgroundSpawner for RecordingSpawner {
    fn spawn(&self, spec: &BackgroundRunSpec) -> Result<()> {
        self.calls.lock().unwrap().push(spec.clone());
        Ok(())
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
    let ctx = DispatchContext {
        store: &store,
        loaded: &loaded,
        paths: &paths,
        spawner: &spawner,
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
    let ctx = DispatchContext {
        store: &store,
        loaded: &loaded,
        paths: &paths,
        spawner: &spawner,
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
    let ctx = DispatchContext {
        store: &store,
        loaded: &loaded,
        paths: &paths,
        spawner: &spawner,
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

    assert_eq!(spec.args.len(), 8);
    assert_eq!(
        &spec.args[..7],
        &[
            "--profile",
            "personal",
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

    let req_path = Path::new(&spec.args[7]);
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
    let ctx = DispatchContext {
        store: &store,
        loaded: &loaded,
        paths: &paths,
        spawner: &spawner,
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
    let ctx = DispatchContext {
        store: &store,
        loaded: &loaded,
        paths: &paths,
        spawner: &spawner,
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
    let req_path = Path::new(&spec.args[7]);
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
