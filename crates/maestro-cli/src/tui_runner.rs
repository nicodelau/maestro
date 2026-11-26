use std::io;
use std::time::Duration;

use crossterm::event::{self, Event as TermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use maestro_core::{ErrorCode, MaestroError, Profile, ProjectConfig, ProjectId, Result};
use maestro_store::Store;
use maestro_tui::{
    demo, load_session, save_session, Action, App, Keymap, ModalState, ProjectView, Session,
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

use crate::config_loader::{self, LoadedProfile};
use crate::paths::ConfigPaths;

const EVENT_QUERY_LIMIT: usize = 500;
const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Builds the initial TUI [`App`] state from demo events or from the profile's SQLite event log.
///
/// In `--demo` mode, no external processes are spawned and no SQLite database or session file
/// is created or mutated.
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
    let known: Vec<ProjectId> = projects.iter().map(|p| p.id.clone()).collect();
    let (mut session, session_warnings) = load_session(&paths.session_json(), profile, &known)?;
    apply_focus_project(&mut session, &known, focus_project)?;

    let mut views = Vec::with_capacity(projects.len());
    for proj in projects {
        let mut view = ProjectView::default();
        drain_project_events(&store, &proj.id, &mut view)?;
        views.push((proj, view));
    }

    let mut app = App::new(profile, loaded.theme.clone(), session, views);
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
                handle_modal_key(&mut app, key);
                continue;
            }

            let was_pending = keymap.is_pending();
            let action = keymap.handle(key);

            let quit_via_prefix = was_pending
                && key.code == KeyCode::Char('q')
                && key.modifiers == KeyModifiers::NONE;
            let quit_direct = matches!(
                action,
                Action::Passthrough(KeyEvent {
                    code: KeyCode::Char('q'),
                    modifiers: KeyModifiers::NONE,
                    ..
                }) | Action::Passthrough(KeyEvent {
                    code: KeyCode::Char('c'),
                    modifiers: KeyModifiers::CONTROL,
                    ..
                })
            );

            if quit_via_prefix || quit_direct {
                break;
            }

            app.apply(action);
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

fn drain_project_events(store: &Store, project: &ProjectId, view: &mut ProjectView) -> Result<()> {
    loop {
        let after_seq = view.last_seq;
        let events = store.events_for_project(project, after_seq, EVENT_QUERY_LIMIT)?;
        let count = events.len();
        if count == 0 {
            break;
        }
        view.apply_events(project, &events);
        if count < EVENT_QUERY_LIMIT || view.last_seq <= after_seq {
            break;
        }
    }
    Ok(())
}

pub fn refresh_views_from_store(app: &mut App, store: &Store) {
    for tab in &mut app.tabs {
        let _ = drain_project_events(store, &tab.config.id, &mut tab.view);
    }
}

fn handle_modal_key(app: &mut App, key: KeyEvent) {
    let Some(mut modal) = app.modal.take() else {
        return;
    };

    match (&mut modal, key.code) {
        (_, KeyCode::Esc) => {}
        (ModalState::Picker(picker), KeyCode::Up) => {
            picker.move_up();
            app.modal = Some(modal);
        }
        (ModalState::Picker(picker), KeyCode::Down) => {
            picker.move_down();
            app.modal = Some(modal);
        }
        (ModalState::Picker(picker), KeyCode::Backspace) => {
            picker.pop_char();
            app.modal = Some(modal);
        }
        (ModalState::Picker(picker), KeyCode::Enter) => {
            if let Some(target_id) = picker.selected_item().map(|item| item.id.clone()) {
                if let Some(idx) = app.tabs.iter().position(|t| t.config.id == target_id) {
                    app.apply(Action::GoTo(idx));
                }
            }
        }
        (ModalState::Picker(picker), KeyCode::Char(c))
            if !key.modifiers.contains(KeyModifiers::CONTROL) =>
        {
            picker.push_char(c);
            app.modal = Some(modal);
        }
        (ModalState::ConfirmClose { .. }, KeyCode::Char('a')) => {
            app.close_active_tab();
        }
        (ModalState::Rename { input, .. }, KeyCode::Backspace) => {
            input.pop();
            app.modal = Some(modal);
        }
        (ModalState::Rename { input, .. }, KeyCode::Enter) => {
            let trimmed = input.trim().to_owned();
            if !trimmed.is_empty() {
                if let Some(tab) = app.tabs.get_mut(app.active) {
                    tab.config.name = trimmed;
                }
            }
        }
        (ModalState::Rename { input, .. }, KeyCode::Char(c))
            if !key.modifiers.contains(KeyModifiers::CONTROL) =>
        {
            input.push(c);
            app.modal = Some(modal);
        }
        _ => {
            app.modal = Some(modal);
        }
    }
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
