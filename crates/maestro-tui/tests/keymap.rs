use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use maestro_core::{
    Event, EventEnvelope, JobId, JobStatus, Profile, ProjectConfig, ProjectId, Theme,
};
use maestro_tui::{Action, App, Keymap, ModalState, ProjectView, Session};
use ratatui::backend::TestBackend;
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

fn sample_app(running_first: bool) -> App {
    let ids = ["alpha", "beta", "gamma"]
        .into_iter()
        .map(|s| ProjectId::new(s).unwrap())
        .collect::<Vec<_>>();

    let mut views = Vec::new();
    for (idx, id) in ids.iter().enumerate() {
        let cfg = ProjectConfig {
            id: id.clone(),
            name: id.to_string(),
            profile: Profile::Personal,
            repo: format!("~/Projects/{id}"),
            default_branch: "main".to_owned(),
            workflows: vec!["ticket-to-pr".to_owned()],
            router: None,
            mcp: vec![],
            budget: None,
            layout: "default".to_owned(),
            memory: None,
            notify: None,
        };
        let events = if idx == 0 && running_first {
            vec![
                EventEnvelope {
                    seq: Some(1),
                    ts_ms: 1000,
                    profile: Profile::Personal,
                    project: id.clone(),
                    job: Some(JobId::new("j1").unwrap()),
                    step: None,
                    event: Event::JobCreated {
                        workflow: "ticket-to-pr".to_owned(),
                    },
                },
                EventEnvelope {
                    seq: Some(2),
                    ts_ms: 2000,
                    profile: Profile::Personal,
                    project: id.clone(),
                    job: Some(JobId::new("j1").unwrap()),
                    step: None,
                    event: Event::JobStatusChanged {
                        from: JobStatus::Queued,
                        to: JobStatus::Running,
                    },
                },
            ]
        } else {
            Vec::new()
        };
        let view = ProjectView::fold(id, &events);
        views.push((cfg, view));
    }

    let session = Session::default_for(Profile::Personal, &ids);
    let theme = maestro_tui::ResolvedTheme::for_profile_default(Profile::Personal).raw;
    App::new(Profile::Personal, theme, session, views)
}

#[test]
fn prefix_then_digit_goes_to_tab() {
    let mut km = Keymap::default();
    assert_eq!(km.handle(ctrl('a')), Action::None);
    assert!(km.is_pending());
    assert_eq!(km.handle(plain('2')), Action::GoTo(1));
    assert!(!km.is_pending());

    let mut app = sample_app(false);
    app.apply(Action::GoTo(1));
    assert_eq!(app.active, 1);

    assert_eq!(km.handle(ctrl('a')), Action::None);
    assert_eq!(km.handle(plain('9')), Action::GoTo(8));
}

#[test]
fn digit_without_prefix_is_passthrough() {
    let mut km = Keymap::default();
    let k = plain('3');
    assert_eq!(km.handle(k), Action::Passthrough(k));
    assert!(!km.is_pending());
}

#[test]
fn prefix_n_p_cycle_with_wrap() {
    let mut km = Keymap::default();
    let mut app = sample_app(false);
    assert_eq!(app.active, 0);

    assert_eq!(km.handle(ctrl('a')), Action::None);
    let a = km.handle(plain('p'));
    assert_eq!(a, Action::Prev);
    app.apply(a);
    assert_eq!(app.active, 2);

    assert_eq!(km.handle(ctrl('a')), Action::None);
    let a = km.handle(plain('n'));
    assert_eq!(a, Action::Next);
    app.apply(a);
    assert_eq!(app.active, 0);
}

#[test]
fn prefix_tab_returns_to_last() {
    let mut km = Keymap::default();
    let mut app = sample_app(false);
    app.apply(Action::GoTo(2));
    assert_eq!(app.active, 2);

    assert_eq!(km.handle(ctrl('a')), Action::None);
    let a = km.handle(key(KeyCode::Tab));
    assert_eq!(a, Action::Last);
    app.apply(a);
    assert_eq!(app.active, 0);

    app.apply(Action::Last);
    assert_eq!(app.active, 2);
}

#[test]
fn prefix_w_c_comma_open_picker_create_rename() {
    let mut km = Keymap::default();
    let mut app = sample_app(false);

    assert_eq!(km.handle(ctrl('a')), Action::None);
    let w = km.handle(plain('w'));
    assert_eq!(w, Action::OpenPicker);
    app.apply(w);
    assert!(matches!(app.modal, Some(ModalState::Picker(_))));

    assert_eq!(km.handle(ctrl('a')), Action::None);
    let c = km.handle(plain('c'));
    assert_eq!(c, Action::CreateProject);
    app.apply(c);
    assert!(matches!(app.modal, Some(ModalState::CreateProject { .. })));

    assert_eq!(km.handle(ctrl('a')), Action::None);
    let r = km.handle(plain(','));
    assert_eq!(r, Action::Rename);
    app.apply(r);
    assert!(matches!(app.modal, Some(ModalState::Rename { .. })));
}

