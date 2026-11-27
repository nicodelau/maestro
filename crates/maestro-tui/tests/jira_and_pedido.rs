use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use maestro_core::{Event, EventEnvelope, JobId, JobStatus, Profile, ProjectConfig, ProjectId};
use maestro_tui::{
    is_valid_ticket_key, Action, App, JiraIssue, JiraIssueSummary, Keymap, ModalState, ProjectView,
    RepoDraft, ResolvedTheme, Session, UiCommand,
};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::Terminal;

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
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
    let backend = TestBackend::new(100, 32);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    buffer_text(terminal.backend().buffer())
}

fn make_app(profile: Profile, names: &[&str]) -> App {
    let mut views = Vec::new();
    let mut ids = Vec::new();
    for name in names {
        let id = ProjectId::new(*name).unwrap();
        let yaml = format!(
            "id: {name}\nname: {name}\nprofile: {profile}\nrepo: ~/code/{name}-api\n"
        );
        let cfg = ProjectConfig::from_yaml(&yaml).unwrap();
        views.push((cfg, ProjectView::for_project(id.clone())));
        ids.push(id);
    }
    let session = Session::default_for(profile, &ids);
    let theme = ResolvedTheme::for_profile_default(profile).raw;
    App::new(profile, theme, session, views)
}

/// Criterion 53: `Ctrl-r` in PEDIDO selects repos of the job (all selected by default, Space
/// toggles, Enter closes, at least one required).
#[test]
fn criterion_53_pedido_ctrl_r_repo_selector_all_by_default_and_at_least_one() {
    let mut app = make_app(Profile::Work, &["tienda"]);
    let mut km = Keymap::default();
    let tienda = ProjectId::new("tienda").unwrap();
    app.set_project_repos(
        &tienda,
        vec![
            RepoDraft {
                name: "back".to_owned(),
                path: "~/code/tienda-api".to_owned(),
                primary: true,
                check: None,
            },
            RepoDraft {
                name: "front".to_owned(),
                path: "~/code/tienda-web".to_owned(),
                primary: false,
                check: None,
            },
        ],
    );

    // Default submission selects all repos.
    app.handle_key(&mut km, plain('i'));
    type_str(&mut app, &mut km, "agregar endpoint");
    app.handle_key(&mut km, key(KeyCode::Enter));
    assert_eq!(
        app.take_commands(),
        vec![UiCommand::SubmitRequest {
            project: tienda.clone(),
            text: "agregar endpoint".to_owned(),
            ticket: None,
            repos: vec!["back".to_owned(), "front".to_owned()],
        }]
    );

    // Open PEDIDO again, open Ctrl-r repo selector, toggle both off -> Enter refused (at least one).
    app.handle_key(&mut km, plain('i'));
    app.handle_key(&mut km, ctrl('r'));
    assert!(app.request_repo_selector.is_some());

    // Toggle `back` off, move down, toggle `front` off -> 0 selected -> Enter must not close.
    app.handle_key(&mut km, plain(' '));
    app.handle_key(&mut km, key(KeyCode::Down));
    app.handle_key(&mut km, plain(' '));
    app.handle_key(&mut km, key(KeyCode::Enter));
    assert!(app.request_repo_selector.is_some());
    assert!(app
        .request_repo_selector
        .as_ref()
        .and_then(|s| s.error.as_deref())
        .is_some());

    // Toggle `front` back on -> Enter closes selector with only `front`.
    app.handle_key(&mut km, plain(' '));
    app.handle_key(&mut km, key(KeyCode::Enter));
    assert!(app.request_repo_selector.is_none());

    type_str(&mut app, &mut km, "arreglar boton");
    app.handle_key(&mut km, key(KeyCode::Enter));
    assert_eq!(
        app.take_commands(),
        vec![UiCommand::SubmitRequest {
            project: tienda,
            text: "arreglar boton".to_owned(),
            ticket: None,
            repos: vec!["front".to_owned()],
        }]
    );
}

