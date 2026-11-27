use maestro_core::{
    sha256_hex, AgentKind, ErrorCode, Event, EventEnvelope, JobId, JobStatus, NotifyKind, Profile,
    ProjectId, QuotaSnapshot, SkipReason, StepId, StepStatus, TokenUsage,
};
use maestro_tui::{demo, ProjectView, TabBadge};

fn make_env(
    seq: i64,
    ts_ms: i64,
    project: &ProjectId,
    job: Option<&JobId>,
    step: Option<&StepId>,
    event: Event,
) -> EventEnvelope {
    EventEnvelope {
        seq: Some(seq),
        ts_ms,
        profile: Profile::Personal,
        project: project.clone(),
        job: job.cloned(),
        step: step.cloned(),
        event,
    }
}

#[test]
fn apply_incremental_equals_full_fold() {
    let p1 = ProjectId::new("maestro").unwrap();
    let p2 = ProjectId::new("blog").unwrap();
    let p3 = ProjectId::new("api").unwrap();

    let mut events = demo::fake_events(Profile::Personal, &[p1.clone(), p2.clone(), p3]);
    let job = JobId::new("j20261126-081500-3fa9").unwrap();
    let s1 = StepId::new("summarize").unwrap();
    let s2 = StepId::new("optional").unwrap();
    let s3 = StepId::new("implement").unwrap();

    let mut seq = 100i64;
    let base_ts = 1_795_680_900_000i64;
    let extra = vec![
        make_env(
            seq,
            base_ts,
            &p1,
            Some(&job),
            None,
            Event::JobCreated {
                workflow: "hello-e2e".to_owned(),
                ticket: None,
                repos: Vec::new(),
                cwd_repo: None,
            },
        ),
        make_env(
            {
                seq += 1;
                seq
            },
            base_ts + 1_000,
            &p1,
            Some(&job),
            Some(&s1),
            Event::StepStatusChanged {
                from: StepStatus::Queued,
                to: StepStatus::Running,
            },
        ),
        make_env(
            {
                seq += 1;
                seq
            },
            base_ts + 2_000,
            &p2,
            Some(&job),
            Some(&s1),
            Event::Warning {
                code: ErrorCode::Network,
                message: "other project noise".to_owned(),
            },
        ),
        make_env(
            {
                seq += 1;
                seq
            },
            base_ts + 3_000,
            &p1,
            Some(&job),
            Some(&s1),
            Event::ArtifactWritten {
                rel_path: "summary.md".to_owned(),
                sha256: sha256_hex("summary"),
                bytes: 7,
            },
        ),
        make_env(
            {
                seq += 1;
                seq
            },
            base_ts + 4_000,
            &p1,
            Some(&job),
            Some(&s2),
            Event::StepSkipped {
                reason: SkipReason::WhenFalse,
            },
        ),
        make_env(
            {
                seq += 1;
                seq
            },
            base_ts + 5_000,
            &p1,
            Some(&job),
            Some(&s3),
            Event::FallbackTriggered {
                from: AgentKind::Claude,
                from_model: "opus".to_owned(),
                to: AgentKind::Agy,
                to_model: "gemini-4-neon-xhigh".to_owned(),
                code: ErrorCode::QuotaExhausted,
            },
        ),
        make_env(
            {
                seq += 1;
                seq
            },
            base_ts + 6_000,
            &p1,
            Some(&job),
            Some(&s3),
            Event::PermissionDenied {
                agent: AgentKind::Claude,
                tools: vec!["Write".to_owned()],
            },
        ),
        make_env(
            {
                seq += 1;
                seq
            },
            base_ts + 7_000,
            &p1,
            Some(&job),
            Some(&s3),
            Event::ApprovalRequested {
                id: "j20261126-081500-3fa9.implement.1".to_owned(),
                summary: "permiso: Write".to_owned(),
            },
        ),
        make_env(
            {
                seq += 1;
                seq
            },
            base_ts + 8_000,
            &p1,
            Some(&job),
            Some(&s3),
            Event::NotificationSent {
                kind: NotifyKind::WaitingApproval,
                delivered: true,
            },
        ),
    ];
    events.extend(extra);

    let full = ProjectView::fold(&p1, &events);

    let mut inc = ProjectView::for_project(p1.clone());
    for ev in &events {
        inc.apply(ev);
    }
    assert_eq!(inc, full);

    let mut inc_from_default = ProjectView::default();
    for ev in events.iter().filter(|e| e.project == p1) {
        inc_from_default.apply(ev);
    }
    assert_eq!(inc_from_default, full);
}

