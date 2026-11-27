use std::collections::BTreeMap;
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use maestro_core::{
    sha256_hex, Event, EventEnvelope, JobId, JobStatus, Profile, ProjectConfig, ProjectId, StepId,
    StepStatus,
};
use maestro_tui::{
    App, ArtifactPreview, Keymap, ModalState, ProjectModalFocus, ProjectView, RepoDraft, RepoField,
    ResolvedTheme, Session, UiCommand,
};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::Terminal;

fn plain(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn shift(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::SHIFT)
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

fn render_with_size(app: &App, width: u16, height: u16) -> String {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    buffer_text(terminal.backend().buffer())
}

fn make_project(id: &str, profile: Profile) -> ProjectConfig {
    let yaml = format!(
        "id: {id}\nname: {id}\nprofile: {profile}\nrepo: ~/Projects/{id}\nworkflows: [ask]\n"
    );
    ProjectConfig::from_yaml(&yaml).unwrap()
}

fn make_env(
    seq: i64,
    project: &ProjectId,
    job: Option<&JobId>,
    step: Option<&StepId>,
    event: Event,
) -> EventEnvelope {
    EventEnvelope {
        seq: Some(seq),
        ts_ms: 1_795_680_000_000 + seq * 1_000,
        profile: Profile::Personal,
        project: project.clone(),
        job: job.cloned(),
        step: step.cloned(),
        event,
    }
}

fn single_project_app(id: &str) -> (App, ProjectId) {
    let pid = ProjectId::new(id).unwrap();
    let session = Session::default_for(Profile::Personal, std::slice::from_ref(&pid));
    let theme = ResolvedTheme::for_profile_default(Profile::Personal).raw;
    let app = App::new(
        Profile::Personal,
        theme,
        session,
        vec![(
            make_project(id, Profile::Personal),
            ProjectView::for_project(pid.clone()),
        )],
    );
    (app, pid)
}

struct MapPreview {
    files: BTreeMap<String, Vec<String>>,
}

impl ArtifactPreview for MapPreview {
    fn preview(&self, _job: &JobId, rel_path: &str, max_lines: usize) -> Option<Vec<String>> {
        self.files
            .get(rel_path)
            .map(|lines| lines.iter().take(max_lines).cloned().collect())
    }
}

#[test]
fn request_input_q_does_not_quit_and_esc_cancels() {
    let (mut app, pid) = single_project_app("maestro");
    let mut km = Keymap::default();

    assert!(!app.request_focused);

    // `i` focuses PEDIDO input.
    app.handle_key(&mut km, plain('i'));
    assert!(app.request_focused);

    // Typing `q`, `?`, `a`, `r`, `c` goes into input without quitting or opening modals.
    type_str(&mut app, &mut km, "quiero arreglar que?");
    assert!(!app.should_quit);
    assert!(app.modal.is_none());
    assert!(app.request_focused);
    assert_eq!(app.request_input, "quiero arreglar que?");

    // Ctrl-a does not arm prefix while input is focused.
    app.handle_key(&mut km, ctrl('a'));
    assert!(!km.is_pending());
    assert!(app.request_focused);

    // Backspace deletes last char.
    app.handle_key(&mut km, key(KeyCode::Backspace));
    assert_eq!(app.request_input, "quiero arreglar que");

    // Esc cancels cleanly without emitting any command.
    app.handle_key(&mut km, key(KeyCode::Esc));
    assert!(!app.request_focused);
    assert!(app.request_input.is_empty());
    assert!(app.take_commands().is_empty());
    assert!(!app.should_quit);

    // Enter focuses PEDIDO when no approval is selected.
    app.handle_key(&mut km, key(KeyCode::Enter));
    assert!(app.request_focused);
    app.handle_key(&mut km, key(KeyCode::Esc));
    assert!(!app.request_focused);

    // When an approval is selected, Enter does NOT focus PEDIDO, while `i` still does.
    let job = JobId::new("j20261126-100000-aa01").unwrap();
    let step = StepId::new("approve-plan").unwrap();
    app.apply_events(
        &pid,
        &[make_env(
            1,
            &pid,
            Some(&job),
            Some(&step),
            Event::ApprovalRequested {
                id: "j20261126-100000-aa01.approve-plan.1".to_owned(),
                summary: "aprobar plan.md".to_owned(),
            },
        )],
    );
    app.handle_key(&mut km, key(KeyCode::Enter));
    assert!(!app.request_focused);

    app.handle_key(&mut km, plain('i'));
    assert!(app.request_focused);
    app.handle_key(&mut km, key(KeyCode::Esc));
    assert!(!app.request_focused);
}

#[test]
fn help_overlay_lists_keys() {
    let (mut app, _pid) = single_project_app("maestro");
    let mut km = Keymap::default();

    // Bottom bar always displays `?:ayuda` (both 100-col and 80-col widths).
    let base_100 = render_with_size(&app, 100, 30);
    assert!(
        base_100.contains("?:ayuda"),
        "expected ?:ayuda in 100x30 footer:\n{base_100}"
    );
    let base_80 = render_with_size(&app, 80, 24);
    assert!(
        base_80.contains("?:ayuda"),
        "expected ?:ayuda in 80x24 footer:\n{base_80}"
    );

    // Pressing `?` (with NONE or SHIFT) opens Help overlay.
    app.handle_key(&mut km, shift('?'));
    assert!(matches!(app.modal, Some(ModalState::Help)));

    let help_text = render_with_size(&app, 100, 30);
    for expected in [
        "AYUDA",
        "Ctrl-a 1..9",
        "Ctrl-a n / p",
        "Ctrl-a Tab",
        "Ctrl-a w",
        "Ctrl-a c",
        "Ctrl-a ,",
        "Ctrl-a x",
        "Ctrl-a z",
        "Ctrl-a a",
        "Ctrl-a q",
        "Ctrl-b",
        "i / Enter",
        "PEDIDO",
        "↑ / ↓",
        "a / r",
        "cancelar job",
        "salir con confirmación",
        "? / Esc",
    ] {
        assert!(
            help_text.contains(expected),
            "help overlay missing '{expected}':\n{help_text}"
        );
    }

    // Pressing `?` again closes the Help overlay.
    app.handle_key(&mut km, plain('?'));
    assert!(app.modal.is_none());

    // Pressing `?` then `Esc` also closes it.
    app.handle_key(&mut km, plain('?'));
    assert!(matches!(app.modal, Some(ModalState::Help)));
    app.handle_key(&mut km, key(KeyCode::Esc));
    assert!(app.modal.is_none());
}

#[test]
fn approval_detail_shows_full_wrapped_summary() {
    let (mut app, pid) = single_project_app("maestro");
    let job = JobId::new("j20261126-101010-bb02").unwrap();
    let step = StepId::new("implement").unwrap();
    let long_summary = "comando: cargo test --workspace --all-targets -- --nocapture --test-threads=1 --exact integration::suite::very_long_command_summary_tail_marker_98765";
    assert!(long_summary.chars().count() <= 200);

    app.apply_events(
        &pid,
        &[
            make_env(
                1,
                &pid,
                Some(&job),
                None,
                Event::JobCreated {
                    workflow: "ask".to_owned(),
                    ticket: None,
                    repos: Vec::new(),
                    cwd_repo: None,
                },
            ),
            make_env(
                2,
                &pid,
                Some(&job),
                Some(&step),
                Event::ApprovalRequested {
                    id: "j20261126-101010-bb02.implement.1".to_owned(),
                    summary: long_summary.to_owned(),
                },
            ),
        ],
    );

    let rendered = render_with_size(&app, 100, 30);
    let compact: String = rendered
        .lines()
        .map(|l| l.trim_matches(|c| c == '│' || c == ' '))
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        compact.contains("comando: cargo test --workspace"),
        "missing start of approval summary:\n{rendered}"
    );
    assert!(
        compact.contains("tail_marker_98765"),
        "approval summary was truncated before end:\n{rendered}"
    );

    // Confirmation modal also shows the full summary wrapped.
    let mut km = Keymap::default();
    app.handle_key(&mut km, plain('a'));
    assert!(matches!(app.modal, Some(ModalState::ConfirmApprove { .. })));
    let modal_rendered = render_with_size(&app, 100, 30);
    assert!(
        modal_rendered.contains("comando: cargo test"),
        "confirm modal missing summary start:\n{modal_rendered}"
    );
    assert!(
        modal_rendered.contains("tail_marker_98765"),
        "confirm modal truncated summary end:\n{modal_rendered}"
    );
}

