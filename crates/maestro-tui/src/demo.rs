use maestro_core::{
    AgentKind, Event, EventEnvelope, JobId, JobStatus, Outcome, Profile, ProjectId, QuotaSnapshot,
    StepId, TokenUsage,
};

const DEMO_BASE_TS_MS: i64 = 1_700_000_000_000;

fn envelope(
    seq: i64,
    profile: Profile,
    project: &ProjectId,
    job: Option<&JobId>,
    step: Option<&StepId>,
    event: Event,
) -> EventEnvelope {
    EventEnvelope {
        seq: Some(seq),
        ts_ms: DEMO_BASE_TS_MS + seq * 1_000,
        profile,
        project: project.clone(),
        job: job.cloned(),
        step: step.cloned(),
        event,
    }
}

/// Generates deterministic demo events for the given profile and projects.
pub fn fake_events(profile: Profile, projects: &[ProjectId]) -> Vec<EventEnvelope> {
    let mut events = Vec::new();
    let mut seq = 1i64;

    if let Some(p0) = projects.first() {
        let Ok(job) = JobId::new("job-demo-1") else {
            return events;
        };
        let Ok(step) = StepId::new("implement") else {
            return events;
        };

        events.push(envelope(
            seq,
            profile,
            p0,
            Some(&job),
            None,
            Event::JobCreated {
                workflow: "ticket-to-pr".to_owned(),
                ticket: None,
                repos: Vec::new(),
                cwd_repo: None,
            },
        ));
        seq += 1;

        events.push(envelope(
            seq,
            profile,
            p0,
            Some(&job),
            None,
            Event::JobStatusChanged {
                from: JobStatus::Queued,
                to: JobStatus::Running,
            },
        ));
        seq += 1;

        events.push(envelope(
            seq,
            profile,
            p0,
            Some(&job),
            Some(&step),
            Event::StepStatusChanged {
                from: JobStatus::Queued,
                to: JobStatus::Running,
            },
        ));
        seq += 1;

        events.push(envelope(
            seq,
            profile,
            p0,
            Some(&job),
            Some(&step),
            Event::AgentInit {
                agent: AgentKind::Claude,
                model: "claude-opus-5-5".to_owned(),
                external_session_id: "sess-demo-claude".to_owned(),
                permission_mode: Some("default".to_owned()),
            },
        ));
        seq += 1;

        events.push(envelope(
            seq,
            profile,
            p0,
            Some(&job),
            Some(&step),
            Event::AgentInit {
                agent: AgentKind::Agy,
                model: "gemini-4-hydrogen-medium".to_owned(),
                external_session_id: "conv-demo-agy".to_owned(),
                permission_mode: Some("request-review".to_owned()),
            },
        ));
        seq += 1;

        events.push(envelope(
            seq,
            profile,
            p0,
            Some(&job),
            Some(&step),
            Event::TokenUsage {
                agent: AgentKind::Claude,
                usage: TokenUsage {
                    input: 12_000,
                    output: 1_800,
                    cache_read: 4_000,
                    cache_creation: 500,
                    thinking: 300,
                    total: 18_600,
                },
            },
        ));
        seq += 1;

        events.push(envelope(
            seq,
            profile,
            p0,
            Some(&job),
            Some(&step),
            Event::QuotaObserved {
                agent: AgentKind::Claude,
                quota: QuotaSnapshot {
                    status: "allowed".to_owned(),
                    rate_limit_type: Some("five_hour".to_owned()),
                    resets_at: None,
                    five_hour: Some(0.38),
                    seven_day: Some(0.15),
                },
            },
        ));
        seq += 1;

        events.push(envelope(
            seq,
            profile,
            p0,
            Some(&job),
            Some(&step),
            Event::log_line(Some(AgentKind::Agy), "edit src/app.rs (+24 -3)"),
        ));
        seq += 1;

        events.push(envelope(
            seq,
            profile,
            p0,
            Some(&job),
            Some(&step),
            Event::log_line(Some(AgentKind::Agy), "run cargo test -> ok"),
        ));
        seq += 1;
    }

    if let Some(p1) = projects.get(1) {
        let Ok(job) = JobId::new("job-demo-2") else {
            return events;
        };
        let Ok(step) = StepId::new("approve-pr") else {
            return events;
        };

        events.push(envelope(
            seq,
            profile,
            p1,
            Some(&job),
            None,
            Event::JobCreated {
                workflow: "ticket-to-pr".to_owned(),
                ticket: None,
                repos: Vec::new(),
                cwd_repo: None,
            },
        ));
        seq += 1;

        events.push(envelope(
            seq,
            profile,
            p1,
            Some(&job),
            None,
            Event::JobStatusChanged {
                from: JobStatus::Queued,
                to: JobStatus::WaitingApproval,
            },
        ));
        seq += 1;

        events.push(envelope(
            seq,
            profile,
            p1,
            Some(&job),
            Some(&step),
            Event::ApprovalRequested {
                id: "apr-demo-1".to_owned(),
                summary: "gh pr create".to_owned(),
            },
        ));
        seq += 1;

        events.push(envelope(
            seq,
            profile,
            p1,
            Some(&job),
            Some(&step),
            Event::TokenUsage {
                agent: AgentKind::Claude,
                usage: TokenUsage {
                    input: 5_000,
                    output: 500,
                    cache_read: 0,
                    cache_creation: 0,
                    thinking: 0,
                    total: 5_500,
                },
            },
        ));
        seq += 1;
    }

    if let Some(p2) = projects.get(2) {
        let Ok(job) = JobId::new("job-demo-3") else {
            return events;
        };
        let Ok(step) = StepId::new("verify") else {
            return events;
        };

        events.push(envelope(
            seq,
            profile,
            p2,
            Some(&job),
            None,
            Event::JobCreated {
                workflow: "bugfix-red-green".to_owned(),
                ticket: None,
                repos: Vec::new(),
                cwd_repo: None,
            },
        ));
        seq += 1;

        events.push(envelope(
            seq,
            profile,
            p2,
            Some(&job),
            None,
            Event::JobStatusChanged {
                from: JobStatus::Queued,
                to: JobStatus::Done,
            },
        ));
        seq += 1;

        events.push(envelope(
            seq,
            profile,
            p2,
            Some(&job),
            Some(&step),
            Event::StepFinished {
                outcome: Outcome::Success,
                exit_code: Some(0),
            },
        ));
    }

    events
}