#[test]
fn prefix_x_confirms_when_jobs_alive_and_closes_when_idle() {
    let mut km = Keymap::default();

    let mut busy_app = sample_app(true);
    assert_eq!(km.handle(ctrl('a')), Action::None);
    let x = km.handle(plain('x'));
    assert_eq!(x, Action::Close);
    busy_app.apply(x);
    assert!(matches!(
        busy_app.modal,
        Some(ModalState::ConfirmClose { .. })
    ));
    assert_eq!(busy_app.tabs.len(), 3);

    let mut idle_app = sample_app(false);
    idle_app.apply(Action::Close);
    assert!(idle_app.modal.is_none());
    assert_eq!(idle_app.tabs.len(), 2);
}

#[test]
fn prefix_z_toggles_zoom() {
    let mut km = Keymap::default();
    let mut app = sample_app(false);
    assert!(!app.zoom);

    assert_eq!(km.handle(ctrl('a')), Action::None);
    let z = km.handle(plain('z'));
    assert_eq!(z, Action::ToggleZoom);
    app.apply(z);
    assert!(app.zoom);

    app.apply(Action::ToggleZoom);
    assert!(!app.zoom);
}

#[test]
fn prefix_a_sends_literal_ctrl_a() {
    let mut km = Keymap::default();
    assert_eq!(km.handle(ctrl('a')), Action::None);
    assert_eq!(km.handle(plain('a')), Action::SendLiteralCtrlA);

    assert_eq!(km.handle(ctrl('a')), Action::None);
    assert_eq!(km.handle(ctrl('a')), Action::SendLiteralCtrlA);
}

#[test]
fn unknown_key_or_esc_after_prefix_cancels_prefix() {
    let mut km = Keymap::default();
    assert_eq!(km.handle(ctrl('a')), Action::None);
    assert!(km.is_pending());
    assert_eq!(km.handle(key(KeyCode::Esc)), Action::None);
    assert!(!km.is_pending());

    assert_eq!(km.handle(ctrl('a')), Action::None);
    assert_eq!(km.handle(plain('k')), Action::None);
    assert!(!km.is_pending());

    let passthrough = plain('k');
    assert_eq!(km.handle(passthrough), Action::Passthrough(passthrough));
}

#[test]
fn plain_q_asks_for_confirmation() {
    let mut km = Keymap::default();
    let mut app = sample_app(false);

    let action = km.handle(plain('q'));
    assert_eq!(action, Action::ConfirmQuit);
    assert!(!km.is_pending());

    app.apply(action);
    assert!(matches!(app.modal, Some(ModalState::ConfirmQuit)));
    assert!(!app.should_quit);

    let backend = TestBackend::new(100, 30);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let buf = terminal.backend().buffer();
    let mut rendered = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            rendered.push_str(buf[(x, y)].symbol());
        }
        rendered.push('\n');
    }
    assert!(
        rendered.contains("¿Salir de maestro? [s/N]"),
        "expected quit confirm dialog text, got:\n{rendered}"
    );

    app.handle_modal_key(plain('n'));
    assert!(app.modal.is_none());
    assert!(!app.should_quit);

    app.apply(Action::ConfirmQuit);
    app.handle_modal_key(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    assert!(!app.should_quit);

    app.apply(Action::ConfirmQuit);
    app.handle_modal_key(plain('x'));
    assert!(app.modal.is_none());
    assert!(!app.should_quit);

    app.apply(Action::ConfirmQuit);
    app.handle_modal_key(plain('s'));
    assert!(app.modal.is_none());
    assert!(app.should_quit);

    let mut app_y = sample_app(false);
    app_y.apply(Action::ConfirmQuit);
    app_y.handle_modal_key(plain('y'));
    assert!(app_y.modal.is_none());
    assert!(app_y.should_quit);
}

#[test]
fn prefix_q_quits() {
    let mut km = Keymap::default();
    let mut app = sample_app(false);

    assert_eq!(km.handle(ctrl('a')), Action::None);
    assert!(km.is_pending());

    let action = km.handle(plain('q'));
    assert_eq!(action, Action::Quit);
    assert!(!km.is_pending());

    app.apply(action);
    assert!(app.should_quit);
    assert!(app.modal.is_none());
}

#[test]
fn ctrl_b_is_never_consumed() {
    let mut km = Keymap::default();
    let b = ctrl('b');
    assert_eq!(km.handle(b), Action::Passthrough(b));
    assert!(!km.is_pending());

    let _ = Theme {
        accent: "#2EC4B6".to_owned(),
        frame: "rounded".to_owned(),
        muted: "#7A7A7A".to_owned(),
        ok: "#5FD787".to_owned(),
        warn: "#F5A623".to_owned(),
        err: "#FF5F5F".to_owned(),
        icons: Default::default(),
    };
}
