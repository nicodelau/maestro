use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use maestro_core::{Event, EventEnvelope, JobId, JobStatus, Profile, ProjectConfig, ProjectId};
use maestro_tui::pathcomplete::{DirEntryInfo, DirLister};
use maestro_tui::{
    Action, App, Keymap, ModalState, ProjectModalFocus, ProjectView, RepoDraft, RepoField,
    ResolvedTheme, Session, UiCommand,
};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::Terminal;

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn alt(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT)
}

fn plain(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn type_str(app: &mut App, km: &mut Keymap, s: &str) {
    for c in s.chars() {
        app.handle_key(km, plain(c));
    }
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

fn render_text(app: &App) -> String {
    let backend = TestBackend::new(100, 34);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    buffer_text(terminal.backend().buffer())
}

struct MockDirFs {
    dirs: BTreeMap<PathBuf, Vec<DirEntryInfo>>,
}

impl DirLister for MockDirFs {
    fn list(&self, dir: &Path) -> io::Result<Vec<DirEntryInfo>> {
        self.dirs
            .get(dir)
            .cloned()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "not found"))
    }
}

fn make_work_app() -> App {
    let id = ProjectId::new("tienda").unwrap();
    let cfg = ProjectConfig::from_yaml(
        "id: tienda\nname: Tienda\nprofile: work\nrepo: ~/code/tienda-api\n",
    )
    .unwrap();
    let session = Session::default_for(Profile::Work, std::slice::from_ref(&id));
    let theme = ResolvedTheme::for_profile_default(Profile::Work).raw;
    let mut app = App::new(
        Profile::Work,
        theme,
        session,
        vec![(cfg, ProjectView::for_project(id.clone()))],
    );
    app.set_home_dir(Some(PathBuf::from("/home/user")));
    app.set_allowlist_repos(vec!["~/code/*".to_owned()]);
    let mut dirs = BTreeMap::new();
    dirs.insert(
        PathBuf::from("/home/user"),
        vec![DirEntryInfo::dir("Documents", false)],
    );
    dirs.insert(
        PathBuf::from("/home/user/Documents"),
        vec![DirEntryInfo::dir("Github", false)],
    );
    dirs.insert(
        PathBuf::from("~/code"),
        vec![
            DirEntryInfo::dir("tienda-api", true),
            DirEntryInfo::dir("tienda-web", true),
            DirEntryInfo::dir("tienda-docs", false),
        ],
    );
    app.set_dir_lister(Arc::new(MockDirFs { dirs }));
    app
}

