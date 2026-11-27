use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossterm::event::{self, Event as TermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use maestro_core::{
    now_ms, Control, ControlOrigin, ControlQueue, ErrorCode, Event, EventEnvelope, EventSink,
    JobId, JobStatus, MaestroError, Profile, ProjectConfig, ProjectId, Result,
};
use maestro_store::Store;
use maestro_tui::{
    demo, load_session, save_session, Action, App, Keymap, ModalState, ProjectView,
    RepoArtifactPreview, Session, UiCommand,
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

use crate::config_loader::{self, LoadedProfile};
use crate::paths::{lookup_request_ref, ConfigPaths, RequestRefLookup, REQUEST_GONE_MSG};
use crate::project_cmd;

const EVENT_QUERY_LIMIT: usize = 500;
const POLL_INTERVAL: Duration = Duration::from_millis(100);
const STALE_AFTER_MS: i64 = 30_000;

/// Specification of a detached background `maestro run ask` invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackgroundRunSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub log_path: PathBuf,
}

/// Shared exit-code slot filled by the background reaper thread when a spawned runner exits.
#[derive(Debug, Default, Clone)]
pub struct ExitSlot {
    code: Arc<Mutex<Option<i32>>>,
}

impl ExitSlot {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&self, exit_code: i32) {
        if let Ok(mut guard) = self.code.lock() {
            *guard = Some(exit_code);
        }
    }

    pub fn get(&self) -> Option<i32> {
        self.code.lock().ok().and_then(|guard| *guard)
    }
}

#[derive(Debug, Clone)]
struct TrackedLaunch {
    project: ProjectId,
    log_path: PathBuf,
    baseline_seq: i64,
    saw_job_created: bool,
    exit_slot: ExitSlot,
}

/// Tracks detached background `run ask` launches so early exits (code != 0 before `JobCreated`)
/// are reported in the TUI status line with their log file path.
#[derive(Debug, Default)]
pub struct LaunchTracker {
    launches: Mutex<Vec<TrackedLaunch>>,
}

impl LaunchTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(
        &self,
        project: ProjectId,
        log_path: PathBuf,
        baseline_seq: i64,
        exit_slot: ExitSlot,
    ) {
        if let Ok(mut guard) = self.launches.lock() {
            guard.push(TrackedLaunch {
                project,
                log_path,
                baseline_seq,
                saw_job_created: false,
                exit_slot,
            });
        }
    }

    fn mark_job_created(&self, created: &[(ProjectId, i64)]) {
        if created.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.launches.lock() {
            for launch in guard.iter_mut() {
                if created
                    .iter()
                    .any(|(proj, seq)| proj == &launch.project && *seq > launch.baseline_seq)
                {
                    launch.saw_job_created = true;
                }
            }
            guard.retain(|launch| !launch.saw_job_created);
        }
    }

    fn drain_exited(&self) -> Vec<(TrackedLaunch, i32)> {
        let Ok(mut guard) = self.launches.lock() else {
            return Vec::new();
        };
        let mut exited = Vec::new();
        let mut still_running = Vec::with_capacity(guard.len());
        for launch in guard.drain(..) {
            if let Some(code) = launch.exit_slot.get() {
                exited.push((launch, code));
            } else {
                still_running.push(launch);
            }
        }
        *guard = still_running;
        exited
    }
}

/// Injectable launcher for detached background runs so tests never spawn real processes.
pub trait BackgroundSpawner: Send + Sync {
    fn spawn(&self, spec: &BackgroundRunSpec) -> Result<ExitSlot>;
}

/// Production spawner that launches `maestro run ask` in its own session (`setsid`),
/// with null stdin, stdout/stderr redirected to the profile logs directory (`0700`/`0600`),
/// and a reaper thread that `wait()`s the child and records its exit code.
#[derive(Debug, Default, Clone, Copy)]
pub struct DetachedBackgroundSpawner;