#[test]
fn step_rows_track_status_skip_and_attempts() {
    let p = ProjectId::new("maestro").unwrap();
    let job = JobId::new("j-steps").unwrap();
    let s1 = StepId::new("implement").unwrap();
    let s2 = StepId::new("optional-lint").unwrap();

    let mut view = ProjectView::for_project(p.clone());
    view.apply(&make_env(
        1,
        1_000,
        &p,
        Some(&job),
        None,
        Event::JobCreated {
            workflow: "hello-e2e".to_owned(),
            ticket: None,
            repos: Vec::new(),
            cwd_repo: None,
        },
    ));
    view.apply(&make_env(
        2,
        2_000,
        &p,
        Some(&job),
        Some(&s1),
        Event::StepStatusChanged {
            from: StepStatus::Queued,
            to: StepStatus::Running,
        },
    ));
    view.apply(&make_env(
        3,
        3_000,
        &p,
        Some(&job),
        Some(&s1),
        Event::AgentInit {
            agent: AgentKind::Agy,
            model: "gemini-4-neon-xhigh".to_owned(),
            external_session_id: "conv-1".to_owned(),
            permission_mode: None,
        },
    ));
    view.apply(&make_env(
        4,
        4_000,
        &p,
        Some(&job),
        Some(&s1),
        Event::TokenUsage {
            agent: AgentKind::Agy,
            usage: TokenUsage {
                input: 1_000,
                output: 200,
                total: 1_200,
                ..TokenUsage::default()
            },
        },
    ));
    view.apply(&make_env(
        5,
        5_000,
        &p,
        Some(&job),
        Some(&s1),
        Event::StepStatusChanged {
            from: StepStatus::Running,
            to: StepStatus::Done,
        },
    ));
    view.apply(&make_env(
        6,
        6_000,
        &p,
        Some(&job),
        Some(&s2),
        Event::StepSkipped {
            reason: SkipReason::WhenFalse,
        },
    ));
    view.apply(&make_env(
        7,
        7_000,
        &p,
        Some(&job),
        Some(&s1),
        Event::StepStatusChanged {
            from: StepStatus::Done,
            to: StepStatus::Queued,
        },
    ));
    view.apply(&make_env(
        8,
        8_000,
        &p,
        Some(&job),
        Some(&s1),
        Event::StepStatusChanged {
            from: StepStatus::Queued,
            to: StepStatus::Running,
        },
    ));
    view.apply(&make_env(
        9,
        9_000,
        &p,
        Some(&job),
        Some(&s1),
        Event::TokenUsage {
            agent: AgentKind::Agy,
            usage: TokenUsage {
                input: 250,
                output: 50,
                total: 300,
                ..TokenUsage::default()
            },
        },
    ));
    view.apply(&make_env(
        10,
        10_000,
        &p,
        Some(&job),
        Some(&s1),
        Event::StepStatusChanged {
            from: StepStatus::Running,
            to: StepStatus::Done,
        },
    ));

    assert_eq!(view.steps.len(), 2);
    let r1 = view.step_row(&s1).expect("implement step row");
    assert_eq!(r1.status, StepStatus::Done);
    assert!(!r1.skipped);
    assert_eq!(r1.skip_reason, None);
    assert_eq!(r1.attempt, 2);
    assert_eq!(r1.agent, Some(AgentKind::Agy));
    assert_eq!(r1.model.as_deref(), Some("gemini-4-neon-xhigh"));
    assert_eq!(r1.tokens, 1_500);

    let r2 = view.step_row(&s2).expect("optional-lint step row");
    assert_eq!(r2.status, StepStatus::Queued);
    assert!(r2.skipped);
    assert_eq!(r2.skip_reason, Some(SkipReason::WhenFalse));
    assert_eq!(r2.attempt, 0);
}