/// Criterion 47 (TUI PEDIDO `Ctrl-t`): ticket field validates `^[A-Z][A-Z0-9]+-[0-9]+$`.
#[test]
fn criterion_47_pedido_ctrl_t_ticket_validation_and_submit() {
    assert!(is_valid_ticket_key("PROJ-123"));
    assert!(is_valid_ticket_key("DEMO-1"));
    assert!(is_valid_ticket_key("TASK-42"));
    assert!(!is_valid_ticket_key("A-1"));
    assert!(!is_valid_ticket_key("proj-123"));
    assert!(!is_valid_ticket_key("PROJ-"));
    assert!(!is_valid_ticket_key("123-45"));
    assert!(!is_valid_ticket_key("PROJ-12-3"));

    let mut app = make_app(Profile::Work, &["tienda"]);
    let mut km = Keymap::default();
    let tienda = ProjectId::new("tienda").unwrap();

    app.handle_key(&mut km, plain('i'));
    app.handle_key(&mut km, ctrl('t'));
    assert!(app.request_ticket_focused);

    // Invalid ticket blocks confirming ticket field.
    type_str(&mut app, &mut km, "bad-key");
    app.handle_key(&mut km, key(KeyCode::Enter));
    assert!(app.request_ticket_focused);
    assert!(app.request_error.is_some());

    // Replace with valid ticket key.
    for _ in 0..7 {
        app.handle_key(&mut km, key(KeyCode::Backspace));
    }
    type_str(&mut app, &mut km, "PROJ-42");
    app.handle_key(&mut km, key(KeyCode::Enter));
    assert!(!app.request_ticket_focused);
    assert!(app.request_error.is_none());

    type_str(&mut app, &mut km, "implementar feature");
    app.handle_key(&mut km, key(KeyCode::Enter));

    assert_eq!(
        app.take_commands(),
        vec![UiCommand::SubmitRequest {
            project: tienda,
            text: "implementar feature".to_owned(),
            ticket: Some("PROJ-42".to_owned()),
            repos: vec!["back".to_owned()],
        }]
    );
}

/// Criterion 25: in `personal` profile, `Ctrl-a j` shows "Jira solo en perfil work" and makes no
/// Jira commands.
#[test]
fn criterion_25_jira_blocked_in_personal_profile() {
    let mut app = make_app(Profile::Personal, &["maestro"]);
    let mut km = Keymap::default();

    app.handle_key(&mut km, ctrl('a'));
    assert_eq!(app.handle_key(&mut km, plain('j')), Action::OpenJira);
    assert!(app.modal.is_none());
    assert!(app.take_commands().is_empty());
    assert_eq!(
        app.status_notice.as_deref(),
        Some("Jira solo en perfil work")
    );
}