impl BackgroundSpawner for DetachedBackgroundSpawner {
    fn spawn(&self, spec: &BackgroundRunSpec) -> Result<ExitSlot> {
        if let Some(parent) = spec.log_path.parent() {
            ensure_strict_dir(parent, "logs")?;
        }

        let mut opts = OpenOptions::new();
        opts.create(true).append(true);
        #[cfg(unix)]
        {
            opts.mode(0o600);
        }
        let stdout_file = opts.open(&spec.log_path).map_err(|err| {
            MaestroError::new(
                ErrorCode::StoreError,
                format!(
                    "failed to open log file '{}': {err}",
                    spec.log_path.display()
                ),
            )
        })?;
        #[cfg(unix)]
        {
            stdout_file
                .set_permissions(fs::Permissions::from_mode(0o600))
                .map_err(|err| {
                    MaestroError::new(
                        ErrorCode::StoreError,
                        format!(
                            "failed to set permissions on log file '{}': {err}",
                            spec.log_path.display()
                        ),
                    )
                })?;
        }
        let stderr_file = stdout_file.try_clone().map_err(|err| {
            MaestroError::new(
                ErrorCode::StoreError,
                format!(
                    "failed to clone log handle '{}': {err}",
                    spec.log_path.display()
                ),
            )
        })?;

        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args)
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout_file))
            .stderr(Stdio::from(stderr_file));

        #[cfg(unix)]
        {
            // SAFETY: `libc::setsid` is async-signal-safe and places the detached runner in a
            // new session/process group so it survives if the TUI closes.
            unsafe {
                cmd.pre_exec(|| {
                    if libc::setsid() == -1 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }

        let mut child = cmd.spawn().map_err(|err| {
            MaestroError::new(
                ErrorCode::Unknown,
                format!(
                    "failed to spawn background run '{}': {err}",
                    spec.program.display()
                ),
            )
        })?;

        let exit_slot = ExitSlot::new();
        let reaper_slot = exit_slot.clone();
        let _ = std::thread::Builder::new()
            .name("maestro-bg-reaper".to_owned())
            .spawn(move || {
                let exit_code = match child.wait() {
                    Ok(status) => status.code().unwrap_or(1),
                    Err(_) => 1,
                };
                reaper_slot.set(exit_code);
            });

        Ok(exit_slot)
    }
}

/// Dependencies required to dispatch all TUI commands against the active profile.
pub struct DispatchContext<'a> {
    pub store: &'a Store,
    pub loaded: &'a LoadedProfile,
    pub paths: &'a ConfigPaths,
    pub spawner: &'a dyn BackgroundSpawner,
    pub tracker: &'a LaunchTracker,
}

/// Builds the initial TUI [`App`] state from demo events or from the profile's SQLite event log.
///
/// In `--demo` mode, no external processes are spawned and no SQLite database or session file
/// is created or mutated. In live mode, stale runners (>30 s heartbeat) are marked `blocked`
/// without sending any OS signals, and [`RepoArtifactPreview`] is attached.
pub fn build_app(
    loaded: &LoadedProfile,
    paths: &ConfigPaths,
    focus_project: Option<&ProjectId>,
    use_demo: bool,
) -> Result<App> {
    let profile = loaded.profile.name;

    if use_demo {
        let projects = demo_projects(profile)?;
        let ids: Vec<ProjectId> = projects.iter().map(|p| p.id.clone()).collect();
        let events = demo::fake_events(profile, &ids);
        let views: Vec<(ProjectConfig, ProjectView)> = projects
            .into_iter()
            .map(|proj| {
                let view = ProjectView::fold(&proj.id, &events);
                (proj, view)
            })
            .collect();

        let mut session = Session::default_for(profile, &ids);
        apply_focus_project(&mut session, &ids, focus_project)?;
        return Ok(App::new(profile, loaded.theme.clone(), session, views));
    }

    let (projects, load_errors) = config_loader::load_projects(paths, loaded);
    let store = Store::open(&paths.sqlite_db(), profile)?;
    let _ = recover_stale_jobs_on_startup(&store, now_ms(), STALE_AFTER_MS);

    let known: Vec<ProjectId> = projects.iter().map(|p| p.id.clone()).collect();
    let (mut session, session_warnings) = load_session(&paths.session_json(), profile, &known)?;
    apply_focus_project(&mut session, &known, focus_project)?;

    let repo_roots = build_repo_roots(&projects);
    let views = projects
        .into_iter()
        .map(|proj| {
            let view = ProjectView::for_project(proj.id.clone());
            (proj, view)
        })
        .collect();

    let mut app = App::new(profile, loaded.theme.clone(), session, views);
    app.set_artifact_preview(Arc::new(RepoArtifactPreview::new(repo_roots)));
    refresh_views_from_store(&mut app, &store);

    if let Some(active_tab) = app.tabs.get_mut(app.active) {
        for (path, err) in load_errors {
            active_tab
                .view
                .push_log_line(format!("WARN {}: {err}", path.display()));
        }
        for warn in session_warnings {
            active_tab.view.push_log_line(format!("WARN {warn}"));
        }
    }

    Ok(app)
}