#[test]
fn quota_meter_uses_latest_claude_quota_observed() {
    let p = ProjectId::new("maestro").unwrap();
    let job = JobId::new("j-quota").unwrap();
    let step = StepId::new("spec").unwrap();

    let mut view = ProjectView::for_project(p.clone());
    view.apply(&make_env(
        1,
        1_000,
        &p,
        Some(&job),
        Some(&step),
        Event::QuotaObserved {
            agent: AgentKind::Claude,
            quota: QuotaSnapshot {
                status: "allowed".to_owned(),
                rate_limit_type: Some("five_hour".to_owned()),
                resets_at: Some(1_795_700_000),
                five_hour: Some(0.10),
                seven_day: Some(0.05),
            },
        },
    ));
    view.apply(&make_env(
        2,
        2_000,
        &p,
        Some(&job),
        Some(&step),
        Event::QuotaObserved {
            agent: AgentKind::Claude,
            quota: QuotaSnapshot {
                status: "allowed_warning".to_owned(),
                rate_limit_type: Some("five_hour".to_owned()),
                resets_at: Some(1_795_710_600),
                five_hour: Some(0.42),
                seven_day: Some(0.19),
            },
        },
    ));
    view.apply(&make_env(
        3,
        3_000,
        &p,
        Some(&job),
        Some(&step),
        Event::QuotaObserved {
            agent: AgentKind::Agy,
            quota: QuotaSnapshot {
                status: "rejected".to_owned(),
                rate_limit_type: None,
                resets_at: None,
                five_hour: Some(0.99),
                seven_day: Some(0.99),
            },
        },
    ));

    let meter = view.quota_meter.as_ref().expect("claude quota meter");
    assert_eq!(meter.status, "allowed_warning");
    assert_eq!(meter.five_hour, Some(0.42));
    assert_eq!(meter.seven_day, Some(0.19));
    assert_eq!(meter.observed_ms, 2_000);

    let panel_quota = view.tokens.quota.as_ref().expect("panel quota");
    assert_eq!(panel_quota.five_hour, Some(0.42));
    assert_eq!(panel_quota.seven_day, Some(0.19));
}

#[test]
fn tokens_step_job_today_per_agent() {
    let p = ProjectId::new("maestro").unwrap();
    let j1 = JobId::new("j-day1").unwrap();
    let j2 = JobId::new("j-day2-a").unwrap();
    let j3 = JobId::new("j-day2-b").unwrap();
    let s1 = StepId::new("summarize").unwrap();
    let s2 = StepId::new("implement").unwrap();

    let day1 = 10_000i64;
    let day2 = 86_400_000i64 + 1_000;

    let mut view = ProjectView::for_project(p.clone());

    // Day 1 job
    view.apply(&make_env(
        1,
        day1,
        &p,
        Some(&j1),
        None,
        Event::JobCreated {
            workflow: "hello-e2e".to_owned(),
            ticket: None,
            repos: Vec::new(),
            cwd_repo: None,
        },
    ));
    view.apply(&make_env(
        2,
        day1 + 500,
        &p,
        Some(&j1),
        Some(&s1),
        Event::TokenUsage {
            agent: AgentKind::Claude,
            usage: TokenUsage {
                input: 4_500,
                output: 500,
                total: 5_000,
                ..TokenUsage::default()
            },
        },
    ));

    // Day 2, job 2: step 1 (Claude) + step 2 (Agy)
    view.apply(&make_env(
        3,
        day2,
        &p,
        Some(&j2),
        None,
        Event::JobCreated {
            workflow: "hello-e2e".to_owned(),
            ticket: None,
            repos: Vec::new(),
            cwd_repo: None,
        },
    ));
    view.apply(&make_env(
        4,
        day2 + 100,
        &p,
        Some(&j2),
        Some(&s1),
        Event::TokenUsage {
            agent: AgentKind::Claude,
            usage: TokenUsage {
                input: 1_000,
                output: 200,
                total: 1_200,
                ..TokenUsage::default()
            },
        },
    ));
    assert_eq!(view.tokens.step_tokens, 1_200);
    assert_eq!(view.tokens.job_tokens, 1_200);
    assert_eq!(view.tokens.today_tokens, 1_200);

    view.apply(&make_env(
        5,
        day2 + 200,
        &p,
        Some(&j2),
        Some(&s2),
        Event::TokenUsage {
            agent: AgentKind::Agy,
            usage: TokenUsage {
                input: 2_000,
                output: 500,
                total: 2_500,
                ..TokenUsage::default()
            },
        },
    ));
    assert_eq!(view.tokens.step_tokens, 2_500);
    assert_eq!(view.tokens.job_tokens, 3_700);
    assert_eq!(view.tokens.today_tokens, 3_700);

    // Day 2, job 3: resets job_tokens and step_tokens, accumulates today_tokens and per-agent
    view.apply(&make_env(
        6,
        day2 + 300,
        &p,
        Some(&j3),
        None,
        Event::JobCreated {
            workflow: "hello-e2e".to_owned(),
            ticket: None,
            repos: Vec::new(),
            cwd_repo: None,
        },
    ));
    view.apply(&make_env(
        7,
        day2 + 400,
        &p,
        Some(&j3),
        Some(&s1),
        Event::TokenUsage {
            agent: AgentKind::Claude,
            usage: TokenUsage {
                input: 700,
                output: 100,
                total: 800,
                ..TokenUsage::default()
            },
        },
    ));

    assert_eq!(view.tokens.step_tokens, 800);
    assert_eq!(view.tokens.job_tokens, 800);
    assert_eq!(view.tokens.today_tokens, 4_500);
    assert_eq!(view.tokens.total_usage.total, 9_500);
    assert_eq!(view.tokens.tokens_for_agent(AgentKind::Claude), 7_000);
    assert_eq!(view.tokens.tokens_for_agent(AgentKind::Agy), 2_500);
    assert_eq!(view.tokens.tokens_for_agent(AgentKind::Grok), 0);
}

