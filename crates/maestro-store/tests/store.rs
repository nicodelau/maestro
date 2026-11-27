use std::sync::Arc;
use std::thread;

use maestro_core::{
    now_ms, AgentKind, ErrorCode, Event, EventEnvelope, EventSink, JobId, JobStatus, Profile,
    ProjectId, SessionRegistry, StepId, LOG_LINE_MAX_CHARS,
};
use rusqlite::Connection;
use tempfile::tempdir;

use maestro_store::Store;

fn proj(name: &str) -> ProjectId {
    ProjectId::new(name).unwrap()
}

fn job(name: &str) -> JobId {
    JobId::new(name).unwrap()
}

fn step(name: &str) -> StepId {
    StepId::new(name).unwrap()
}

fn env(
    profile: Profile,
    project: &ProjectId,
    job_id: Option<&JobId>,
    event: Event,
) -> EventEnvelope {
    EventEnvelope {
        seq: None,
        ts_ms: now_ms(),
        profile,
        project: project.clone(),
        job: job_id.cloned(),
        step: None,
        event,
    }
}

#[test]
fn open_creates_current_schema_and_meta_profile() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("maestro.sqlite");
    let store = Store::open(&db_path, Profile::Personal).unwrap();
    assert_eq!(store.profile(), Profile::Personal);
    drop(store);

    let conn = Connection::open(&db_path).unwrap();
    let version: String = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let profile: String = conn
        .query_row("SELECT value FROM meta WHERE key = 'profile'", [], |r| {
            r.get(0)
        })
        .unwrap();

    assert_eq!(version, "2");
    assert_eq!(profile, "personal");

    for table in ["meta", "events", "jobs", "agent_sessions"] {
        let exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [table],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(exists, 1, "missing table {table}");
    }
}

#[test]
fn open_rejects_db_of_other_profile() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("maestro.sqlite");
    let _work = Store::open(&db_path, Profile::Work).unwrap();

    let err = match Store::open(&db_path, Profile::Personal) {
        Ok(_) => panic!("expected ProfileMismatch error"),
        Err(e) => e,
    };
    assert_eq!(err.code, ErrorCode::ProfileMismatch);
}

#[test]
fn append_assigns_monotonic_seq() {
    let store = Store::open_in_memory(Profile::Personal).unwrap();
    let p = proj("maestro");

    let s1 = store
        .append(env(
            Profile::Personal,
            &p,
            None,
            Event::log_line(None, "first"),
        ))
        .unwrap();
    let s2 = store
        .append(env(
            Profile::Personal,
            &p,
            None,
            Event::log_line(None, "second"),
        ))
        .unwrap();
    let s3 = store
        .append(env(
            Profile::Personal,
            &p,
            None,
            Event::log_line(None, "third"),
        ))
        .unwrap();

    assert!(s1 >= 1);
    assert_eq!(s2, s1 + 1);
    assert_eq!(s3, s2 + 1);
}

#[test]
fn update_on_events_is_rejected() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("maestro.sqlite");
    let store = Store::open(&db_path, Profile::Work).unwrap();
    let p = proj("repo-a");
    let seq = store
        .append(env(Profile::Work, &p, None, Event::log_line(None, "hello")))
        .unwrap();
    drop(store);

    let conn = Connection::open(&db_path).unwrap();
    let res = conn.execute("UPDATE events SET kind = 'tampered' WHERE seq = ?1", [seq]);
    assert!(res.is_err());
    let msg = res.unwrap_err().to_string();
    assert!(msg.contains("append-only"), "unexpected error: {msg}");
}

#[test]
fn delete_on_events_is_rejected() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("maestro.sqlite");
    let store = Store::open(&db_path, Profile::Work).unwrap();
    let p = proj("repo-a");
    let seq = store
        .append(env(Profile::Work, &p, None, Event::log_line(None, "hello")))
        .unwrap();
    drop(store);

    let conn = Connection::open(&db_path).unwrap();
    let res = conn.execute("DELETE FROM events WHERE seq = ?1", [seq]);
    assert!(res.is_err());
    let msg = res.unwrap_err().to_string();
    assert!(msg.contains("append-only"), "unexpected error: {msg}");
}

#[test]
fn append_rejects_envelope_of_other_profile() {
    let store = Store::open_in_memory(Profile::Personal).unwrap();
    let p = proj("maestro");

    let err = store
        .append(env(
            Profile::Work,
            &p,
            None,
            Event::log_line(None, "cross-profile"),
        ))
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ProfileMismatch);

    let events = store.events_for_project(&p, 0, 100).unwrap();
    assert!(events.is_empty());
}