/// Criterion 15 + 22: `Ctrl-a c` creates multi-repo project with Ctrl-n, Ctrl-d (confirm if
/// non-empty), Ctrl-p/Alt-p primary, Tab/Shift-Tab path completion, auto-suggestions that never
/// overwrite typed input, and NO mode/context toggle.
#[test]
fn criterion_15_create_project_modal_multirepo_keys_and_suggestions() {
    let mut app = make_work_app();
    let mut km = Keymap::default();

    app.handle_key(&mut km, ctrl('a'));
    assert_eq!(app.handle_key(&mut km, plain('c')), Action::CreateProject);
    assert!(matches!(app.modal, Some(ModalState::CreateProject { .. })));

    // Move to row 0 path without touching `id` or row 0 `name`: Down (Name), Down (Row 0 Name), Down (Row 0 Path).
    app.handle_key(&mut km, key(KeyCode::Down));
    app.handle_key(&mut km, key(KeyCode::Down));
    app.handle_key(&mut km, key(KeyCode::Down));

    // Type partial path and Tab-complete: `~/code/tienda-a` -> `~/code/tienda-api/`.
    type_str(&mut app, &mut km, "~/code/tienda-a");
    app.handle_key(&mut km, key(KeyCode::Tab));

    // Auto-suggestions filled empty untouched `id` ("tienda") and row 0 `name` ("back").
    if let Some(ModalState::CreateProject { modal }) = &app.modal {
        assert_eq!(modal.id, "tienda");
        assert_eq!(modal.repos[0].name, "back");
        assert_eq!(modal.repos[0].path, "~/code/tienda-api/");
        assert!(modal.repos[0].primary);
    } else {
        panic!("expected CreateProject modal");
    }

    // Add check command on row 0 (Down -> Check).
    app.handle_key(&mut km, key(KeyCode::Down));
    type_str(&mut app, &mut km, "cargo test");

    // Ctrl-n adds row 1 (focused on row 1 path).
    app.handle_key(&mut km, ctrl('n'));
    type_str(&mut app, &mut km, "~/code/tienda-w");
    app.handle_key(&mut km, key(KeyCode::Tab));

    // Ctrl-p marks row 1 as primary, Alt-p can also mark primary.
    app.handle_key(&mut km, ctrl('p'));
    if let Some(ModalState::CreateProject { modal }) = &app.modal {
        assert_eq!(modal.repos.len(), 2);
        assert_eq!(modal.repos[1].name, "front");
        assert!(!modal.repos[0].primary);
        assert!(modal.repos[1].primary);
    } else {
        panic!("expected CreateProject modal");
    }

    // Ctrl-e (obsolete mode toggle from §11.1) must be a no-op and not alter anything.
    app.handle_key(&mut km, ctrl('e'));

    // Move back to row 0 and mark row 0 primary with Alt-p.
    app.handle_key(&mut km, key(KeyCode::Up)); // row 1 Name
    app.handle_key(&mut km, key(KeyCode::Up)); // row 0 Check
    app.handle_key(&mut km, alt('p'));
    if let Some(ModalState::CreateProject { modal }) = &app.modal {
        assert!(modal.repos[0].primary);
        assert!(!modal.repos[1].primary);
    }

    // Add a 3rd row, leave it empty -> Ctrl-d removes immediately without confirmation.
    app.handle_key(&mut km, ctrl('n'));
    if let Some(ModalState::CreateProject { modal }) = &app.modal {
        assert_eq!(modal.repos.len(), 3);
    }
    app.handle_key(&mut km, ctrl('d'));
    if let Some(ModalState::CreateProject { modal }) = &app.modal {
        assert_eq!(modal.repos.len(), 2);
        assert_eq!(modal.confirm_remove_row, None);
    }

    // Add a 3rd row with data -> Ctrl-d asks for confirmation; 'n' cancels, then Ctrl-d + 'y' removes.
    app.handle_key(&mut km, ctrl('n'));
    type_str(&mut app, &mut km, "~/code/tienda-docs");
    app.handle_key(&mut km, ctrl('d'));
    if let Some(ModalState::CreateProject { modal }) = &app.modal {
        assert_eq!(modal.repos.len(), 3);
        assert_eq!(modal.confirm_remove_row, Some(2));
    }
    app.handle_key(&mut km, plain('n'));
    if let Some(ModalState::CreateProject { modal }) = &app.modal {
        assert_eq!(modal.repos.len(), 3);
        assert_eq!(modal.confirm_remove_row, None);
    }
    app.handle_key(&mut km, ctrl('d'));
    app.handle_key(&mut km, plain('y'));
    if let Some(ModalState::CreateProject { modal }) = &app.modal {
        assert_eq!(modal.repos.len(), 2);
    }

    // Enter emits UiCommand::CreateProject with both repos.
    app.handle_key(&mut km, key(KeyCode::Enter));
    let cmds = app.take_commands();
    assert_eq!(
        cmds,
        vec![UiCommand::CreateProject {
            id: "tienda".to_owned(),
            name: None,
            repos: vec![
                RepoDraft {
                    name: "back".to_owned(),
                    path: "~/code/tienda-api/".to_owned(),
                    primary: true,
                    check: Some(vec!["cargo".to_owned(), "test".to_owned()]),
                },
                RepoDraft {
                    name: "front".to_owned(),
                    path: "~/code/tienda-web/".to_owned(),
                    primary: false,
                    check: None,
                },
            ],
        }]
    );
}