/// Runs the interactive Ratatui event loop on the current terminal and persists session state on exit.
pub fn run_tui(
    loaded: &LoadedProfile,
    paths: &ConfigPaths,
    focus_project: Option<&ProjectId>,
    use_demo: bool,
) -> Result<()> {
    let mut app = build_app(loaded, paths, focus_project, use_demo)?;
    let store = if use_demo {
        None
    } else {
        Some(Store::open(&paths.sqlite_db(), loaded.profile.name)?)
    };
    let spawner = DetachedBackgroundSpawner;
    let tracker = LaunchTracker::new();

    enable_raw_mode().map_err(|err| {
        MaestroError::new(
            ErrorCode::Unknown,
            format!("failed to enable raw terminal mode: {err}"),
        )
    })?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen).map_err(|err| {
        let _ = disable_raw_mode();
        MaestroError::new(
            ErrorCode::Unknown,
            format!("failed to enter alternate screen: {err}"),
        )
    })?;
    let _guard = TerminalGuard;

    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend).map_err(|err| {
        MaestroError::new(
            ErrorCode::Unknown,
            format!("failed to initialize terminal backend: {err}"),
        )
    })?;

    let mut keymap = Keymap::default();

    loop {
        if let Some(ref db) = store {
            refresh_views_and_launches(&mut app, db, &tracker);
        }

        terminal
            .draw(|f| app.render(f))
            .map_err(|err| MaestroError::new(ErrorCode::Unknown, format!("draw failed: {err}")))?;

        let ready = event::poll(POLL_INTERVAL).map_err(|err| {
            MaestroError::new(
                ErrorCode::Unknown,
                format!("terminal event poll failed: {err}"),
            )
        })?;
        if !ready {
            continue;
        }

        let term_ev = event::read().map_err(|err| {
            MaestroError::new(
                ErrorCode::Unknown,
                format!("terminal event read failed: {err}"),
            )
        })?;

        if let TermEvent::Key(key) = term_ev {
            if key.kind != KeyEventKind::Press {
                continue;
            }

            if app.modal.is_some() || app.request_focused {
                app.handle_key(&mut keymap, key);
                dispatch_in_loop(&mut app, store.as_ref(), loaded, paths, &spawner, &tracker);
                if app.should_quit {
                    break;
                }
                continue;
            }

            let action = keymap.handle(key);
            if matches!(
                action,
                Action::Passthrough(KeyEvent {
                    code: KeyCode::Char('c'),
                    modifiers: KeyModifiers::CONTROL,
                    ..
                })
            ) {
                break;
            }

            app.apply(action);
            dispatch_in_loop(&mut app, store.as_ref(), loaded, paths, &spawner, &tracker);
            if app.should_quit {
                break;
            }
        }
    }

    if !use_demo {
        save_session(&paths.session_json(), &app.session())?;
    }

    Ok(())
}

fn dispatch_in_loop(
    app: &mut App,
    store: Option<&Store>,
    loaded: &LoadedProfile,
    paths: &ConfigPaths,
    spawner: &dyn BackgroundSpawner,
    tracker: &LaunchTracker,
) {
    if let Some(db) = store {
        let ctx = DispatchContext {
            store: db,
            loaded,
            paths,
            spawner,
            tracker,
        };
        let errors = dispatch_ui_commands_with(app, &ctx);
        if let Some(last_err) = errors.last() {
            if matches!(app.modal, Some(ModalState::CreateProject { .. })) {
                app.set_create_project_error(last_err.message.clone());
            } else if last_err.message.starts_with("ya hay un pedido")
                || last_err.message == REQUEST_GONE_MSG
            {
                app.set_status_notice(last_err.message.clone());
            } else {
                app.set_status_notice(format!("error: {}", last_err.message));
            }
        }
    } else {
        for cmd in app.take_commands() {
            match cmd {
                UiCommand::CreateProject { .. } => {
                    app.set_create_project_error(
                        "modo demo: crear proyectos requiere modo en vivo",
                    );
                }
                UiCommand::SubmitRequest { project, .. } => {
                    app.clear_pending_launch(&project);
                    app.set_status_notice("modo demo: no se lanzan jobs");
                }
                UiCommand::RetryJob { .. } => {
                    if let Some(project) = app.active_tab().map(|t| t.config.id.clone()) {
                        app.clear_pending_launch(&project);
                    }
                    app.set_status_notice("modo demo: no se lanzan jobs");
                }
                UiCommand::Approve { .. }
                | UiCommand::Reject { .. }
                | UiCommand::CancelJob { .. } => {}
            }
        }
    }
}

struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let mut stdout = io::stdout();
        let _ = execute!(stdout, LeaveAlternateScreen);
    }
}

