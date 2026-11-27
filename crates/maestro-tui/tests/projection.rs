use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use maestro_core::{
    AgentKind, ErrorCode, Event, EventEnvelope, JobId, JobStatus, Outcome, Profile, ProjectConfig,
    ProjectId, StepId, TokenUsage,
};
use maestro_tui::{
    demo, App, Keymap, ModalState, PickerItem, ProjectPicker, ProjectView, ResolvedTheme, Session,
    TabBadge, UiCommand,
};
use ratatui::backend::TestBackend;
use ratatui::Terminal;

#[test]
fn projection_folds_events_of_one_project_only() {
    let p1 = ProjectId::new("maestro").unwrap();
    let p2 = ProjectId::new("blog").unwrap();
    let p3 = ProjectId::new("api").unwrap();

    let events = demo::fake_events(Profile::Personal, &[p1.clone(), p2.clone(), p3.clone()]);
    let view1 = ProjectView::fold(&p1, &events);
    let view2 = ProjectView::fold(&p2, &events);

    assert_eq!(view1.agents.len(), 2);
    assert_eq!(view1.tokens.job_tokens, 18_600);
    assert!(view1.approvals.is_empty());

    assert_eq!(view2.approvals.len(), 1);
    assert_eq!(view2.approvals[0].summary, "gh pr create");
    assert_eq!(view2.tokens.job_tokens, 5_500);
    assert!(view2.agents.is_empty());
}

#[test]
fn projection_badges_running_approvals_failed_done_idle() {
    let p_run = ProjectId::new("p-run").unwrap();
    let p_apr = ProjectId::new("p-apr").unwrap();
    let p_done = ProjectId::new("p-done").unwrap();
    let p_idle = ProjectId::new("p-idle").unwrap();
    let p_fail = ProjectId::new("p-fail").unwrap();

    let mut events = demo::fake_events(
        Profile::Personal,
        &[p_run.clone(), p_apr.clone(), p_done.clone(), p_idle.clone()],
    );

    events.push(EventEnvelope {
        seq: Some(99),
        ts_ms: 99_000,
        profile: Profile::Personal,
        project: p_fail.clone(),
        job: Some(JobId::new("job-fail").unwrap()),
        step: Some(StepId::new("verify").unwrap()),
        event: Event::StepFinished {
            outcome: Outcome::Failure(maestro_core::ErrorCode::Unknown),
            exit_code: Some(1),
            detail: None,
        },
    });
    events.push(EventEnvelope {
        seq: Some(100),
        ts_ms: 100_000,
        profile: Profile::Personal,
        project: p_fail.clone(),
        job: Some(JobId::new("job-fail").unwrap()),
        step: None,
        event: Event::JobStatusChanged {
            from: JobStatus::Running,
            to: JobStatus::Blocked,
        },
    });

    assert_eq!(ProjectView::fold(&p_run, &events).badge, TabBadge::Running);
    assert_eq!(
        ProjectView::fold(&p_apr, &events).badge,
        TabBadge::Approvals(1)
    );
    assert_eq!(ProjectView::fold(&p_fail, &events).badge, TabBadge::Failed);
    assert_eq!(ProjectView::fold(&p_done, &events).badge, TabBadge::Done);
    assert_eq!(ProjectView::fold(&p_idle, &events).badge, TabBadge::Idle);
}

#[test]
fn picker_fuzzy_filters_by_name_and_repo() {
    let items = vec![
        PickerItem {
            id: ProjectId::new("maestro").unwrap(),
            name: "maestro".to_owned(),
            repo: "~/Projects/maestro".to_owned(),
            badge: TabBadge::Running,
            tokens: 18_600,
        },
        PickerItem {
            id: ProjectId::new("notes-app").unwrap(),
            name: "notes-app".to_owned(),
            repo: "~/code/notes-app".to_owned(),
            badge: TabBadge::Done,
            tokens: 5_000,
        },
        PickerItem {
            id: ProjectId::new("notes").unwrap(),
            name: "notes".to_owned(),
            repo: "~/Projects/personal-notes".to_owned(),
            badge: TabBadge::Idle,
            tokens: 0,
        },
    ];

    let mut picker = ProjectPicker::new(items);
    assert_eq!(picker.filtered().len(), 3);

    for ch in "mst".chars() {
        picker.push_char(ch);
    }
    let filtered = picker.filtered();
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].1.id.as_str(), "maestro");

    picker.query = "personal".to_owned();
    let by_repo = picker.filtered();
    assert_eq!(by_repo.len(), 1);
    assert_eq!(by_repo[0].1.id.as_str(), "notes");
}