#[test]
fn job_status_projection_follows_events_in_same_tx() {
    let store = Store::open_in_memory(Profile::Personal).unwrap();
    let p = proj("maestro");
    let j = job("job-1");

    store.create_job(&p, &j, "minimal").unwrap();
    assert_eq!(store.job(&j).unwrap().unwrap().status, JobStatus::Queued);

    store
        .append(env(
            Profile::Personal,
            &p,
            Some(&j),
            Event::JobStatusChanged {
                from: JobStatus::Queued,
                to: JobStatus::Running,
            },
        ))
        .unwrap();
    assert_eq!(store.job(&j).unwrap().unwrap().status, JobStatus::Running);

    store
        .append(env(
            Profile::Personal,
            &p,
            Some(&j),
            Event::JobStatusChanged {
                from: JobStatus::Running,
                to: JobStatus::Verifying,
            },
        ))
        .unwrap();
    assert_eq!(store.job(&j).unwrap().unwrap().status, JobStatus::Verifying);

    store
        .append(env(
            Profile::Personal,
            &p,
            Some(&j),
            Event::JobStatusChanged {
                from: JobStatus::Verifying,
                to: JobStatus::Done,
            },
        ))
        .unwrap();
    assert_eq!(store.job(&j).unwrap().unwrap().status, JobStatus::Done);
}

#[test]
fn job_invalid_transition_is_rejected_and_not_appended() {
    let store = Store::open_in_memory(Profile::Personal).unwrap();
    let p = proj("maestro");
    let j = job("job-invalid");

    store.create_job(&p, &j, "minimal").unwrap();
    let before = store.events_for_project(&p, 0, 100).unwrap();

    // queued -> done is not in the transition table
    let err = store
        .append(env(
            Profile::Personal,
            &p,
            Some(&j),
            Event::JobStatusChanged {
                from: JobStatus::Queued,
                to: JobStatus::Done,
            },
        ))
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::WorkflowInvalid);

    assert_eq!(store.job(&j).unwrap().unwrap().status, JobStatus::Queued);
    let after = store.events_for_project(&p, 0, 100).unwrap();
    assert_eq!(after.len(), before.len());
}

#[test]
fn events_for_project_filters_project_and_after_seq() {
    let store = Store::open_in_memory(Profile::Work).unwrap();
    let p1 = proj("proj-one");
    let p2 = proj("proj-two");

    let s1 = store
        .append(env(Profile::Work, &p1, None, Event::log_line(None, "p1-a")))
        .unwrap();
    let _s2 = store
        .append(env(Profile::Work, &p2, None, Event::log_line(None, "p2-a")))
        .unwrap();
    let s3 = store
        .append(env(Profile::Work, &p1, None, Event::log_line(None, "p1-b")))
        .unwrap();
    let s4 = store
        .append(env(Profile::Work, &p1, None, Event::log_line(None, "p1-c")))
        .unwrap();

    let all_p1 = store.events_for_project(&p1, 0, 10).unwrap();
    assert_eq!(all_p1.len(), 3);
    assert_eq!(all_p1[0].seq, Some(s1));
    assert_eq!(all_p1[1].seq, Some(s3));
    assert_eq!(all_p1[2].seq, Some(s4));

    let after_s1 = store.events_for_project(&p1, s1, 10).unwrap();
    assert_eq!(after_s1.len(), 2);
    assert_eq!(after_s1[0].seq, Some(s3));
    assert_eq!(after_s1[1].seq, Some(s4));

    let limited = store.events_for_project(&p1, 0, 2).unwrap();
    assert_eq!(limited.len(), 2);
    assert_eq!(limited[1].seq, Some(s3));
}

#[test]
fn recorded_session_true_only_for_recorded_and_same_agent() {
    let store = Store::open_in_memory(Profile::Personal).unwrap();
    let p = proj("maestro");
    let j = job("job-sess");
    let st = step("spec");

    assert!(!store.is_recorded(AgentKind::Claude, "ext-123").unwrap());
    assert!(!store.is_recorded(AgentKind::Agy, "ext-123").unwrap());

    store
        .record(AgentKind::Claude, "ext-123", &p, &j, &st, "claude-opus-4-6")
        .unwrap();

    assert!(store.is_recorded(AgentKind::Claude, "ext-123").unwrap());
    assert!(!store.is_recorded(AgentKind::Agy, "ext-123").unwrap());
    assert!(!store.is_recorded(AgentKind::Claude, "other-id").unwrap());
}

