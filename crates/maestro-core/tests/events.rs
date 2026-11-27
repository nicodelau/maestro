use maestro_core::{
    block_reason_es, countable_tokens, sanitize_step_detail, sha256_hex, AgentKind, ErrorCode,
    Event, EventEnvelope, ExitStatusInfo, JobId, JobStatus, Outcome, Profile, ProjectId,
    QuotaSnapshot, RedactedArgv, StepBudget, StepId, TokenUsage, LOG_LINE_MAX_CHARS,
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
            detail: None,
        },
        Event::StepFinished {
            outcome: Outcome::Failure(ErrorCode::QuotaExhausted),
            exit_code: Some(1),
            detail: Some("rate limit exceeded".to_owned()),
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

#[test]
fn step_finished_detail_serde_compat_and_sanitization() {
    // Legacy events stored before hotfix 0003b have no `detail` field and must still parse.
    let old_ok = r#"{"kind":"step_finished","outcome":"success","exit_code":0}"#;
    let decoded_ok: Event = serde_json::from_str(old_ok).expect("parse legacy ok StepFinished");
    assert_eq!(
        decoded_ok,
        Event::StepFinished {
            outcome: Outcome::Success,
            exit_code: Some(0),
            detail: None,
        }
    );

    let old_fail =
        r#"{"kind":"step_finished","outcome":{"failure":"BUDGET_EXCEEDED"},"exit_code":1}"#;
    let decoded_fail: Event =
        serde_json::from_str(old_fail).expect("parse legacy fail StepFinished");
    assert_eq!(
        decoded_fail,
        Event::StepFinished {
            outcome: Outcome::Failure(ErrorCode::BudgetExceeded),
            exit_code: Some(1),
            detail: None,
        }
    );

    // `detail: None` is omitted from serialized JSON.
    let serialized_none = serde_json::to_string(&decoded_ok).expect("serialize none detail");
    assert!(!serialized_none.contains("detail"));

    // Sanitizer allows only structured budget/timeout details (reconstructed from parsed numbers)
    // and strips all free agent text, stderr, or paths.
    assert_eq!(
        sanitize_step_detail("step exceeded turns budget: 11 > 10\n\x00\x07extra\tline"),
        Some("step exceeded turns budget: 11 > 10".to_owned())
    );
    assert_eq!(
        sanitize_step_detail("step exceeded token budget: 61234 > 60000\nSECRET_TAIL"),
        Some("step exceeded token budget: 61234 > 60000".to_owned())
    );
    assert_eq!(
        sanitize_step_detail("step timed out after 900000ms\nstderr"),
        Some("step timed out after 900000ms".to_owned())
    );
    assert_eq!(sanitize_step_detail("step timed out after 0ms"), None);
    assert_eq!(
        sanitize_step_detail("claude permission denied: Bash(cat /etc/secret)"),
        None
    );
    assert_eq!(sanitize_step_detail("SECRET_FREE_TEXT_123"), None);
    assert_eq!(sanitize_step_detail("   \n\r\t\x00  "), None);
    let long = "é".repeat(LOG_LINE_MAX_CHARS + 50);
    assert_eq!(sanitize_step_detail(&long), None);
}

#[test]
fn countable_tokens_d4_incident_27_11_excludes_cache_read() {
    // Real 27/11 incident (profile work, app-link, ask plan):
    // per-event sums total=568157, cache_read=509744 -> countable=58413 < 60000.
    let turn_usages = [
        TokenUsage {
            input: 1_200,
            output: 2_200,
            cache_read: 200_000,
            cache_creation: 30_000,
            thinking: 1_000,
            total: 234_400,
        },
        TokenUsage {
            input: 1_213,
            output: 2_800,
            cache_read: 309_744,
            cache_creation: 19_000,
            thinking: 1_000,
            total: 333_757,
        },
    ];

    let mut sum = TokenUsage::default();
    let mut per_event_countable: u64 = 0;
    for u in turn_usages {
        sum += u;
        per_event_countable = per_event_countable.saturating_add(countable_tokens(&u));
    }

    assert_eq!(sum.total, 568_157);
    assert_eq!(sum.cache_read, 509_744);
    assert_eq!(countable_tokens(&sum), 58_413);
    assert_eq!(per_event_countable, 58_413);
    assert_eq!(
        sum.input + sum.output + sum.cache_creation + sum.thinking,
        58_413
    );

    let old_plan_budget = StepBudget {
        tokens: Some(60_000),
        turns: Some(10),
        minutes: 15,
    };
    assert!(
        !old_plan_budget.exceeds_tokens(&sum),
        "58413 countable tokens must stay under 60000 token budget"
    );
    assert!(
        old_plan_budget.exceeds_turns(11),
        "11 turns must exceed the old 10-turn budget"
    );
}

#[test]
fn block_reason_es_maps_codes_and_never_leaks_free_text() {
    assert_eq!(
        block_reason_es(
            ErrorCode::BudgetExceeded,
            Some("step exceeded turns budget: 11 > 10")
        ),
        "presupuesto excedido (turnos 11 > 10)"
    );
    assert_eq!(
        block_reason_es(
            ErrorCode::BudgetExceeded,
            Some("step exceeded token budget: 61234 > 60000")
        ),
        "presupuesto excedido (tokens 61234 > 60000)"
    );
    assert_eq!(
        block_reason_es(ErrorCode::BudgetExceeded, Some("FREE_SECRET_TEXT")),
        "presupuesto excedido"
    );
    assert_eq!(
        block_reason_es(ErrorCode::BudgetExceeded, None),
        "presupuesto excedido"
    );
    assert_eq!(block_reason_es(ErrorCode::Timeout, None), "tiempo agotado");
    assert_eq!(
        block_reason_es(ErrorCode::Timeout, Some("step timed out after 900000ms")),
        "tiempo agotado (15m)"
    );
    assert_eq!(
        block_reason_es(ErrorCode::Timeout, Some("FREE_SECRET_TEXT")),
        "tiempo agotado"
    );
    assert_eq!(
        block_reason_es(
            ErrorCode::PolicyDenied,
            Some("claude permission denied: Bash(cat /etc/secret)")
        ),
        "permiso denegado"
    );
    assert_eq!(
        block_reason_es(ErrorCode::QuotaExhausted, Some("rate limit SECRET")),
        "sin cupo del agente"
    );
    assert_eq!(
        block_reason_es(ErrorCode::AuthRequired, Some("token SECRET_123")),
        "auth_required"
    );
    assert_eq!(
        block_reason_es(ErrorCode::AdapterUnsupported, Some("model foo")),
        "adapter_unsupported"
    );
    assert_eq!(
        block_reason_es(ErrorCode::Unknown, Some("raw agent output SECRET")),
        "unknown"
    );
}