#[test]
fn projection_resets_failure_and_job_tokens_on_new_job() {
    let project = ProjectId::new("maestro").unwrap();
    let j1 = JobId::new("job-1").unwrap();
    let j2 = JobId::new("job-2").unwrap();
    let step = StepId::new("verify").unwrap();

    let batch1 = vec![
        EventEnvelope {
            seq: Some(1),
            ts_ms: 1_000,
            profile: Profile::Personal,
            project: project.clone(),
            job: Some(j1.clone()),
            step: None,
            event: Event::JobCreated {
                workflow: "wf".to_owned(),
            },
        },
        EventEnvelope {
            seq: Some(2),
            ts_ms: 2_000,
            profile: Profile::Personal,
            project: project.clone(),
            job: Some(j1.clone()),
            step: Some(step.clone()),
            event: Event::TokenUsage {
                agent: AgentKind::Claude,
                usage: TokenUsage {
                    input: 800,
                    output: 200,
                    total: 1_000,
                    ..TokenUsage::default()
                },
            },
        },
        EventEnvelope {
            seq: Some(3),
            ts_ms: 3_000,
            profile: Profile::Personal,
            project: project.clone(),
            job: Some(j1.clone()),
            step: Some(step.clone()),
            event: Event::StepFinished {
                outcome: Outcome::Failure(maestro_core::ErrorCode::Unknown),
                exit_code: Some(1),
                detail: None,
            },
        },
        EventEnvelope {
            seq: Some(4),
            ts_ms: 4_000,
            profile: Profile::Personal,
            project: project.clone(),
            job: Some(j1),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Running,
                to: JobStatus::Blocked,
            },
        },
    ];

    let batch2 = vec![
        EventEnvelope {
            seq: Some(5),
            ts_ms: 5_000,
            profile: Profile::Personal,
            project: project.clone(),
            job: Some(j2.clone()),
            step: None,
            event: Event::JobCreated {
                workflow: "wf".to_owned(),
            },
        },
        EventEnvelope {
            seq: Some(6),
            ts_ms: 6_000,
            profile: Profile::Personal,
            project: project.clone(),
            job: Some(j2.clone()),
            step: Some(step.clone()),
            event: Event::TokenUsage {
                agent: AgentKind::Claude,
                usage: TokenUsage {
                    input: 200,
                    output: 50,
                    total: 250,
                    ..TokenUsage::default()
                },
            },
        },
        EventEnvelope {
            seq: Some(7),
            ts_ms: 7_000,
            profile: Profile::Personal,
            project: project.clone(),
            job: Some(j2.clone()),
            step: Some(step),
            event: Event::StepFinished {
                outcome: Outcome::Success,
                exit_code: Some(0),
                detail: None,
            },
        },
        EventEnvelope {
            seq: Some(8),
            ts_ms: 8_000,
            profile: Profile::Personal,
            project: project.clone(),
            job: Some(j2),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Running,
                to: JobStatus::Done,
            },
        },
    ];

    let mut incremental = ProjectView::default();
    incremental.apply_events(&project, &batch1);
    assert_eq!(incremental.badge, TabBadge::Failed);
    assert_eq!(incremental.tokens.job_tokens, 1_000);
    assert_eq!(incremental.last_seq, 4);

    incremental.apply_events(&project, &batch2);
    assert_eq!(incremental.badge, TabBadge::Done);
    assert_eq!(incremental.tokens.job_tokens, 250);
    assert_eq!(incremental.tokens.total_usage.total, 1_250);
    assert_eq!(incremental.last_seq, 8);

    let mut combined = batch1;
    combined.extend(batch2);
    assert_eq!(incremental, ProjectView::fold(&project, &combined));
}