#[test]
fn appends_from_threads_are_serialized_without_gaps() {
    let store = Arc::new(Store::open_in_memory(Profile::Personal).unwrap());
    let p = proj("concurrent");
    let threads = 6;
    let per_thread = 20;

    let mut handles = Vec::with_capacity(threads);
    for t in 0..threads {
        let store = Arc::clone(&store);
        let p = p.clone();
        handles.push(thread::spawn(move || {
            for i in 0..per_thread {
                store
                    .append(env(
                        Profile::Personal,
                        &p,
                        None,
                        Event::log_line(None, format!("t{t}-{i}")),
                    ))
                    .unwrap();
            }
        }));
    }

    for h in handles {
        h.join().unwrap();
    }

    let events = store
        .events_for_project(&p, 0, threads * per_thread + 10)
        .unwrap();
    assert_eq!(events.len(), threads * per_thread);
    for (idx, item) in events.iter().enumerate() {
        let expected_seq = i64::try_from(idx + 1).unwrap();
        assert_eq!(item.seq, Some(expected_seq));
    }
}

#[test]
fn append_truncates_manual_log_line_to_200_chars() {
    let store = Store::open_in_memory(Profile::Personal).unwrap();
    let p = proj("maestro");
    let raw_long = "á".repeat(LOG_LINE_MAX_CHARS + 50);

    store
        .append(env(
            Profile::Personal,
            &p,
            None,
            Event::LogLine {
                agent: None,
                text: raw_long,
            },
        ))
        .unwrap();

    let events = store.events_for_project(&p, 0, 10).unwrap();
    assert_eq!(events.len(), 1);
    match &events[0].event {
        Event::LogLine { text, .. } => assert_eq!(text.chars().count(), LOG_LINE_MAX_CHARS),
        other => panic!("expected LogLine, got {other:?}"),
    }
}

#[test]
fn approval_command_summary_kept_in_approvals_table_and_redacted_in_events() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("maestro.sqlite");
    let store = Store::open(&db_path, Profile::Personal).unwrap();
    let p = proj("maestro");
    let j = job("job-apr-redact");
    let st = step("implement");

    store.create_job(&p, &j, "ask").unwrap();
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: Profile::Personal,
            project: p.clone(),
            job: Some(j.clone()),
            step: Some(st.clone()),
            event: Event::ApprovalRequested {
                id: "job-apr-redact.implement.1".to_owned(),
                summary: "comando: cargo --version".to_owned(),
            },
        })
        .unwrap();
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: Profile::Personal,
            project: p.clone(),
            job: Some(j),
            step: Some(st),
            event: Event::ApprovalRequested {
                id: "job-apr-redact.implement.2".to_owned(),
                summary: "permiso: Bash(cargo test --workspace), Write(src/x.rs)".to_owned(),
            },
        })
        .unwrap();

    let row1 = store
        .approval("job-apr-redact.implement.1")
        .unwrap()
        .expect("approval 1");
    assert_eq!(row1.summary, "comando: cargo --version");
    let row2 = store
        .approval("job-apr-redact.implement.2")
        .unwrap()
        .expect("approval 2");
    assert_eq!(
        row2.summary,
        "permiso: Bash(cargo test --workspace), Write(src/x.rs)"
    );

    drop(store);

    let conn = Connection::open(&db_path).unwrap();
    let mut stmt = conn.prepare("SELECT payload FROM events").unwrap();
    let payloads: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert!(!payloads.is_empty());
    for payload in &payloads {
        assert!(
            !payload.contains("cargo --version"),
            "command leaked into events table: {payload}"
        );
        assert!(
            !payload.contains("cargo test --workspace"),
            "bash rule leaked into events table: {payload}"
        );
        assert!(
            !payload.contains("src/x.rs"),
            "write path leaked into events table: {payload}"
        );
    }
}

