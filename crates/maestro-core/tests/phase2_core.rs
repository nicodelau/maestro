use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use maestro_core::{
    approval_id, countable_tokens, job_transition, sha256_hex, step_transition, AgentKind,
    Allowlist, BudgetParts, ErrorCode, Event, EventEnvelope, ExitStatusInfo, JobId, JobStatus,
    NotifyEvent, NotifyKind, Outcome, Profile, ProfileGuard, ProjectId, QuotaSnapshot,
    RedactedArgv, ResumeRequest, RoleRequest, SkipReason, StepBudget, StepId, StepStatus,
    TokenUsage,
};

#[test]
fn phase2_events_roundtrip_json() {
    let project = ProjectId::new("maestro").expect("project id");
    let job = JobId::new("j20261126-081500-3fa9").expect("job id");
    let step = StepId::new("implement").expect("step id");

    let events = [
        Event::StepSkipped {
            reason: SkipReason::WhenFalse,
        },
        Event::StepSkipped {
            reason: SkipReason::Idempotent,
        },
        Event::PermissionDenied {
            agent: AgentKind::Claude,
            tools: vec!["Bash(cargo test:*)".to_owned(), "Write".to_owned()],
        },
        Event::FallbackTriggered {
            from: AgentKind::Claude,
            from_model: "opus".to_owned(),
            to: AgentKind::Agy,
            to_model: "gemini-4-neon-xhigh".to_owned(),
            code: ErrorCode::QuotaExhausted,
        },
        Event::NotificationSent {
            kind: NotifyKind::Fallback,
            delivered: true,
        },
        Event::NotificationSent {
            kind: NotifyKind::JobBlocked,
            delivered: false,
        },
        Event::ArtifactWritten {
            rel_path: "summary.md".to_owned(),
            sha256: sha256_hex("hello"),
            bytes: 5,
        },
    ];

    for (idx, event) in events.into_iter().enumerate() {
        let expected_kind = event.kind();
        let envelope = EventEnvelope {
            seq: Some(i64::try_from(idx + 1).expect("seq fits i64")),
            ts_ms: 1_795_680_900_000 + i64::try_from(idx).expect("idx fits i64"),
            profile: Profile::Personal,
            project: project.clone(),
            job: Some(job.clone()),
            step: Some(step.clone()),
            event,
        };

        let json = serde_json::to_string(&envelope).expect("serialize phase2 EventEnvelope");
        let raw: serde_json::Value =
            serde_json::from_str(&json).expect("parse phase2 EventEnvelope as Value");
        assert_eq!(raw["event"]["kind"], expected_kind);

        let decoded: EventEnvelope =
            serde_json::from_str(&json).expect("deserialize phase2 EventEnvelope");
        assert_eq!(decoded, envelope);
    }

    let skipped_json = serde_json::to_value(Event::StepSkipped {
        reason: SkipReason::WhenFalse,
    })
    .expect("serialize StepSkipped");
    assert_eq!(skipped_json["kind"], "step_skipped");
    assert_eq!(skipped_json["reason"], "when_false");

    let notif_json = serde_json::to_value(Event::NotificationSent {
        kind: NotifyKind::WaitingApproval,
        delivered: true,
    })
    .expect("serialize NotificationSent");
    assert_eq!(notif_json["kind"], "notification_sent");
    assert_eq!(notif_json["notify_kind"], "waiting_approval");
    assert_eq!(notif_json["delivered"], true);
}

#[test]
fn event_kinds_unique_snake_case() {
    let all_events = [
        Event::JobCreated {
            workflow: "hello-e2e".to_owned(),
            ticket: None,
            repos: Vec::new(),
            cwd_repo: None,
        },
        Event::JobStatusChanged {
            from: JobStatus::Queued,
            to: JobStatus::Running,
        },
        Event::StepStatusChanged {
            from: StepStatus::Queued,
            to: StepStatus::Running,
        },
        Event::ProcessSpawned {
            agent: AgentKind::Claude,
            pid: 100,
            pgid: 100,
            argv: RedactedArgv::new(&["claude".to_owned()], None, None),
        },
        Event::ProcessExited {
            pid: 100,
            exit: ExitStatusInfo::exited(0),
        },
        Event::AgentInit {
            agent: AgentKind::Claude,
            model: "haiku".to_owned(),
            external_session_id: "sess-1".to_owned(),
            permission_mode: Some("default".to_owned()),
        },
        Event::log_line(None, "ok"),
        Event::TokenUsage {
            agent: AgentKind::Claude,
            usage: TokenUsage::default(),
        },
        Event::QuotaObserved {
            agent: AgentKind::Claude,
            quota: QuotaSnapshot::default(),
        },
        Event::ApprovalRequested {
            id: "j1.approve.1".to_owned(),
            summary: "approve action".to_owned(),
        },
        Event::ApprovalResolved {
            id: "j1.approve.1".to_owned(),
            approved: true,
        },
        Event::StepFinished {
            outcome: Outcome::Success,
            exit_code: Some(0),
        },
        Event::Warning {
            code: ErrorCode::Network,
            message: "ntfy failed".to_owned(),
        },
        Event::StepSkipped {
            reason: SkipReason::Idempotent,
        },
        Event::PermissionDenied {
            agent: AgentKind::Agy,
            tools: vec!["run_command".to_owned()],
        },
        Event::FallbackTriggered {
            from: AgentKind::Claude,
            from_model: "opus".to_owned(),
            to: AgentKind::Agy,
            to_model: "gemini-4-neon-xhigh".to_owned(),
            code: ErrorCode::QuotaExhausted,
        },
        Event::NotificationSent {
            kind: NotifyKind::JobDone,
            delivered: true,
        },
        Event::ArtifactWritten {
            rel_path: "status.txt".to_owned(),
            sha256: sha256_hex("clean"),
            bytes: 5,
        },
    ];

    let mut seen = BTreeSet::new();
    for ev in &all_events {
        let kind = ev.kind();
        assert!(!kind.is_empty());
        assert!(!kind.starts_with('_') && !kind.ends_with('_'));
        assert!(!kind.contains("__"));
        assert!(
            kind.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
            "event kind '{kind}' must be snake_case"
        );
        assert!(seen.insert(kind), "duplicate event kind '{kind}'");

        let val = serde_json::to_value(ev).expect("serialize event");
        assert_eq!(val["kind"].as_str(), Some(kind));
    }
    assert_eq!(seen.len(), 18);
}

