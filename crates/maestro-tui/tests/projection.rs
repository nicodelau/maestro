use maestro_core::{
    AgentKind, Event, EventEnvelope, JobId, JobStatus, Outcome, Profile, ProjectId, StepId,
    TokenUsage,
};
use maestro_tui::{demo, PickerItem, ProjectPicker, ProjectView, TabBadge};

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
                ticket: None,
                repos: Vec::new(),
                cwd_repo: None,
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
                ticket: None,
                repos: Vec::new(),
                cwd_repo: None,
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