/// Incrementally tails new events from `store` for every project tab using `App::apply_events`
/// without re-folding past events (§7.7), then refreshes pending approval summaries from the
/// `approvals` table so the TUI shows exact commands/rules instead of redacted hashes.
pub fn refresh_views_from_store(app: &mut App, store: &Store) {
    let _ = refresh_views_from_store_inner(app, store);
}

/// Tails store events and reconciles tracked background launches, surfacing early child exit
/// failures (non-zero exit before any `JobCreated`) in the TUI status line.
pub fn refresh_views_and_launches(app: &mut App, store: &Store, tracker: &LaunchTracker) {
    let created = refresh_views_from_store_inner(app, store);
    tracker.mark_job_created(&created);

    let exited = tracker.drain_exited();
    for (launch, exit_code) in exited {
        if exit_code != 0 {
            let late_created = refresh_views_from_store_inner(app, store);
            tracker.mark_job_created(&late_created);
            let saw_late = late_created
                .iter()
                .any(|(proj, seq)| proj == &launch.project && *seq > launch.baseline_seq);
            let job_created = launch.saw_job_created
                || saw_late
                || has_job_created_since(store, &launch.project, launch.baseline_seq);
            if !job_created {
                app.clear_pending_launch(&launch.project);
                let notice = format!("falló al arrancar, ver {}", launch.log_path.display());
                app.set_status_notice(notice.clone());
                if let Some(tab) = app.tabs.iter_mut().find(|t| t.config.id == launch.project) {
                    tab.view.push_log_line(notice);
                } else if let Some(tab) = app.tabs.get_mut(app.active) {
                    tab.view.push_log_line(notice);
                }
            }
        } else if !launch.saw_job_created
            && !has_job_created_since(store, &launch.project, launch.baseline_seq)
        {
            app.clear_pending_launch(&launch.project);
        }
    }
}

fn refresh_views_from_store_inner(app: &mut App, store: &Store) -> Vec<(ProjectId, i64)> {
    let mut created_events = Vec::new();
    let tab_count = app.tabs.len();
    for idx in 0..tab_count {
        let project = app.tabs[idx].config.id.clone();
        loop {
            let after_seq = app.tabs[idx].view.last_seq;
            let Ok(events) = store.events_for_project(&project, after_seq, EVENT_QUERY_LIMIT)
            else {
                break;
            };
            let count = events.len();
            if count == 0 {
                break;
            }
            for ev in &events {
                if matches!(ev.event, Event::JobCreated { .. }) {
                    created_events.push((project.clone(), ev.seq.unwrap_or(0)));
                }
            }
            app.apply_events(&project, &events);
            if count < EVENT_QUERY_LIMIT || app.tabs[idx].view.last_seq <= after_seq {
                break;
            }
        }
        if !app.tabs[idx].view.approvals.is_empty() {
            if let Ok(pending) = store.pending_approvals(Some(&project)) {
                for row in pending {
                    if let Some(apr) = app.tabs[idx]
                        .view
                        .approvals
                        .iter_mut()
                        .find(|a| a.id == row.id)
                    {
                        apr.summary = row.summary;
                    }
                }
            }
        }
    }
    created_events
}

fn has_job_created_since(store: &Store, project: &ProjectId, baseline_seq: i64) -> bool {
    let mut cursor = baseline_seq;
    loop {
        let Ok(events) = store.events_for_project(project, cursor, EVENT_QUERY_LIMIT) else {
            return false;
        };
        if events.is_empty() {
            return false;
        }
        if events
            .iter()
            .any(|env| matches!(env.event, Event::JobCreated { .. }))
        {
            return true;
        }
        let next_cursor = events.iter().filter_map(|e| e.seq).max().unwrap_or(cursor);
        if events.len() < EVENT_QUERY_LIMIT || next_cursor <= cursor {
            return false;
        }
        cursor = next_cursor;
    }
}