#[test]
fn step_transition_allows_done_to_queued_job_does_not() {
    use JobStatus::*;

    let job_allowed = [
        (Queued, Running),
        (Running, WaitingApproval),
        (Running, Verifying),
        (Running, Done),
        (Running, Blocked),
        (Running, Cancelled),
        (WaitingApproval, Running),
        (WaitingApproval, Blocked),
        (WaitingApproval, Cancelled),
        (Verifying, Done),
        (Verifying, Blocked),
        (Verifying, Running),
        (Blocked, Queued),
        (Blocked, Cancelled),
    ];

    let all = [
        Queued,
        Running,
        WaitingApproval,
        Verifying,
        Done,
        Blocked,
        Cancelled,
    ];

    for from in all {
        for to in all {
            let expected_job = job_allowed.contains(&(from, to));
            let expected_step = expected_job || (from == Done && to == Queued);

            let job_res = job_transition(from, to);
            assert_eq!(
                job_res.is_ok(),
                expected_job,
                "job_transition({from} -> {to})"
            );
            if let Err(err) = job_res {
                assert_eq!(err.code, ErrorCode::WorkflowInvalid);
            }

            let step_res = step_transition(from, to);
            assert_eq!(
                step_res.is_ok(),
                expected_step,
                "step_transition({from} -> {to})"
            );
            if let Err(err) = step_res {
                assert_eq!(err.code, ErrorCode::WorkflowInvalid);
            }
        }
    }

    assert_eq!(
        job_transition(Done, Queued)
            .expect_err("job done -> queued must fail")
            .code,
        ErrorCode::WorkflowInvalid
    );
    assert_eq!(
        step_transition(Done, Queued).expect("step done -> queued allowed for retry"),
        Queued
    );
}

#[test]
fn step_budget_resolve_step_over_defaults_minutes_30() {
    let empty = StepBudget::resolve(BudgetParts::default(), BudgetParts::default());
    assert_eq!(
        empty,
        StepBudget {
            tokens: None,
            turns: None,
            minutes: 30,
        }
    );

    let defaults = BudgetParts {
        tokens: Some(80_000),
        turns: Some(5),
        minutes: Some(15),
    };
    let from_defaults = StepBudget::resolve(BudgetParts::default(), defaults);
    assert_eq!(
        from_defaults,
        StepBudget {
            tokens: Some(80_000),
            turns: Some(5),
            minutes: 15,
        }
    );

    let step = BudgetParts {
        tokens: Some(20_000),
        turns: None,
        minutes: Some(4),
    };
    let merged = StepBudget::resolve(step, defaults);
    assert_eq!(
        merged,
        StepBudget {
            tokens: Some(20_000),
            turns: Some(5),
            minutes: 4,
        }
    );

    let usage = TokenUsage {
        input: 5_000,
        output: 2_000,
        cache_read: 40_000,
        cache_creation: 3_000,
        thinking: 0,
        total: 50_000,
    };
    assert_eq!(countable_tokens(&usage), 10_000);
    assert!(!merged.exceeds_tokens(&usage));
    let tight = StepBudget {
        tokens: Some(9_999),
        turns: Some(2),
        minutes: 30,
    };
    assert!(tight.exceeds_tokens(&usage));
    assert!(!merged.exceeds_turns(5));
    assert!(merged.exceeds_turns(6));
}