/// Criteria 29, 30, 44, 47: Jira panel in `work` profile (list, fuzzy filter, refresh, preview,
/// ANSI/control sanitization, `p` existing project -> PEDIDO, `n` new project -> modal -> PEDIDO).
#[test]
fn criterion_47_jira_panel_filter_refresh_preview_sanitize_and_flows() {
    let mut app = make_app(Profile::Work, &["tienda", "pagos"]);
    let mut km = Keymap::default();

    app.handle_key(&mut km, ctrl('a'));
    assert_eq!(app.handle_key(&mut km, plain('j')), Action::OpenJira);
    assert!(matches!(app.modal, Some(ModalState::Jira(_))));
    assert_eq!(app.take_commands(), vec![UiCommand::JiraList]);

    app.set_jira_issues(Ok(vec![
        JiraIssueSummary {
            key: "PROJ-101".to_owned(),
            kind: "Story".to_owned(),
            status: "In Progress".to_owned(),
            priority: "High".to_owned(),
            summary: "\x1b[31mCheckout\x1b[0m fix\x07".to_owned(),
            updated: "2026-11-27".to_owned(),
        },
        JiraIssueSummary {
            key: "DEMO-202".to_owned(),
            kind: "Bug".to_owned(),
            status: "To Do".to_owned(),
            priority: "Medium".to_owned(),
            summary: "Login timeout".to_owned(),
            updated: "2026-11-26".to_owned(),
        },
    ]));

    // Rendered list sanitizes ANSI/control chars and shows columns.
    let list_render = render_text(&app);
    assert!(list_render.contains("PROJ-101"));
    assert!(list_render.contains("Checkout fix"));
    assert!(list_render.contains("DEMO-202"));
    assert!(!list_render.contains('\x1b'));
    assert!(!list_render.contains('\x07'));

    // `r` with empty query refreshes (emits JiraList).
    app.handle_key(&mut km, plain('r'));
    assert_eq!(app.take_commands(), vec![UiCommand::JiraList]);

    // Typing filters fuzzy on key+summary.
    type_str(&mut app, &mut km, "login");
    // Enter selects filtered item DEMO-202 and emits JiraFetch.
    app.handle_key(&mut km, key(KeyCode::Enter));
    assert_eq!(
        app.take_commands(),
        vec![UiCommand::JiraFetch {
            key: "DEMO-202".to_owned()
        }]
    );

    // Feed fetched issue with ANSI/control injection and verify sanitized preview.
    app.set_jira_issue(Ok(JiraIssue {
        key: "DEMO-202".to_owned(),
        summary: "Login \x1b]0;evil\x07timeout".to_owned(),
        description_md: "\x1b[32mLine 1\x1b[0m\nLine 2\x00".to_owned(),
        acceptance_md: Some("- Must not hang".to_owned()),
    }));
    let preview_render = render_text(&app);
    assert!(preview_render.contains("DEMO-202"));
    assert!(preview_render.contains("Login timeout"));
    assert!(preview_render.contains("Line 1"));
    assert!(preview_render.contains("Must not hang"));
    assert!(!preview_render.contains('\x1b'));
    assert!(!preview_render.contains('\x07'));
    assert!(!preview_render.contains('\x00'));

    // `p` opens existing project picker -> pick `pagos` -> opens PEDIDO prefilled with `Ticket DEMO-202`.
    app.handle_key(&mut km, plain('p'));
    type_str(&mut app, &mut km, "pag");
    app.handle_key(&mut km, key(KeyCode::Enter));

    assert!(app.modal.is_none());
    assert_eq!(app.active_tab().unwrap().config.id.as_str(), "pagos");
    assert!(app.request_focused);
    assert_eq!(app.request_ticket, "DEMO-202");
    assert_eq!(app.request_input, "Ticket DEMO-202");

    app.handle_key(&mut km, key(KeyCode::Enter));
    assert_eq!(
        app.take_commands(),
        vec![UiCommand::SubmitRequest {
            project: ProjectId::new("pagos").unwrap(),
            text: "Ticket DEMO-202".to_owned(),
            ticket: Some("DEMO-202".to_owned()),
            repos: vec!["back".to_owned()],
        }]
    );

    // `n` flow: open Jira (cached), enter preview on PROJ-101, press `n` -> CreateProject modal
    // -> runner refreshes projects & dismisses modal -> PEDIDO opens prefilled with PROJ-101.
    app.handle_key(&mut km, ctrl('a'));
    app.handle_key(&mut km, plain('j'));
    app.handle_key(&mut km, key(KeyCode::Enter));
    let _ = app.take_commands();
    app.set_jira_issue(Ok(JiraIssue {
        key: "PROJ-101".to_owned(),
        summary: "Checkout fix".to_owned(),
        description_md: "Fix checkout".to_owned(),
        acceptance_md: None,
    }));
    app.handle_key(&mut km, plain('n'));
    assert!(matches!(app.modal, Some(ModalState::CreateProject { .. })));

    let nuevo_id = ProjectId::new("checkout").unwrap();
    let nuevo_cfg = ProjectConfig::from_yaml(
        "id: checkout\nname: Checkout\nprofile: work\nrepo: ~/code/checkout-api\n",
    )
    .unwrap();
    app.refresh_projects_and_focus(vec![nuevo_cfg], &nuevo_id);
    app.dismiss_modal();

    assert_eq!(app.active_tab().unwrap().config.id.as_str(), "checkout");
    assert!(app.request_focused);
    assert_eq!(app.request_ticket, "PROJ-101");
    assert_eq!(app.request_input, "Ticket PROJ-101");
}