/// Drains pending [`UiCommand`] items from `app` and executes control-queue commands,
/// project creation via `project_cmd::create_project`, and detached `run ask` launches.
pub fn dispatch_ui_commands_with(app: &mut App, ctx: &DispatchContext<'_>) -> Vec<MaestroError> {
    let commands = app.take_commands();
    let mut errors = Vec::new();
    for cmd in commands {
        match cmd {
            UiCommand::Approve { approval_id } => {
                if let Err(err) = enqueue_approval_control(ctx.store, &approval_id, true) {
                    app.set_status_notice(format!("error: {}", err.message));
                    push_active_warn(app, &err);
                    errors.push(err);
                }
            }
            UiCommand::Reject { approval_id } => {
                if let Err(err) = enqueue_approval_control(ctx.store, &approval_id, false) {
                    app.set_status_notice(format!("error: {}", err.message));
                    push_active_warn(app, &err);
                    errors.push(err);
                }
            }
            UiCommand::CancelJob { job } => {
                if let Err(err) = ctx.store.enqueue(&job, Control::Cancel, ControlOrigin::Tui) {
                    app.set_status_notice(format!("error: {}", err.message));
                    push_active_warn(app, &err);
                    errors.push(err);
                }
            }
            UiCommand::CreateProject { id, repo, check } => {
                if let Err(err) = create_project_from_modal(app, ctx, &id, &repo, check) {
                    app.set_create_project_error(err.message.clone());
                    errors.push(err);
                }
            }
            UiCommand::SubmitRequest { project, text } => {
                if let Err(err) = submit_request(app, ctx, &project, &text) {
                    app.clear_pending_launch(&project);
                    if err.message.starts_with("ya hay un pedido") {
                        app.set_status_notice(err.message.clone());
                    } else {
                        app.set_status_notice(format!("error: {}", err.message));
                    }
                    push_active_warn(app, &err);
                    errors.push(err);
                }
            }
            UiCommand::RetryJob { job } => {
                if let Err(err) = retry_job(app, ctx, &job) {
                    if let Some(project) = find_project_for_job(app, ctx.store, &job) {
                        app.clear_pending_launch(&project);
                    }
                    if err.message.starts_with("ya hay un pedido")
                        || err.message == REQUEST_GONE_MSG
                    {
                        app.set_status_notice(err.message.clone());
                    } else {
                        app.set_status_notice(format!("error: {}", err.message));
                    }
                    push_active_warn(app, &err);
                    errors.push(err);
                }
            }
        }
    }
    errors
}

/// Writes request text to `<state_root>/requests/<ts>-<project>-<rand>.md` with dir mode `0700`
/// and file mode `0600` using `create_new`.
pub fn write_request_file(
    state_root: &Path,
    project: &ProjectId,
    ts_ms: i64,
    text: &str,
) -> Result<PathBuf> {
    let requests_dir = state_root.join("requests");
    ensure_strict_dir(&requests_dir, "requests")?;

    for attempt in 0u32..1_000 {
        let rand = random_hex_suffix(ts_ms, attempt);
        let file_name = format!("{ts_ms}-{}-{rand}.md", project.as_str());
        let path = requests_dir.join(file_name);

        match create_strict_file(&path, "request") {
            Ok(Some(mut file)) => {
                file.write_all(text.as_bytes()).map_err(|err| {
                    MaestroError::new(
                        ErrorCode::StoreError,
                        format!("failed to write request file '{}': {err}", path.display()),
                    )
                })?;
                file.sync_all().map_err(|err| {
                    MaestroError::new(
                        ErrorCode::StoreError,
                        format!("failed to sync request file '{}': {err}", path.display()),
                    )
                })?;
                return Ok(path);
            }
            Ok(None) => continue,
            Err(err) => return Err(err),
        }
    }

    Err(MaestroError::new(
        ErrorCode::StoreError,
        "failed to allocate unique request file path",
    ))
}

/// Creates `<state_root>/logs` (`0700`) and a strict `0600` log file `<ts>-<project>-<rand>.log`.
pub fn prepare_log_file(state_root: &Path, project: &ProjectId, ts_ms: i64) -> Result<PathBuf> {
    let logs_dir = state_root.join("logs");
    ensure_strict_dir(&logs_dir, "logs")?;

    for attempt in 0u32..1_000 {
        let rand = random_hex_suffix(ts_ms, attempt);
        let file_name = format!("{ts_ms}-{}-{rand}.log", project.as_str());
        let path = logs_dir.join(file_name);

        match create_strict_file(&path, "log") {
            Ok(Some(_file)) => return Ok(path),
            Ok(None) => continue,
            Err(err) => return Err(err),
        }
    }

    Err(MaestroError::new(
        ErrorCode::StoreError,
        "failed to allocate unique log file path",
    ))
}

fn ensure_strict_dir(dir: &Path, label: &str) -> Result<()> {
    fs::create_dir_all(dir).map_err(|err| {
        MaestroError::new(
            ErrorCode::StoreError,
            format!("failed to create {label} dir '{}': {err}", dir.display()),
        )
    })?;
    #[cfg(unix)]
    {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|err| {
            MaestroError::new(
                ErrorCode::StoreError,
                format!(
                    "failed to set permissions on {label} dir '{}': {err}",
                    dir.display()
                ),
            )
        })?;
    }
    Ok(())
}