#[test]
fn permission_denied_then_approval_shows_tools() {
    let p = ProjectId::new("maestro").unwrap();
    let job = JobId::new("j-perm").unwrap();
    let step = StepId::new("implement").unwrap();

    let mut view = ProjectView::for_project(p.clone());
    view.apply(&make_env(
        1,
        1_000,
        &p,
        Some(&job),
        Some(&step),
        Event::PermissionDenied {
            agent: AgentKind::Claude,
            tools: vec!["Bash(cargo test:*)".to_owned(), "Edit".to_owned()],
        },
    ));
    view.apply(&make_env(
        2,
        2_000,
        &p,
        Some(&job),
        Some(&step),
        Event::ApprovalRequested {
            id: "j-perm.implement.1".to_owned(),
            summary: "permiso: Bash(cargo test:*), Edit".to_owned(),
        },
    ));

    assert_eq!(view.approvals.len(), 1);
    let apr = &view.approvals[0];
    assert_eq!(apr.id, "j-perm.implement.1");
    assert_eq!(apr.step.as_ref(), Some(&step));
    assert_eq!(apr.job.as_ref(), Some(&job));
    assert_eq!(apr.denied_tools, vec!["Bash(cargo test:*)", "Edit"]);
    assert_eq!(view.badge, TabBadge::Approvals(1));
}

#[test]
fn fallback_marks_agent_row_and_resolved_approval_leaves_list() {
    let p = ProjectId::new("maestro").unwrap();
    let job = JobId::new("j-fb").unwrap();
    let step = StepId::new("spec").unwrap();

    let mut view = ProjectView::for_project(p.clone());
    view.apply(&make_env(
        1,
        1_000,
        &p,
        Some(&job),
        None,
        Event::JobCreated {
            workflow: "ticket-to-pr".to_owned(),
            ticket: None,
            repos: Vec::new(),
            cwd_repo: None,
        },
    ));
    view.apply(&make_env(
        2,
        2_000,
        &p,
        Some(&job),
        Some(&step),
        Event::AgentInit {
            agent: AgentKind::Claude,
            model: "claude-opus-5-5".to_owned(),
            external_session_id: "sess-1".to_owned(),
            permission_mode: Some("default".to_owned()),
        },
    ));
    view.apply(&make_env(
        3,
        3_000,
        &p,
        Some(&job),
        Some(&step),
        Event::FallbackTriggered {
            from: AgentKind::Claude,
            from_model: "claude-opus-5-5".to_owned(),
            to: AgentKind::Agy,
            to_model: "gemini-4-neon-xhigh".to_owned(),
            code: ErrorCode::QuotaExhausted,
        },
    ));
    view.apply(&make_env(
        4,
        4_000,
        &p,
        Some(&job),
        Some(&step),
        Event::AgentInit {
            agent: AgentKind::Agy,
            model: "gemini-4-neon-xhigh".to_owned(),
            external_session_id: "conv-fb-1".to_owned(),
            permission_mode: None,
        },
    ));

    assert_eq!(view.agents.len(), 2);
    assert!(!view.agents[0].fell_back);
    assert_eq!(view.agents[1].agent, AgentKind::Agy);
    assert_eq!(view.agents[1].external_session_id, "conv-fb-1");
    assert!(view.agents[1].fell_back);
    assert_eq!(view.agents[1].fallback_from, Some(AgentKind::Claude));

    view.apply(&make_env(
        5,
        5_000,
        &p,
        Some(&job),
        Some(&step),
        Event::ApprovalRequested {
            id: "j-fb.spec.1".to_owned(),
            summary: "aprobar spec".to_owned(),
        },
    ));
    assert_eq!(view.approvals.len(), 1);
    assert_eq!(view.badge, TabBadge::Approvals(1));

    view.apply(&make_env(
        6,
        6_000,
        &p,
        Some(&job),
        Some(&step),
        Event::ApprovalResolved {
            id: "j-fb.spec.1".to_owned(),
            approved: true,
        },
    ));
    assert!(view.approvals.is_empty());
    assert_eq!(view.badge, TabBadge::Running);
}