#[test]
fn step_artifact_preview_shows_plan_handoff_review() {
    let (mut app, pid) = single_project_app("maestro");
    let job = JobId::new("j20261126-102020-cc03").unwrap();
    let s_plan = StepId::new("plan").unwrap();
    let s_impl = StepId::new("implement").unwrap();
    let s_rev = StepId::new("review").unwrap();

    let mut files = BTreeMap::new();
    files.insert(
        "plan.md".to_owned(),
        vec![
            "# Plan corto".to_owned(),
            "Paso 1: agregar endpoint".to_owned(),
        ],
    );
    files.insert(
        "handoff.md".to_owned(),
        vec!["# Handoff".to_owned(), "Editado src/api.rs".to_owned()],
    );
    files.insert(
        "review.md".to_owned(),
        vec!["# Review".to_owned(), "Sin hallazgos criticos".to_owned()],
    );
    app.set_artifact_preview(Arc::new(MapPreview { files }));

    app.apply_events(
        &pid,
        &[
            make_env(
                1,
                &pid,
                Some(&job),
                None,
                Event::JobCreated {
                    workflow: "ask".to_owned(),
                    ticket: None,
                    repos: Vec::new(),
                    cwd_repo: None,
                },
            ),
            make_env(
                2,
                &pid,
                Some(&job),
                Some(&s_plan),
                Event::StepStatusChanged {
                    from: StepStatus::Queued,
                    to: StepStatus::Running,
                },
            ),
            make_env(
                3,
                &pid,
                Some(&job),
                Some(&s_plan),
                Event::ArtifactWritten {
                    rel_path: "plan.md".to_owned(),
                    sha256: sha256_hex("plan"),
                    bytes: 40,
                },
            ),
            make_env(
                4,
                &pid,
                Some(&job),
                Some(&s_plan),
                Event::StepStatusChanged {
                    from: StepStatus::Running,
                    to: StepStatus::Done,
                },
            ),
        ],
    );
    let after_plan = render_with_size(&app, 100, 30);
    assert!(
        after_plan.contains("ARTEFACTO: plan.md"),
        "expected plan.md preview:\n{after_plan}"
    );
    assert!(after_plan.contains("# Plan corto"));

    app.apply_events(
        &pid,
        &[
            make_env(
                5,
                &pid,
                Some(&job),
                Some(&s_impl),
                Event::ArtifactWritten {
                    rel_path: "handoff.md".to_owned(),
                    sha256: sha256_hex("handoff"),
                    bytes: 35,
                },
            ),
            make_env(
                6,
                &pid,
                Some(&job),
                Some(&s_impl),
                Event::StepStatusChanged {
                    from: StepStatus::Queued,
                    to: StepStatus::Running,
                },
            ),
            make_env(
                7,
                &pid,
                Some(&job),
                Some(&s_impl),
                Event::StepStatusChanged {
                    from: StepStatus::Running,
                    to: StepStatus::Done,
                },
            ),
        ],
    );
    let after_impl = render_with_size(&app, 100, 30);
    assert!(
        after_impl.contains("ARTEFACTO: handoff.md"),
        "expected handoff.md preview:\n{after_impl}"
    );
    assert!(after_impl.contains("Editado src/api.rs"));

    app.apply_events(
        &pid,
        &[
            make_env(
                8,
                &pid,
                Some(&job),
                Some(&s_rev),
                Event::ArtifactWritten {
                    rel_path: "review.md".to_owned(),
                    sha256: sha256_hex("review"),
                    bytes: 32,
                },
            ),
            make_env(
                9,
                &pid,
                Some(&job),
                None,
                Event::JobStatusChanged {
                    from: JobStatus::Queued,
                    to: JobStatus::Done,
                },
            ),
        ],
    );
    let after_rev = render_with_size(&app, 100, 30);
    assert!(
        after_rev.contains("ARTEFACTO: review.md"),
        "expected review.md preview:\n{after_rev}"
    );
    assert!(after_rev.contains("Sin hallazgos criticos"));
}