fn render_text(app: &App) -> String {
    let backend = TestBackend::new(100, 30);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

fn test_project_cfg(id: &str) -> ProjectConfig {
    let yaml =
        format!("id: {id}\nname: {id}\nprofile: work\nrepo: ~/Projects/{id}\nworkflows: [ask]\n");
    ProjectConfig::from_yaml(&yaml).unwrap()
}

#[test]
fn step_finished_failure_pushes_log_and_shows_block_reason_in_workflow_panel() {
    let project = ProjectId::new("app-link").unwrap();
    let job = JobId::new("j20261127-100000-abcd").unwrap();
    let step = StepId::new("plan").unwrap();
    let detail = Some("step exceeded turns budget: 11 > 10".to_owned());

    let events = vec![
        EventEnvelope {
            seq: Some(1),
            ts_ms: 1_000,
            profile: Profile::Work,
            project: project.clone(),
            job: Some(job.clone()),
            step: None,
            event: Event::JobCreated {
                workflow: "ask".to_owned(),
            },
        },
        EventEnvelope {
            seq: Some(2),
            ts_ms: 2_000,
            profile: Profile::Work,
            project: project.clone(),
            job: Some(job.clone()),
            step: Some(step.clone()),
            event: Event::StepFinished {
                outcome: Outcome::Failure(ErrorCode::BudgetExceeded),
                exit_code: Some(1),
                detail: detail.clone(),
            },
        },
        EventEnvelope {
            seq: Some(3),
            ts_ms: 2_001,
            profile: Profile::Work,
            project: project.clone(),
            job: Some(job.clone()),
            step: Some(step),
            event: Event::StepFinished {
                outcome: Outcome::Failure(ErrorCode::BudgetExceeded),
                exit_code: Some(1),
                detail,
            },
        },
        EventEnvelope {
            seq: Some(4),
            ts_ms: 3_000,
            profile: Profile::Work,
            project: project.clone(),
            job: Some(job),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Running,
                to: JobStatus::Blocked,
            },
        },
    ];

    let view = ProjectView::fold(&project, &events);
    let expected_reason = "presupuesto excedido (turnos 11 > 10)";
    assert_eq!(
        view.workflow
            .as_ref()
            .and_then(|w| w.block_reason.as_deref()),
        Some(expected_reason)
    );
    let log_lines: Vec<&str> = view.log.iter().map(String::as_str).collect();
    assert_eq!(
        log_lines,
        vec!["bloqueado: presupuesto excedido (turnos 11 > 10)"],
        "consecutive duplicate failure StepFinished must not double-log"
    );

    let cfg = test_project_cfg("app-link");
    let session = Session::default_for(Profile::Work, std::slice::from_ref(&project));
    let theme = ResolvedTheme::for_profile_default(Profile::Work).raw;
    let mut app = App::new(
        Profile::Work,
        theme,
        session,
        vec![(cfg, ProjectView::for_project(project.clone()))],
    );
    app.apply_events(&project, &events);

    let text = render_text(&app);
    assert!(
        text.contains("bloqueado: presupuesto excedido (turnos 11 > 10)"),
        "LOG panel must show block reason, got:\n{text}"
    );
    assert!(
        text.contains("blocked · presupuesto excedido (turnos 11 > 10)"),
        "WORKFLOW panel must show blocked status + reason, got:\n{text}"
    );
}

