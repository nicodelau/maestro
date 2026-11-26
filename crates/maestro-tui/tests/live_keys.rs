use std::fs;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use maestro_core::{
    Event, EventEnvelope, JobId, JobStatus, Profile, ProjectConfig, ProjectId, StepId, StepStatus,
};
use maestro_tui::{
    sanitize_preview_lines, Action, App, ArtifactPreview, Keymap, ModalState, ProjectView,
    RepoArtifactPreview, ResolvedTheme, Session, UiCommand,
};
use tempfile::tempdir;

fn make_project(id: &str, profile: Profile) -> ProjectConfig {
    ProjectConfig {
        id: ProjectId::new(id).unwrap(),
        name: id.to_owned(),
        profile,
        repo: format!("~/Projects/{id}"),
        default_branch: "main".to_owned(),
        workflows: vec!["hello-e2e".to_owned()],
        router: None,
        mcp: vec![],
        budget: None,
        layout: "default".to_owned(),
        memory: None,
        notify: None,
    }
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

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn app_with_two_approvals() -> (App, ProjectId, JobId) {
    let p = ProjectId::new("maestro").unwrap();
    let job = JobId::new("j20261126-081500-3fa9").unwrap();
    let s1 = StepId::new("approve-1").unwrap();
    let s2 = StepId::new("approve-2").unwrap();

    let session = Session::default_for(Profile::Personal, std::slice::from_ref(&p));
    let theme = ResolvedTheme::for_profile_default(Profile::Personal).raw;
    let mut app = App::new(
        Profile::Personal,
        theme,
        session,
        vec![(
            make_project("maestro", Profile::Personal),
            ProjectView::for_project(p.clone()),
        )],
    );

    app.apply_events(
        &p,
        &[
            make_env(
                1,
                &p,
                Some(&job),
                None,
                Event::JobCreated {
                    workflow: "hello-e2e".to_owned(),
                },
            ),
            make_env(
                2,
                &p,
                Some(&job),
                None,
                Event::JobStatusChanged {
                    from: JobStatus::Queued,
                    to: JobStatus::Running,
                },
            ),
            make_env(
                3,
                &p,
                Some(&job),
                Some(&s1),
                Event::StepStatusChanged {
                    from: StepStatus::Queued,
                    to: StepStatus::WaitingApproval,
                },
            ),
            make_env(
                4,
                &p,
                Some(&job),
                Some(&s1),
                Event::ApprovalRequested {
                    id: "j20261126-081500-3fa9.approve-1.1".to_owned(),
                    summary: "primera aprobacion".to_owned(),
                },
            ),
            make_env(
                5,
                &p,
                Some(&job),
                Some(&s2),
                Event::ApprovalRequested {
                    id: "j20261126-081500-3fa9.approve-2.1".to_owned(),
                    summary: "segunda aprobacion".to_owned(),
                },
            ),
        ],
    );

    (app, p, job)
}

#[test]
fn a_on_focused_approval_confirms_then_emits_approve() {
    let (mut app, _p, _job) = app_with_two_approvals();
    let mut km = Keymap::default();

    // Move focus to second approval with Down, then press 'a', then 'n' (cancels), then 'a' + 'y'.
    app.handle_key(&mut km, key(KeyCode::Down));
    assert_eq!(
        app.focused_approval().map(|a| a.id.as_str()),
        Some("j20261126-081500-3fa9.approve-2.1")
    );

    app.handle_key(&mut km, key(KeyCode::Char('a')));
    assert!(matches!(app.modal, Some(ModalState::ConfirmApprove { .. })));
    assert!(app.take_commands().is_empty());

    app.handle_key(&mut km, key(KeyCode::Char('n')));
    assert!(app.modal.is_none());
    assert!(app.take_commands().is_empty());

    app.handle_key(&mut km, key(KeyCode::Char('a')));
    app.handle_key(&mut km, key(KeyCode::Char('y')));
    assert!(app.modal.is_none());
    assert_eq!(
        app.take_commands(),
        vec![UiCommand::Approve {
            approval_id: "j20261126-081500-3fa9.approve-2.1".to_owned(),
        }]
    );
}

#[test]
fn r_confirms_then_emits_reject() {
    let (mut app, _p, _job) = app_with_two_approvals();
    let mut km = Keymap::default();

    app.handle_key(&mut km, key(KeyCode::Char('r')));
    assert!(matches!(app.modal, Some(ModalState::ConfirmReject { .. })));
    assert!(app.take_commands().is_empty());

    app.handle_key(&mut km, key(KeyCode::Char('y')));
    assert!(app.modal.is_none());
    assert_eq!(
        app.take_commands(),
        vec![UiCommand::Reject {
            approval_id: "j20261126-081500-3fa9.approve-1.1".to_owned(),
        }]
    );
}

#[test]
fn c_on_running_job_confirms_then_emits_cancel() {
    let (mut app, _p, job) = app_with_two_approvals();
    let mut km = Keymap::default();

    app.handle_key(&mut km, key(KeyCode::Char('c')));
    assert!(matches!(
        app.modal,
        Some(ModalState::ConfirmCancelJob { .. })
    ));
    assert!(app.take_commands().is_empty());

    app.handle_key(&mut km, key(KeyCode::Char('y')));
    assert!(app.modal.is_none());
    assert_eq!(app.take_commands(), vec![UiCommand::CancelJob { job }]);
}

#[test]
fn commands_are_drained_once() {
    let (mut app, _p, _job) = app_with_two_approvals();
    let mut km = Keymap::default();

    app.handle_key(&mut km, key(KeyCode::Char('a')));
    app.handle_key(&mut km, key(KeyCode::Char('y')));
    let first = app.take_commands();
    let second = app.take_commands();

    assert_eq!(first.len(), 1);
    assert!(second.is_empty());
}

#[test]
fn keys_without_focus_or_inside_modal_emit_nothing() {
    let p = ProjectId::new("empty").unwrap();
    let session = Session::default_for(Profile::Personal, std::slice::from_ref(&p));
    let theme = ResolvedTheme::for_profile_default(Profile::Personal).raw;
    let mut app = App::new(
        Profile::Personal,
        theme,
        session,
        vec![(
            make_project("empty", Profile::Personal),
            ProjectView::for_project(p),
        )],
    );
    let mut km = Keymap::default();

    // No approvals and no running job: a, r, c, Up, Down do nothing.
    for k in [
        key(KeyCode::Up),
        key(KeyCode::Down),
        key(KeyCode::Char('a')),
        key(KeyCode::Char('r')),
        key(KeyCode::Char('c')),
    ] {
        app.handle_key(&mut km, k);
    }
    assert!(app.modal.is_none());
    assert!(app.take_commands().is_empty());

    // Inside a modal (e.g. ConfirmQuit), a/r/c must not emit commands or open other modals.
    let (mut app_live, _p, _job) = app_with_two_approvals();
    app_live.apply(Action::ConfirmQuit);
    assert!(matches!(app_live.modal, Some(ModalState::ConfirmQuit)));
    app_live.handle_key(&mut km, key(KeyCode::Char('a')));
    app_live.handle_key(&mut km, key(KeyCode::Char('r')));
    app_live.handle_key(&mut km, key(KeyCode::Char('c')));
    assert!(app_live.take_commands().is_empty());
}

#[test]
fn ctrl_a_prefix_wins_and_ctrl_b_passthrough() {
    let (mut app, _p, _job) = app_with_two_approvals();
    let mut km = Keymap::default();

    // Ctrl-a followed by 'c' opens CreateProject modal (prefix wins over bare 'c' cancel).
    let act1 = app.handle_key(&mut km, ctrl('a'));
    assert_eq!(act1, Action::None);
    let act2 = app.handle_key(&mut km, key(KeyCode::Char('c')));
    assert_eq!(act2, Action::CreateProject);
    assert!(matches!(app.modal, Some(ModalState::CreateProject { .. })));
    app.dismiss_modal();

    // Ctrl-b is never consumed by keymap.
    let passthrough = km.handle(ctrl('b'));
    assert_eq!(passthrough, Action::Passthrough(ctrl('b')));
    assert!(!km.is_pending());
    app.apply(passthrough);
    assert!(app.modal.is_none());
    assert!(app.take_commands().is_empty());
}

#[test]
fn preview_strips_ansi_and_caps_lines() {
    let raw = "\x1b[31mred line 1\x1b[0m\n\x1b]0;title\x07line 2\nline 3\nline 4\n";
    let cleaned = sanitize_preview_lines(raw, 2);
    assert_eq!(cleaned, vec!["red line 1".to_owned(), "line 2".to_owned()]);

    let dir = tempdir().unwrap();
    let job = JobId::new("j-prev").unwrap();
    let art_dir = dir.path().join(".maestro").join(job.as_str());
    fs::create_dir_all(&art_dir).unwrap();
    fs::write(art_dir.join("summary.md"), raw).unwrap();

    let repo_preview = RepoArtifactPreview::for_single_repo(dir.path());
    let disk_lines = repo_preview.preview(&job, "summary.md", 3).unwrap();
    assert_eq!(
        disk_lines,
        vec![
            "red line 1".to_owned(),
            "line 2".to_owned(),
            "line 3".to_owned()
        ]
    );

    // Path traversal is rejected.
    assert!(repo_preview.preview(&job, "../secret.txt", 3).is_none());
}