/// Criterion 22 in modal: suggestions never overwrite user-typed id or repo name.
#[test]
fn criterion_22_modal_suggestions_never_overwrite_typed_input() {
    let mut app = make_work_app();
    let mut km = Keymap::default();

    app.apply(Action::CreateProject);
    type_str(&mut app, &mut km, "mi-custom");
    // Tab moves to Name, Tab moves to Row 0 Name.
    app.handle_key(&mut km, key(KeyCode::Tab));
    app.handle_key(&mut km, key(KeyCode::Tab));
    type_str(&mut app, &mut km, "custom-srv");
    // Tab moves to Row 0 Path.
    app.handle_key(&mut km, key(KeyCode::Tab));
    type_str(&mut app, &mut km, "~/code/tienda-a");
    app.handle_key(&mut km, key(KeyCode::Tab));

    if let Some(ModalState::CreateProject { modal }) = &app.modal {
        assert_eq!(modal.id, "mi-custom");
        assert_eq!(modal.repos[0].name, "custom-srv");
        assert_eq!(modal.repos[0].path, "~/code/tienda-api/");
    } else {
        panic!("expected CreateProject modal");
    }
}

/// Criterion 15: `Ctrl-a r` opens EditProjectRepos for focused project, emits UpdateProjectRepos,
/// and supports per-row runner-reported errors.
#[test]
fn criterion_15_ctrl_a_r_edits_repos_and_shows_per_row_errors() {
    let mut app = make_work_app();
    let mut km = Keymap::default();
    let tienda_id = ProjectId::new("tienda").unwrap();
    app.set_project_repos(
        &tienda_id,
        vec![
            RepoDraft {
                name: "back".to_owned(),
                path: "~/code/tienda-api".to_owned(),
                primary: true,
                check: Some(vec!["cargo".to_owned(), "test".to_owned()]),
            },
            RepoDraft {
                name: "front".to_owned(),
                path: "~/code/tienda-web".to_owned(),
                primary: false,
                check: None,
            },
        ],
    );

    app.handle_key(&mut km, ctrl('a'));
    assert_eq!(
        app.handle_key(&mut km, plain('r')),
        Action::EditProjectRepos
    );
    assert!(matches!(
        app.modal,
        Some(ModalState::EditProjectRepos { .. })
    ));

    // Verify per-row error API renders on the row and keeps modal open.
    app.set_project_modal_repo_error("front", "fuera de allowlist.repos");
    let rendered = render_text(&app);
    assert!(rendered.contains("EDITAR REPOS"));
    assert!(rendered.contains("fuera de allowlist.repos"));
    assert!(!rendered.contains("context"));

    // Shift-Tab in path cycles backwards when multiple candidates exist.
    if let Some(ModalState::EditProjectRepos { modal }) = &mut app.modal {
        modal.focus = ProjectModalFocus::Repo {
            row: 0,
            field: RepoField::Path,
        };
        modal.repos[0].path = "~/code/tienda-".to_owned();
    }
    app.handle_key(&mut km, key(KeyCode::Tab));
    app.handle_key(&mut km, key(KeyCode::Tab));
    app.handle_key(&mut km, key(KeyCode::BackTab));
    if let Some(ModalState::EditProjectRepos { modal }) = &app.modal {
        assert_eq!(modal.repos[0].path, "~/code/tienda-api/");
    }

    // Enter emits UpdateProjectRepos.
    app.handle_key(&mut km, key(KeyCode::Enter));
    let cmds = app.take_commands();
    assert_eq!(
        cmds,
        vec![UiCommand::UpdateProjectRepos {
            project: tienda_id,
            repos: vec![
                RepoDraft {
                    name: "back".to_owned(),
                    path: "~/code/tienda-api/".to_owned(),
                    primary: true,
                    check: Some(vec!["cargo".to_owned(), "test".to_owned()]),
                },
                RepoDraft {
                    name: "front".to_owned(),
                    path: "~/code/tienda-web".to_owned(),
                    primary: false,
                    check: None,
                },
            ],
        }]
    );
}