#[test]
fn step_finished_store_strips_free_text_and_keeps_structured_budget_detail() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("maestro.sqlite");
    let store = Store::open(&db_path, Profile::Work).unwrap();
    let p = proj("app-link");
    let j_free = job("job-free-text");
    let j_turns = job("job-turns");
    let st = step("plan");

    store.create_job(&p, &j_free, "ask").unwrap();
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: Profile::Work,
            project: p.clone(),
            job: Some(j_free.clone()),
            step: Some(st.clone()),
            event: Event::StepFinished {
                outcome: maestro_core::Outcome::Failure(ErrorCode::PolicyDenied),
                exit_code: Some(1),
                detail: Some("claude permission denied: Bash(cat /etc/secret)".to_owned()),
            },
        })
        .unwrap();

    store.create_job(&p, &j_turns, "ask").unwrap();
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: Profile::Work,
            project: p.clone(),
            job: Some(j_turns.clone()),
            step: Some(st),
            event: Event::StepFinished {
                outcome: maestro_core::Outcome::Failure(ErrorCode::BudgetExceeded),
                exit_code: Some(1),
                detail: Some("step exceeded turns budget: 11 > 10\nTRAILING_SECRET".to_owned()),
            },
        })
        .unwrap();

    assert_eq!(
        store.last_step_failure(&j_free).unwrap(),
        Some((ErrorCode::PolicyDenied, None))
    );
    assert_eq!(
        store.last_step_failure(&j_turns).unwrap(),
        Some((
            ErrorCode::BudgetExceeded,
            Some("step exceeded turns budget: 11 > 10".to_owned())
        ))
    );

    drop(store);
    let conn = Connection::open(&db_path).unwrap();
    let mut stmt = conn.prepare("SELECT payload FROM events").unwrap();
    let payloads: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    for payload in &payloads {
        assert!(!payload.contains("/etc/secret"), "secret leaked: {payload}");
        assert!(
            !payload.contains("TRAILING_SECRET"),
            "trailing secret leaked: {payload}"
        );
    }
}

#[test]
fn atomic_job_creation_enforces_live_workflow_without_limit_and_cancels_retry_source() {
    let store = Store::open_in_memory(Profile::Personal).unwrap();
    let p = proj("alpha");

    // Insert a live `ask` job followed by 60 terminal `ask` jobs (> LIMIT 50).
    let live_old = job("j20261127-000001-live");
    store
        .create_job_with_runner(&p, &live_old, "ask", 100)
        .unwrap();
    for i in 0..60 {
        let j = job(&format!("j20261127-010000-{i:04x}"));
        store.create_job(&p, &j, "ask").unwrap();
        store
            .append(env(
                Profile::Personal,
                &p,
                Some(&j),
                Event::JobStatusChanged {
                    from: JobStatus::Queued,
                    to: JobStatus::Running,
                },
            ))
            .unwrap();
        store
            .append(env(
                Profile::Personal,
                &p,
                Some(&j),
                Event::JobStatusChanged {
                    from: JobStatus::Running,
                    to: JobStatus::Done,
                },
            ))
            .unwrap();
    }

    assert!(store.has_live_workflow(&p, "ask").unwrap());
    let candidate = job("j20261127-020000-cand");
    let err = store
        .create_job_with_runner_atomic(&p, &candidate, "ask", 200, true, None)
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::PolicyDenied);
    assert!(store.job(&candidate).unwrap().is_none());

    // Finish the old live job, create a blocked job, and atomically retry it.
    store
        .append(env(
            Profile::Personal,
            &p,
            Some(&live_old),
            Event::JobStatusChanged {
                from: JobStatus::Queued,
                to: JobStatus::Running,
            },
        ))
        .unwrap();
    store
        .append(env(
            Profile::Personal,
            &p,
            Some(&live_old),
            Event::JobStatusChanged {
                from: JobStatus::Running,
                to: JobStatus::Blocked,
            },
        ))
        .unwrap();
    assert!(!store.has_live_workflow(&p, "ask").unwrap());

    let retry1 = job("j20261127-020001-ret1");
    store
        .create_job_with_runner_atomic(&p, &retry1, "ask", 201, true, Some(&live_old))
        .unwrap();
    assert_eq!(
        store.job(&live_old).unwrap().unwrap().status,
        JobStatus::Cancelled
    );
    assert_eq!(
        store.job(&retry1).unwrap().unwrap().status,
        JobStatus::Queued
    );

    // Second retry of `live_old` fails atomically even with single_live_for_workflow = false.
    let retry2 = job("j20261127-020002-ret2");
    let err2 = store
        .create_job_with_runner_atomic(&p, &retry2, "ask", 202, false, Some(&live_old))
        .unwrap_err();
    assert_eq!(err2.code, ErrorCode::ConfigInvalid);
    assert!(store.job(&retry2).unwrap().is_none());
}