#[test]
fn create_project_modal_switches_fields_and_has_no_phase1_placeholder() {
    let (mut app, _pid) = single_project_app("maestro");
    let mut km = Keymap::default();

    app.handle_key(&mut km, ctrl('a'));
    app.handle_key(&mut km, plain('c'));
    assert!(matches!(
        &app.modal,
        Some(ModalState::CreateProject { modal }) if modal.focus == ProjectModalFocus::Id
    ));

    let rendered = render_with_size(&app, 100, 30);
    assert!(rendered.contains("NUEVO PROYECTO"));
    assert!(rendered.contains("id:"));
    assert!(rendered.contains("path:"));
    assert!(rendered.contains("check:"));
    assert!(!rendered.contains("no disponible en Fase 1"));

    type_str(&mut app, &mut km, "nuevo");
    app.handle_key(&mut km, key(KeyCode::Tab));
    assert!(matches!(
        &app.modal,
        Some(ModalState::CreateProject { modal }) if modal.focus == ProjectModalFocus::Name
    ));
    app.handle_key(&mut km, key(KeyCode::Tab));
    assert!(matches!(
        &app.modal,
        Some(ModalState::CreateProject { modal })
            if modal.focus == ProjectModalFocus::Repo { row: 0, field: RepoField::Name }
    ));
    app.handle_key(&mut km, key(KeyCode::Tab));
    assert!(matches!(
        &app.modal,
        Some(ModalState::CreateProject { modal })
            if modal.focus == ProjectModalFocus::Repo { row: 0, field: RepoField::Path }
    ));
    type_str(&mut app, &mut km, "~/Projects/nuevo");
    app.handle_key(&mut km, key(KeyCode::Down));
    assert!(matches!(
        &app.modal,
        Some(ModalState::CreateProject { modal })
            if modal.focus == ProjectModalFocus::Repo { row: 0, field: RepoField::Check }
    ));
    app.handle_key(&mut km, key(KeyCode::Esc));
    assert!(app.modal.is_none());
    assert!(app.take_commands().is_empty());
}

