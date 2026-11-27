use maestro_core::{
    sha256_hex, AgentKind, ErrorCode, Event, EventEnvelope, ExitStatusInfo, JobId, JobStatus,
    Outcome, Profile, ProjectId, QuotaSnapshot, RedactedArgv, StepId, TokenUsage,
    LOG_LINE_MAX_CHARS,
};

#[test]
fn redacted_argv_replaces_prompt_with_sha256() {
    let secret_prompt = "Implement feature X without leaking this secret prompt text";
    let argv = [
        "agy".to_owned(),
        "-p".to_owned(),
        secret_prompt.to_owned(),
        "--output-format".to_owned(),
        "stream-json".to_owned(),
        "--model".to_owned(),
        "gemini-4-neon-xhigh".to_owned(),
    ];

    let redacted = RedactedArgv::new(&argv, Some(2), None);
    let expected_token = format!("<prompt sha256:{}>", sha256_hex(secret_prompt));
    assert_eq!(redacted.as_slice()[0], "agy");
    assert_eq!(redacted.as_slice()[1], "-p");
    assert_eq!(redacted.as_slice()[2], expected_token);
    assert_eq!(redacted.as_slice()[6], "gemini-4-neon-xhigh");

    let serialized = serde_json::to_string(&redacted).expect("serialize RedactedArgv");
    assert!(!serialized.contains(secret_prompt));
    assert!(serialized.contains(&expected_token));

    let claude_argv = [
        "claude".to_owned(),
        "-p".to_owned(),
        "--output-format".to_owned(),
        "stream-json".to_owned(),
    ];
    let stdin_secret = "Secret prompt delivered via stdin";
    let stdin_redacted = RedactedArgv::new(&claude_argv, None, Some(stdin_secret));
    let expected_stdin_token = format!("<prompt sha256:{}>", sha256_hex(stdin_secret));
    assert_eq!(
        stdin_redacted.as_slice().last(),
        Some(&expected_stdin_token)
    );
    let stdin_json = serde_json::to_string(&stdin_redacted).expect("serialize stdin RedactedArgv");
    assert!(!stdin_json.contains(stdin_secret));
    assert!(stdin_json.contains(&expected_stdin_token));
}

#[test]
fn event_envelope_json_roundtrip_all_kinds() {
    let project = ProjectId::new("maestro").expect("project id");
    let job = JobId::new("job-001").expect("job id");
    let step = StepId::new("implement").expect("step id");

    let long_log = "x".repeat(LOG_LINE_MAX_CHARS + 50);
    let truncated_log_event = Event::log_line(Some(AgentKind::Claude), &long_log);
    if let Event::LogLine { text, .. } = &truncated_log_event {
        assert_eq!(text.chars().count(), LOG_LINE_MAX_CHARS);
    } else {
        panic!("expected LogLine event");
    }

    let events = [
        Event::JobCreated {
            workflow: "side-project-feature".to_owned(),
            ticket: None,
            repos: Vec::new(),
            cwd_repo: None,
        },
        Event::JobStatusChanged {
            from: JobStatus::Queued,
            to: JobStatus::Running,
        },
        Event::StepStatusChanged {
            from: JobStatus::Running,
            to: JobStatus::WaitingApproval,
        },
        Event::ProcessSpawned {
            agent: AgentKind::Agy,
            pid: 4242,
            pgid: 4242,
            argv: RedactedArgv::new(
                &["agy".to_owned(), "-p".to_owned(), "hello".to_owned()],
                Some(2),
                None,
            ),
        },
        Event::ProcessExited {
            pid: 4242,
            exit: ExitStatusInfo::exited(0),
        },
        Event::AgentInit {
            agent: AgentKind::Claude,
            model: "claude-opus-5-5".to_owned(),
            external_session_id: "sess-123".to_owned(),
            permission_mode: Some("default".to_owned()),
        },
        truncated_log_event,
        Event::TokenUsage {
            agent: AgentKind::Claude,
            usage: TokenUsage {
                input: 1200,
                output: 350,
                cache_read: 4000,
                cache_creation: 500,
                thinking: 120,
                total: 6170,
            },
        },
        Event::QuotaObserved {
            agent: AgentKind::Claude,
            quota: QuotaSnapshot {
                status: "allowed".to_owned(),
                rate_limit_type: Some("five_hour".to_owned()),
                resets_at: Some(1_795_000_000),
                five_hour: Some(0.05),
                seven_day: Some(0.32),
            },
        },
        Event::ApprovalRequested {
            id: "appr-1".to_owned(),
            summary: "gh pr create".to_owned(),
        },
        Event::ApprovalResolved {
            id: "appr-1".to_owned(),
            approved: true,
        },
        Event::StepFinished {
            outcome: Outcome::Success,
            exit_code: Some(0),
        },
        Event::StepFinished {
            outcome: Outcome::Failure(ErrorCode::QuotaExhausted),
            exit_code: Some(1),
        },
        Event::Warning {
            code: ErrorCode::PolicyDenied,
            message: "mcp ignored on agy".to_owned(),
        },
    ];

    for (idx, event) in events.into_iter().enumerate() {
        let expected_kind = event.kind();
        let envelope = EventEnvelope {
            seq: Some(i64::try_from(idx + 1).expect("seq fits i64")),
            ts_ms: 1_795_680_000_000 + i64::try_from(idx).expect("idx fits i64"),
            profile: Profile::Personal,
            project: project.clone(),
            job: Some(job.clone()),
            step: Some(step.clone()),
            event,
        };

        let json = serde_json::to_string(&envelope).expect("serialize EventEnvelope");
        let raw_value: serde_json::Value =
            serde_json::from_str(&json).expect("parse EventEnvelope as json::Value");
        assert_eq!(raw_value["event"]["kind"], expected_kind);

        let decoded: EventEnvelope =
            serde_json::from_str(&json).expect("deserialize EventEnvelope");
        assert_eq!(decoded, envelope);
    }
}