/// Opens `path` with `O_CREAT|O_EXCL` and mode `0600`. Returns `Ok(None)` on `AlreadyExists`.
fn create_strict_file(path: &Path, label: &str) -> Result<Option<File>> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        opts.mode(0o600);
    }
    match opts.open(path) {
        Ok(file) => {
            #[cfg(unix)]
            {
                file.set_permissions(fs::Permissions::from_mode(0o600))
                    .map_err(|err| {
                        MaestroError::new(
                            ErrorCode::StoreError,
                            format!(
                                "failed to set permissions on {label} file '{}': {err}",
                                path.display()
                            ),
                        )
                    })?;
            }
            Ok(Some(file))
        }
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(None),
        Err(err) => Err(MaestroError::new(
            ErrorCode::StoreError,
            format!("failed to create {label} file '{}': {err}", path.display()),
        )),
    }
}

fn random_hex_suffix(ts_ms: i64, attempt: u32) -> String {
    let mut bytes = [0u8; 4];
    let got_random = File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .is_ok();
    if !got_random {
        static FALLBACK_SEQ: AtomicU32 = AtomicU32::new(1);
        let seq = FALLBACK_SEQ.fetch_add(1, Ordering::Relaxed);
        let mixed = (ts_ms as u64)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .wrapping_add(u64::from(std::process::id()))
            .wrapping_add(u64::from(seq))
            .wrapping_add(u64::from(attempt));
        bytes = ((mixed >> 32) as u32).to_be_bytes();
    }
    format!(
        "{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3]
    )
}

fn create_project_from_modal(
    app: &mut App,
    ctx: &DispatchContext<'_>,
    raw_id: &str,
    raw_repo: &str,
    check: Option<Vec<String>>,
) -> Result<()> {
    let trimmed_id = raw_id.trim();
    let project_id = ProjectId::new(trimmed_id).map_err(|_| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("id inválido '{trimmed_id}': usar minúsculas, números y '-' (ej: mi-app)"),
        )
    })?;
    let repo = raw_repo.trim();
    let _created =
        project_cmd::create_project(ctx.loaded, ctx.paths, project_id.clone(), repo, None, check)?;

    let (projects, _load_errors) = config_loader::load_projects(ctx.paths, ctx.loaded);
    let repo_roots = build_repo_roots(&projects);
    app.set_artifact_preview(Arc::new(RepoArtifactPreview::new(repo_roots)));
    app.refresh_projects_and_focus(projects, &project_id);
    app.dismiss_modal();
    refresh_views_from_store(app, ctx.store);
    Ok(())
}

fn submit_request(
    app: &mut App,
    ctx: &DispatchContext<'_>,
    project: &ProjectId,
    text: &str,
) -> Result<()> {
    refresh_views_and_launches(app, ctx.store, ctx.tracker);
    let (has_live_ask, baseline_seq) = app
        .tabs
        .iter()
        .find(|t| &t.config.id == project)
        .map_or((false, 0), |t| (t.view.has_live_ask(), t.view.last_seq));
    if has_live_ask {
        return Err(MaestroError::new(
            ErrorCode::PolicyDenied,
            format!("ya hay un pedido corriendo en {project}"),
        ));
    }

    let ts_ms = now_ms();
    let request_file = write_request_file(&ctx.paths.state_root, project, ts_ms, text)?;
    let log_path = match prepare_log_file(&ctx.paths.state_root, project, ts_ms) {
        Ok(p) => p,
        Err(err) => {
            let _ = fs::remove_file(&request_file);
            return Err(err);
        }
    };
    let program = match std::env::current_exe() {
        Ok(p) => p,
        Err(err) => {
            let _ = fs::remove_file(&request_file);
            let _ = fs::remove_file(&log_path);
            return Err(MaestroError::new(
                ErrorCode::Unknown,
                format!("failed to resolve current executable: {err}"),
            ));
        }
    };

    let mut args = vec![
        "--profile".to_owned(),
        ctx.loaded.profile.name.as_str().to_owned(),
    ];
    if let Some(maestro_home) = ctx.paths.maestro_home.as_deref() {
        args.push("--repo".to_owned());
        args.push(maestro_home.to_string_lossy().into_owned());
    }
    args.extend([
        "run".to_owned(),
        "ask".to_owned(),
        "--project".to_owned(),
        project.as_str().to_owned(),
        "--request-file".to_owned(),
        request_file.to_string_lossy().into_owned(),
    ]);

    let spec = BackgroundRunSpec {
        program,
        args,
        log_path: log_path.clone(),
    };

    let exit_slot = match ctx.spawner.spawn(&spec) {
        Ok(slot) => slot,
        Err(err) => {
            let _ = fs::remove_file(&request_file);
            let _ = fs::remove_file(&log_path);
            return Err(err);
        }
    };

    app.mark_launch_pending(project.clone());
    ctx.tracker
        .record(project.clone(), log_path, baseline_seq, exit_slot);

    app.set_status_notice("job lanzado");
    if let Some(tab) = app.tabs.iter_mut().find(|t| &t.config.id == project) {
        tab.view.push_log_line("job lanzado".to_owned());
    } else if let Some(tab) = app.tabs.get_mut(app.active) {
        tab.view.push_log_line("job lanzado".to_owned());
    }
    Ok(())
}