/// Criterion 47 (TUI projection & rendering): tab title and jobs list show ticket key from
/// `Event::JobCreated.ticket`.
#[test]
fn criterion_47_tab_title_and_jobs_list_show_ticket_from_job_created() {
    let mut app = make_app(Profile::Work, &["tienda"]);
    let tienda = ProjectId::new("tienda").unwrap();
    let j1 = JobId::new("j-1").unwrap();
    let j2 = JobId::new("j-2").unwrap();

    app.apply_events(
        &tienda,
        &[
            EventEnvelope {
                seq: Some(1),
                ts_ms: 1_000,
                profile: Profile::Work,
                project: tienda.clone(),
                job: Some(j1.clone()),
                step: None,
                event: Event::JobCreated {
                    workflow: "ask".to_owned(),
                    ticket: Some("PROJ-12".to_owned()),
                    repos: vec!["back".to_owned()],
                    cwd_repo: Some("back".to_owned()),
                },
            },
            EventEnvelope {
                seq: Some(2),
                ts_ms: 2_000,
                profile: Profile::Work,
                project: tienda.clone(),
                job: Some(j1),
                step: None,
                event: Event::JobStatusChanged {
                    from: JobStatus::Queued,
                    to: JobStatus::Running,
                },
            },
            EventEnvelope {
                seq: Some(3),
                ts_ms: 3_000,
                profile: Profile::Work,
                project: tienda.clone(),
                job: Some(j2.clone()),
                step: None,
                event: Event::JobCreated {
                    workflow: "ask".to_owned(),
                    ticket: Some("PROJ-99".to_owned()),
                    repos: vec!["front".to_owned()],
                    cwd_repo: Some("front".to_owned()),
                },
            },
            EventEnvelope {
                seq: Some(4),
                ts_ms: 4_000,
                profile: Profile::Work,
                project: tienda.clone(),
                job: Some(j2),
                step: None,
                event: Event::JobStatusChanged {
                    from: JobStatus::Queued,
                    to: JobStatus::Running,
                },
            },
        ],
    );

    let tab = app.active_tab().unwrap();
    assert_eq!(tab.view.jobs.len(), 2);
    assert_eq!(tab.view.jobs[0].ticket.as_deref(), Some("PROJ-12"));
    assert_eq!(tab.view.jobs[1].ticket.as_deref(), Some("PROJ-99"));
    assert_eq!(
        tab.view.workflow.as_ref().and_then(|w| w.ticket.as_deref()),
        Some("PROJ-99")
    );

    let rendered = render_text(&app);
    // Tab bar shows latest ticket key and workflow/jobs list shows both tickets.
    assert!(
        rendered.contains("1:tienda [PROJ-99]"),
        "expected tab title with ticket key, got:\n{rendered}"
    );
    assert!(
        rendered.contains("PROJ-12"),
        "expected jobs list to contain PROJ-12, got:\n{rendered}"
    );
    assert!(
        rendered.contains("PROJ-99"),
        "expected jobs list to contain PROJ-99, got:\n{rendered}"
    );
}

/// F2 + E12: legacy `JobCreated` JSON deserializes via `#[serde(default)]`, and ANSI control
/// sequences in `JobCreated.ticket` are stripped before rendering in tabs and workflow panel.
#[test]
fn job_created_serde_default_and_sanitized_ticket_display() {
    let legacy_json = r#"{"kind":"job_created","workflow":"ask"}"#;
    let decoded: Event = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(
        decoded,
        Event::JobCreated {
            workflow: "ask".to_owned(),
            ticket: None,
            repos: Vec::new(),
            cwd_repo: None,
        }
    );

    let mut app = make_app(Profile::Work, &["tienda"]);
    let tienda = ProjectId::new("tienda").unwrap();
    let job = JobId::new("j-ansi").unwrap();
    app.apply_events(
        &tienda,
        &[EventEnvelope {
            seq: Some(1),
            ts_ms: 1_000,
            profile: Profile::Work,
            project: tienda.clone(),
            job: Some(job),
            step: None,
            event: Event::JobCreated {
                workflow: "ask".to_owned(),
                ticket: Some("\x1b[31mPROJ-77\x1b[0m\x07".to_owned()),
                repos: vec!["back".to_owned()],
                cwd_repo: Some("back".to_owned()),
            },
        }],
    );

    let rendered = render_text(&app);
    assert!(rendered.contains("1:tienda [PROJ-77]"));
    assert!(!rendered.contains('\x1b'));
    assert!(!rendered.contains('\x07'));
}