/// F2: `app.rs` must NOT block a second `ask` submit on the same project.
#[test]
fn f2_removes_single_live_ask_check_from_app() {
    let mut app = make_work_app();
    let mut km = Keymap::default();
    let tienda_id = ProjectId::new("tienda").unwrap();
    let j1 = JobId::new("j-live-1").unwrap();

    app.apply_events(
        &tienda_id,
        &[
            EventEnvelope {
                seq: Some(1),
                ts_ms: 1_000,
                profile: Profile::Work,
                project: tienda_id.clone(),
                job: Some(j1.clone()),
                step: None,
                event: Event::JobCreated {
                    workflow: "ask".to_owned(),
                    ticket: Some("PROJ-10".to_owned()),
                    repos: vec!["back".to_owned()],
                    cwd_repo: Some("back".to_owned()),
                },
            },
            EventEnvelope {
                seq: Some(2),
                ts_ms: 2_000,
                profile: Profile::Work,
                project: tienda_id.clone(),
                job: Some(j1),
                step: None,
                event: Event::JobStatusChanged {
                    from: JobStatus::Queued,
                    to: JobStatus::Running,
                },
            },
        ],
    );

    // Even with a live `ask` job, pressing `i`, typing a request, and Enter emits SubmitRequest.
    app.handle_key(&mut km, plain('i'));
    type_str(&mut app, &mut km, "otro pedido en front");
    app.handle_key(&mut km, key(KeyCode::Enter));

    let cmds = app.take_commands();
    assert_eq!(cmds.len(), 1);
    assert!(matches!(cmds[0], UiCommand::SubmitRequest { .. }));
    assert!(
        !app.status_notice
            .as_deref()
            .is_some_and(|m| m.contains("ya hay un pedido")),
        "unexpected single-ask block notice: {:?}",
        app.status_notice
    );
}

/// F10: `Debug` of `UiCommand::SubmitRequest` hides `text` while showing `ticket` and `repos`.
#[test]
fn f10_ui_command_debug_hides_request_text_and_shows_ticket_and_repos() {
    let secret = "MI_PEDIDO_SUPER_SECRETO_42";
    let cmd = UiCommand::SubmitRequest {
        project: ProjectId::new("tienda").unwrap(),
        text: secret.to_owned(),
        ticket: Some("PROJ-99".to_owned()),
        repos: vec!["back".to_owned(), "front".to_owned()],
    };
    let dbg = format!("{cmd:?}");
    assert!(!dbg.contains(secret));
    assert!(dbg.contains("<request sha256:"));
    assert!(dbg.contains("PROJ-99"));
    assert!(dbg.contains("back"));
    assert!(dbg.contains("front"));
}

/// Help modal (`?`) documents all new keys and omits obsolete `Ctrl-e` / `context`.
#[test]
fn help_modal_documents_all_new_keys_without_obsolete_context() {
    let mut app = make_work_app();
    let mut km = Keymap::default();

    app.handle_key(&mut km, plain('?'));
    assert!(matches!(app.modal, Some(ModalState::Help)));
    let rendered = render_text(&app);
    for needle in [
        "Ctrl-a r", "Ctrl-a j", "Ctrl-n", "Ctrl-d", "Ctrl-p", "Ctrl-t", "Ctrl-r",
    ] {
        assert!(
            rendered.contains(needle),
            "expected help modal to contain '{needle}', got:\n{rendered}"
        );
    }
    assert!(!rendered.contains("Ctrl-e"));
    assert!(!rendered.contains("context"));
}