#[test]
fn modal_check_field_is_split_into_argv() {
    let (mut app, _pid) = single_project_app("maestro");
    let mut km = Keymap::default();

    // 1. Populated `check` field is split on whitespace into argv.
    app.handle_key(&mut km, ctrl('a'));
    app.handle_key(&mut km, plain('c'));
    type_str(&mut app, &mut km, "mi-app");
    app.handle_key(&mut km, key(KeyCode::Tab));
    app.handle_key(&mut km, key(KeyCode::Tab));
    app.handle_key(&mut km, key(KeyCode::Tab));
    type_str(&mut app, &mut km, "~/Projects/mi-app");
    app.handle_key(&mut km, key(KeyCode::Down));
    assert!(matches!(
        &app.modal,
        Some(ModalState::CreateProject { modal })
            if modal.focus == ProjectModalFocus::Repo { row: 0, field: RepoField::Check }
    ));
    type_str(&mut app, &mut km, "  cargo   test  --workspace  ");
    app.handle_key(&mut km, key(KeyCode::Enter));

    assert_eq!(
        app.take_commands(),
        vec![UiCommand::CreateProject {
            id: "mi-app".to_owned(),
            name: None,
            repos: vec![RepoDraft {
                // `*-app` auto-suggests role name `front` per spec 0004 §3.
                name: "front".to_owned(),
                path: "~/Projects/mi-app".to_owned(),
                primary: true,
                check: Some(vec![
                    "cargo".to_owned(),
                    "test".to_owned(),
                    "--workspace".to_owned(),
                ]),
            }],
        }]
    );

    // 2. Tab wraps Check -> Id and BackTab cycles backwards; whitespace-only check yields None.
    app.handle_key(&mut km, key(KeyCode::Tab));
    assert!(matches!(
        &app.modal,
        Some(ModalState::CreateProject { modal }) if modal.focus == ProjectModalFocus::Id
    ));
    app.handle_key(&mut km, key(KeyCode::BackTab));
    assert!(matches!(
        &app.modal,
        Some(ModalState::CreateProject { modal })
            if modal.focus == ProjectModalFocus::Repo { row: 0, field: RepoField::Check }
    ));

    app.handle_key(&mut km, key(KeyCode::Esc));
    app.handle_key(&mut km, ctrl('a'));
    app.handle_key(&mut km, plain('c'));
    type_str(&mut app, &mut km, "sin-check");
    app.handle_key(&mut km, key(KeyCode::Tab));
    app.handle_key(&mut km, key(KeyCode::Tab));
    app.handle_key(&mut km, key(KeyCode::Tab));
    type_str(&mut app, &mut km, "~/Projects/sin-check");
    app.handle_key(&mut km, key(KeyCode::Down));
    type_str(&mut app, &mut km, "   ");
    app.handle_key(&mut km, key(KeyCode::Enter));

    assert_eq!(
        app.take_commands(),
        vec![UiCommand::CreateProject {
            id: "sin-check".to_owned(),
            name: None,
            repos: vec![RepoDraft {
                name: "sin-check".to_owned(),
                path: "~/Projects/sin-check".to_owned(),
                primary: true,
                check: None,
            }],
        }]
    );
}