#[test]
fn key_r_retries_blocked_job_enforces_one_live_ask_and_help_lists_r() {
    let project = ProjectId::new("app-link").unwrap();
    let job = JobId::new("j20261127-100000-abcd").unwrap();
    let step = StepId::new("plan").unwrap();
    let events = vec![
        EventEnvelope {
            seq: Some(1),
            ts_ms: 1_000,
            profile: Profile::Work,
            project: project.clone(),
            job: Some(job.clone()),
            step: None,
            event: Event::JobCreated {
                workflow: "ask".to_owned(),
            },
        },
        EventEnvelope {
            seq: Some(2),
            ts_ms: 2_000,
            profile: Profile::Work,
            project: project.clone(),
            job: Some(job.clone()),
            step: Some(step),
            event: Event::StepFinished {
                outcome: Outcome::Failure(ErrorCode::BudgetExceeded),
                exit_code: Some(1),
                detail: Some("step exceeded turns budget: 11 > 10".to_owned()),
            },
        },
        EventEnvelope {
            seq: Some(3),
            ts_ms: 3_000,
            profile: Profile::Work,
            project: project.clone(),
            job: Some(job.clone()),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Running,
                to: JobStatus::Blocked,
            },
        },
    ];

    let cfg = test_project_cfg("app-link");
    let session = Session::default_for(Profile::Work, std::slice::from_ref(&project));
    let theme = ResolvedTheme::for_profile_default(Profile::Work).raw;
    let mut app = App::new(
        Profile::Work,
        theme,
        session,
        vec![(cfg, ProjectView::for_project(project.clone()))],
    );
    app.apply_events(&project, &events);

    let mut km = Keymap::default();
    app.handle_key(
        &mut km,
        KeyEvent::new(KeyCode::Char('R'), KeyModifiers::SHIFT),
    );
    assert_eq!(
        app.take_commands(),
        vec![UiCommand::RetryJob { job: job.clone() }]
    );

    // Pressing R again while launch is pending enforces the one-live-ask guard.
    app.handle_key(
        &mut km,
        KeyEvent::new(KeyCode::Char('R'), KeyModifiers::NONE),
    );
    assert!(app.take_commands().is_empty());
    assert!(
        app.status_notice
            .as_deref()
            .is_some_and(|m| m.contains("ya hay un pedido corriendo")),
        "expected duplicate-launch notice, got: {:?}",
        app.status_notice
    );

    // Help modal ('?') lists R.
    app.handle_key(
        &mut km,
        KeyEvent::new(KeyCode::Char('?'), KeyModifiers::SHIFT),
    );
    assert!(matches!(app.modal, Some(ModalState::Help)));
    let help = render_text(&app);
    assert!(
        help.contains("R             reintentar job bloqueado"),
        "help modal must list R, got:\n{help}"
    );
}

#[test]
fn failed_step_followed_by_fallback_or_retry_success_does_not_log_blocked() {
    let project = ProjectId::new("app-link").unwrap();
    let job = JobId::new("j20261127-110000-fb01").unwrap();
    let step = StepId::new("plan").unwrap();

    let events = vec![
        EventEnvelope {
            seq: Some(1),
            ts_ms: 1_000,
            profile: Profile::Work,
            project: project.clone(),
            job: Some(job.clone()),
            step: None,
            event: Event::JobCreated {
                workflow: "ask".to_owned(),
            },
        },
        EventEnvelope {
            seq: Some(2),
            ts_ms: 1_500,
            profile: Profile::Work,
            project: project.clone(),
            job: Some(job.clone()),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Queued,
                to: JobStatus::Running,
            },
        },
        EventEnvelope {
            seq: Some(3),
            ts_ms: 2_000,
            profile: Profile::Work,
            project: project.clone(),
            job: Some(job.clone()),
            step: Some(step.clone()),
            event: Event::StepFinished {
                outcome: Outcome::Failure(ErrorCode::QuotaExhausted),
                exit_code: Some(1),
                detail: None,
            },
        },
        EventEnvelope {
            seq: Some(4),
            ts_ms: 2_100,
            profile: Profile::Work,
            project: project.clone(),
            job: Some(job.clone()),
            step: Some(step.clone()),
            event: Event::FallbackTriggered {
                from: AgentKind::Claude,
                from_model: "opus".to_owned(),
                to: AgentKind::Agy,
                to_model: "neon".to_owned(),
                code: ErrorCode::QuotaExhausted,
            },
        },
        EventEnvelope {
            seq: Some(5),
            ts_ms: 3_000,
            profile: Profile::Work,
            project: project.clone(),
            job: Some(job),
            step: Some(step),
            event: Event::StepFinished {
                outcome: Outcome::Success,
                exit_code: Some(0),
                detail: None,
            },
        },
    ];

    let view = ProjectView::fold(&project, &events);
    assert!(
        view.log.is_empty(),
        "fallback/retried step failure must not log 'bloqueado: ...', got: {:?}",
        view.log
    );
    assert_eq!(
        view.workflow
            .as_ref()
            .and_then(|w| w.block_reason.as_deref()),
        None
    );
}