#[test]
fn notify_kind_priority_mapping() {
    let expected = [
        (NotifyKind::Fallback, "high"),
        (NotifyKind::WaitingApproval, "high"),
        (NotifyKind::JobBlocked, "high"),
        (NotifyKind::JobDone, "low"),
        (NotifyKind::Test, "default"),
    ];
    assert_eq!(expected.len(), NotifyKind::ALL.len());
    for (kind, prio) in expected {
        assert_eq!(kind.priority(), prio);
    }

    let ev = NotifyEvent {
        kind: NotifyKind::WaitingApproval,
        profile: Profile::Work,
        project: ProjectId::new("svc-api").expect("project"),
        workflow: "ticket-to-pr".to_owned(),
        job: JobId::new("j20261126-081500-3fa9").expect("job"),
        step: Some(StepId::new("approve-pr").expect("step")),
        code: None,
        approval_id: Some("j20261126-081500-3fa9.approve-pr.1".to_owned()),
        tokens_total: None,
        ticket: Some("PROJ-123".to_owned()),
    };
    let json = serde_json::to_string(&ev).expect("serialize NotifyEvent");
    let decoded: NotifyEvent = serde_json::from_str(&json).expect("deserialize NotifyEvent");
    assert_eq!(decoded, ev);

    // Legacy NotifyEvent JSON without `ticket` deserializes with `ticket: None`.
    let legacy_json = r#"{"kind":"job_done","profile":"personal","project":"maestro","workflow":"ask","job":"j20261126-081500-3fa9","step":null,"code":null,"approval_id":null,"tokens_total":42}"#;
    let legacy_decoded: NotifyEvent =
        serde_json::from_str(legacy_json).expect("deserialize legacy NotifyEvent");
    assert_eq!(legacy_decoded.ticket, None);
}

#[test]
fn role_request_debug_redacts_prompt() {
    let secret_prompt = "CONFIDENTIAL prompt instructions must never appear in Debug output";
    let job = JobId::new("j20261126-081500-3fa9").expect("job");
    let step = StepId::new("summarize").expect("step");

    let req = RoleRequest {
        project: ProjectId::new("maestro").expect("project"),
        workflow: "hello-e2e".to_owned(),
        job: job.clone(),
        step: step.clone(),
        role: "summarize".to_owned(),
        attempt: 1,
        prompt: secret_prompt.to_owned(),
        mcp: vec!["context7".to_owned()],
        budget: StepBudget::default(),
        cwd: PathBuf::from("/tmp/repo"),
        repos: Vec::new(),
        checkpoint: PathBuf::from("/tmp/repo/.maestro/j/checkpoints/summarize-1.json"),
        resume: Some(ResumeRequest {
            agent: AgentKind::Claude,
            external_id: "sess-abc".to_owned(),
        }),
        extra_allowed_tools: vec!["Read".to_owned()],
    };

    let formatted = format!("{req:?}");
    let expected_marker = format!("<prompt sha256:{}>", sha256_hex(secret_prompt));
    assert!(!formatted.contains(secret_prompt));
    assert!(formatted.contains(&expected_marker));
    assert!(formatted.contains("summarize"));
    assert_eq!(
        approval_id(&job, &step, 1),
        "j20261126-081500-3fa9.summarize.1"
    );
}

#[test]
fn job_id_generate_is_valid_and_sortable() {
    // 2026-11-26T08:15:00Z = 1_795_680_900_000 ms
    let t1 = 1_795_680_900_000i64;
    let t2 = 1_795_680_901_000i64;

    let id1 = JobId::generate(t1);
    let id2 = JobId::generate(t2);

    assert!(id1.as_str().starts_with("j20261126-081500-"));
    assert_eq!(id1.as_str().len(), 21);
    let hex_suffix = &id1.as_str()[17..];
    for b in hex_suffix.bytes() {
        assert!(matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    }
    assert!(JobId::new(id1.as_str()).is_ok());
    assert!(JobId::new(id2.as_str()).is_ok());
    assert!(id1 < id2, "expected {id1} < {id2}");

    // Leap day check: 2024-02-29T23:59:59Z
    let leap = JobId::generate(1_709_251_199_000);
    assert!(leap.as_str().starts_with("j20240229-235959-"));
    assert!(JobId::new(leap.as_str()).is_ok());

    // Epoch and negative clamping
    let epoch = JobId::generate(0);
    assert!(epoch.as_str().starts_with("j19700101-000000-"));
    let neg = JobId::generate(-5_000);
    assert!(neg.as_str().starts_with("j19700101-000000-"));
}

#[test]
fn allowlists_allow_test_and_still_deny_tmux() {
    let profiles_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../profiles");

    for (dir_name, profile) in [("work", Profile::Work), ("personal", Profile::Personal)] {
        let path = profiles_root.join(dir_name).join("allowlist.toml");
        let raw = fs::read_to_string(&path).expect("read allowlist.toml");
        let allowlist = Allowlist::from_toml(&raw).expect("parse allowlist.toml");
        assert!(allowlist.binaries.iter().any(|b| b == "test"));

        let guard = ProfileGuard::new(profile, allowlist).expect("ProfileGuard::new");
        guard.check_binary("test").expect("test must be allowed");
        guard
            .check_binary("/usr/bin/test")
            .expect("/usr/bin/test must be allowed");

        for denied in ["tmux", "/usr/bin/tmux", "TMUX"] {
            let err = guard
                .check_binary(denied)
                .expect_err("tmux must always be denied");
            assert_eq!(err.code, ErrorCode::PolicyDenied);
        }
    }
}