#[test]
fn ignores_events_of_other_project() {
    let p1 = ProjectId::new("maestro").unwrap();
    let p2 = ProjectId::new("other").unwrap();
    let job = JobId::new("j-other").unwrap();
    let step = StepId::new("summarize").unwrap();

    let foreign_events = vec![
        make_env(
            1,
            1_000,
            &p2,
            Some(&job),
            None,
            Event::JobCreated {
                workflow: "hello-e2e".to_owned(),
                ticket: None,
                repos: Vec::new(),
                cwd_repo: None,
            },
        ),
        make_env(
            2,
            2_000,
            &p2,
            Some(&job),
            Some(&step),
            Event::StepStatusChanged {
                from: StepStatus::Queued,
                to: StepStatus::Running,
            },
        ),
        make_env(
            3,
            3_000,
            &p2,
            Some(&job),
            Some(&step),
            Event::TokenUsage {
                agent: AgentKind::Claude,
                usage: TokenUsage {
                    input: 500,
                    output: 100,
                    total: 600,
                    ..TokenUsage::default()
                },
            },
        ),
        make_env(
            4,
            4_000,
            &p2,
            Some(&job),
            Some(&step),
            Event::QuotaObserved {
                agent: AgentKind::Claude,
                quota: QuotaSnapshot {
                    status: "allowed".to_owned(),
                    five_hour: Some(0.5),
                    seven_day: Some(0.2),
                    ..QuotaSnapshot::default()
                },
            },
        ),
        make_env(
            5,
            5_000,
            &p2,
            Some(&job),
            Some(&step),
            Event::ApprovalRequested {
                id: "j-other.summarize.1".to_owned(),
                summary: "should be ignored".to_owned(),
            },
        ),
        make_env(
            6,
            6_000,
            &p2,
            Some(&job),
            None,
            Event::JobStatusChanged {
                from: JobStatus::Queued,
                to: JobStatus::Running,
            },
        ),
    ];

    let folded = ProjectView::fold(&p1, &foreign_events);
    assert_eq!(folded, ProjectView::default());

    let mut view = ProjectView::for_project(p1.clone());
    for ev in &foreign_events {
        view.apply(ev);
    }
    assert_eq!(view, ProjectView::default());
    assert!(view.steps.is_empty());
    assert!(view.agents.is_empty());
    assert!(view.approvals.is_empty());
    assert_eq!(view.tokens.job_tokens, 0);
    assert!(view.quota_meter.is_none());
    assert_eq!(view.last_seq, 0);
    assert_eq!(view.badge, TabBadge::Idle);

    // A default view bound on first event of p1 also ignores subsequent p2 events.
    let mut bound = ProjectView::default();
    bound.apply(&make_env(
        10,
        10_000,
        &p1,
        Some(&job),
        None,
        Event::JobCreated {
            workflow: "wf-p1".to_owned(),
            ticket: None,
            repos: Vec::new(),
            cwd_repo: None,
        },
    ));
    let snapshot_before = bound.clone();
    for ev in &foreign_events {
        bound.apply(ev);
    }
    assert_eq!(bound, snapshot_before);
}