/// Spawns `current_exe --profile <p> [--repo <home>] retry <job>` detached in the background
/// with the same session, null stdin, `0600` log file, and reaper pattern as `run ask`.
pub fn spawn_retry_background(
    ctx: &DispatchContext<'_>,
    project: &ProjectId,
    job: &JobId,
    ts_ms: i64,
) -> Result<(PathBuf, ExitSlot)> {
    let log_path = prepare_log_file(&ctx.paths.state_root, project, ts_ms)?;
    let program = match std::env::current_exe() {
        Ok(p) => p,
        Err(err) => {
            let _ = fs::remove_file(&log_path);
            return Err(MaestroError::new(
                ErrorCode::Unknown,
                format!("failed to resolve current executable: {err}"),
            ));
        }
    };

    let mut args = vec![
        "--profile".to_owned(),
        ctx.loaded.profile.name.as_str().to_owned(),
    ];
    if let Some(maestro_home) = ctx.paths.maestro_home.as_deref() {
        args.push("--repo".to_owned());
        args.push(maestro_home.to_string_lossy().into_owned());
    }
    args.extend(["retry".to_owned(), job.as_str().to_owned()]);

    let spec = BackgroundRunSpec {
        program,
        args,
        log_path: log_path.clone(),
    };

    let exit_slot = match ctx.spawner.spawn(&spec) {
        Ok(slot) => slot,
        Err(err) => {
            let _ = fs::remove_file(&log_path);
            return Err(err);
        }
    };

    Ok((log_path, exit_slot))
}

fn retry_job(app: &mut App, ctx: &DispatchContext<'_>, job: &JobId) -> Result<()> {
    refresh_views_and_launches(app, ctx.store, ctx.tracker);

    let row = ctx.store.job(job)?.ok_or_else(|| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "el job '{job}' no existe en el perfil '{}'",
                ctx.loaded.profile.name
            ),
        )
    })?;

    if row.status != JobStatus::Blocked {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("el job '{job}' no está bloqueado (estado: {})", row.status),
        ));
    }

    let project = &row.project;
    let (tab_has_live_ask, baseline_seq) = app
        .tabs
        .iter()
        .find(|t| &t.config.id == project)
        .map_or((false, 0), |t| (t.view.has_live_ask(), t.view.last_seq));

    if row.workflow == "ask" {
        let store_has_live_ask = ctx
            .store
            .jobs(Some(project), 50)?
            .iter()
            .any(|r| r.workflow == "ask" && r.status.is_live());
        if tab_has_live_ask || store_has_live_ask {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                format!("ya hay un pedido corriendo en {project}"),
            ));
        }
    }

    match lookup_request_ref(ctx.paths, job)? {
        RequestRefLookup::Found(_) => {}
        RequestRefLookup::Missing => {
            if row.workflow == "ask" {
                return Err(MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    REQUEST_GONE_MSG,
                ));
            }
        }
    }

    let ts_ms = now_ms();
    let (log_path, exit_slot) = spawn_retry_background(ctx, project, job, ts_ms)?;

    app.mark_launch_pending(project.clone());
    ctx.tracker
        .record(project.clone(), log_path, baseline_seq, exit_slot);

    app.set_status_notice("job reintentado");
    if let Some(tab) = app.tabs.iter_mut().find(|t| &t.config.id == project) {
        tab.view.push_log_line(format!("reintentando {job}"));
    } else if let Some(tab) = app.tabs.get_mut(app.active) {
        tab.view.push_log_line(format!("reintentando {job}"));
    }
    Ok(())
}

fn find_project_for_job(app: &App, store: &Store, job: &JobId) -> Option<ProjectId> {
    if let Ok(Some(row)) = store.job(job) {
        return Some(row.project);
    }
    app.tabs
        .iter()
        .find(|t| t.view.workflow.as_ref().and_then(|w| w.job_id.as_ref()) == Some(job))
        .or_else(|| app.active_tab())
        .map(|t| t.config.id.clone())
}

fn push_active_warn(app: &mut App, err: &MaestroError) {
    if let Some(tab) = app.tabs.get_mut(app.active) {
        tab.view
            .push_log_line(format!("WARN {}: {}", err.code, err.message));
    }
}

