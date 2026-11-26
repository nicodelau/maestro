use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crossterm::event::{self, Event as TermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use maestro_core::{
    now_ms, Control, ControlOrigin, ControlQueue, ErrorCode, Event, EventEnvelope, EventSink,
    JobStatus, MaestroError, Profile, ProjectConfig, ProjectId, Result,
};
use maestro_store::Store;
use maestro_tui::{
    demo, load_session, save_session, Action, App, Keymap, ProjectView, RepoArtifactPreview,
    Session, UiCommand,
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

use crate::config_loader::{self, LoadedProfile};
use crate::paths::ConfigPaths;

const EVENT_QUERY_LIMIT: usize = 500;
const POLL_INTERVAL: Duration = Duration::from_millis(100);
const STALE_AFTER_MS: i64 = 30_000;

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

    let home = dirs::home_dir().or_else(|| std::env::var_os("HOME").map(PathBuf::from));
    let mut repo_roots = BTreeMap::new();
    let mut views = Vec::with_capacity(projects.len());
    for proj in projects {
        repo_roots.insert(proj.id.clone(), expand_tilde(&proj.repo, home.as_deref()));
        let view = ProjectView::for_project(proj.id.clone());
        views.push((proj, view));
    }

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
            refresh_views_from_store(&mut app, db);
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

            if app.modal.is_some() {
                app.handle_modal_key(key);
                if let Some(ref db) = store {
                    let _ = dispatch_ui_commands(&mut app, db);
                }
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
            if let Some(ref db) = store {
                let _ = dispatch_ui_commands(&mut app, db);
            }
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

struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let mut stdout = io::stdout();
        let _ = execute!(stdout, LeaveAlternateScreen);
    }
}

/// Incrementally tails new events from `store` for every project tab using `App::apply_events`
/// without re-folding past events (§7.7).
pub fn refresh_views_from_store(app: &mut App, store: &Store) {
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
            app.apply_events(&project, &events);
            if count < EVENT_QUERY_LIMIT || app.tabs[idx].view.last_seq <= after_seq {
                break;
            }
        }
    }
}

/// Drains pending [`UiCommand`] items from `app` and enqueues them into `store`'s `job_controls`
/// with `ControlOrigin::Tui` (§7.7). Never appends job events or sends OS signals.
pub fn dispatch_ui_commands(app: &mut App, store: &Store) -> Vec<MaestroError> {
    let commands = app.take_commands();
    let mut errors = Vec::new();
    for cmd in commands {
        let res = match cmd {
            UiCommand::Approve { approval_id } => {
                enqueue_approval_control(store, &approval_id, true)
            }
            UiCommand::Reject { approval_id } => {
                enqueue_approval_control(store, &approval_id, false)
            }
            UiCommand::CancelJob { job } => store
                .enqueue(&job, Control::Cancel, ControlOrigin::Tui)
                .map(|_| ()),
        };
        if let Err(err) = res {
            if let Some(tab) = app.tabs.get_mut(app.active) {
                tab.view
                    .push_log_line(format!("WARN {}: {}", err.code, err.message));
            }
            errors.push(err);
        }
    }
    errors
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
        let id = ProjectId::new(name)?;
        out.push(ProjectConfig {
            id,
            name: name.to_owned(),
            profile,
            repo: format!("{repo_prefix}/{name}"),
            default_branch: branch.to_owned(),
            workflows: vec!["ticket-to-pr".to_owned()],
            router: None,
            mcp: Vec::new(),
            budget: None,
            layout: "default".to_owned(),
            memory: None,
            notify: None,
        });
    }
    Ok(out)
}