fn build_repo_roots(projects: &[ProjectConfig]) -> BTreeMap<ProjectId, PathBuf> {
    let home = dirs::home_dir().or_else(|| std::env::var_os("HOME").map(PathBuf::from));
    let mut repo_roots = BTreeMap::new();
    for proj in projects {
        repo_roots.insert(proj.id.clone(), expand_tilde(&proj.repo, home.as_deref()));
    }
    repo_roots
}

fn enqueue_approval_control(store: &Store, approval_id: &str, approved: bool) -> Result<()> {
    let row = store.approval(approval_id)?.ok_or_else(|| {
        MaestroError::new(
            ErrorCode::PolicyDenied,
            format!("approval '{approval_id}' not found"),
        )
    })?;
    let control = if approved {
        Control::Approve {
            approval_id: approval_id.to_owned(),
        }
    } else {
        Control::Reject {
            approval_id: approval_id.to_owned(),
        }
    };
    store.enqueue(&row.job, control, ControlOrigin::Tui)?;
    Ok(())
}

fn recover_stale_jobs_on_startup(store: &Store, now: i64, stale_after_ms: i64) -> Result<()> {
    let stale = store.stale_jobs(now, stale_after_ms)?;
    let profile = store.profile();
    for row in stale {
        let transitioned = match row.status {
            JobStatus::Queued => {
                let to_running = store.append(EventEnvelope {
                    seq: None,
                    ts_ms: now,
                    profile,
                    project: row.project.clone(),
                    job: Some(row.job.clone()),
                    step: None,
                    event: Event::JobStatusChanged {
                        from: JobStatus::Queued,
                        to: JobStatus::Running,
                    },
                });
                if to_running.is_ok() {
                    store
                        .append(EventEnvelope {
                            seq: None,
                            ts_ms: now,
                            profile,
                            project: row.project.clone(),
                            job: Some(row.job.clone()),
                            step: None,
                            event: Event::JobStatusChanged {
                                from: JobStatus::Running,
                                to: JobStatus::Blocked,
                            },
                        })
                        .is_ok()
                } else {
                    false
                }
            }
            JobStatus::Running | JobStatus::WaitingApproval | JobStatus::Verifying => store
                .append(EventEnvelope {
                    seq: None,
                    ts_ms: now,
                    profile,
                    project: row.project.clone(),
                    job: Some(row.job.clone()),
                    step: None,
                    event: Event::JobStatusChanged {
                        from: row.status,
                        to: JobStatus::Blocked,
                    },
                })
                .is_ok(),
            JobStatus::Done | JobStatus::Blocked | JobStatus::Cancelled => false,
        };

        if transitioned {
            let _ = store.append(EventEnvelope {
                seq: None,
                ts_ms: now,
                profile,
                project: row.project.clone(),
                job: Some(row.job.clone()),
                step: None,
                event: Event::Warning {
                    code: ErrorCode::Unknown,
                    message: format!(
                        "runner lost for job '{}' (stale heartbeat > {}s)",
                        row.job,
                        stale_after_ms / 1_000
                    ),
                },
            });
        }
    }
    Ok(())
}

fn expand_tilde(raw: &str, home: Option<&Path>) -> PathBuf {
    if raw == "~" {
        return home.map_or_else(|| PathBuf::from(raw), Path::to_path_buf);
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return home.map_or_else(|| PathBuf::from(raw), |h| h.join(rest));
    }
    PathBuf::from(raw)
}

fn apply_focus_project(
    session: &mut Session,
    known: &[ProjectId],
    focus_project: Option<&ProjectId>,
) -> Result<()> {
    let Some(target) = focus_project else {
        return Ok(());
    };
    if !known.contains(target) {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("project '{target}' is not configured in the active profile"),
        ));
    }
    session.active = Some(target.clone());
    Ok(())
}

fn demo_projects(profile: Profile) -> Result<Vec<ProjectConfig>> {
    let (names, repo_prefix, branch) = match profile {
        Profile::Personal => (["maestro", "blog", "api"], "~/Projects", "main"),
        Profile::Work => (
            ["service-api", "web-portal", "infra-ops"],
            "~/code",
            "develop",
        ),
    };

    let mut out = Vec::with_capacity(names.len());
    for name in names {
        let yaml = format!(
            "id: {name}\nname: {name}\nprofile: {profile}\nrepo: {repo_prefix}/{name}\ndefault_branch: {branch}\nworkflows: [ticket-to-pr]\n"
        );
        out.push(ProjectConfig::from_yaml(&yaml)?);
    }
    Ok(out)
}
