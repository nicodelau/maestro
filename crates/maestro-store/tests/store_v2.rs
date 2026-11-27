use maestro_core::{
    now_ms, sha256_hex, AgentKind, Control, ControlOrigin, ControlQueue, ErrorCode, Event,
    EventEnvelope, EventSink, IdempotencyLedger, IdempotencyState, JobId, JobStatus, Profile,
    ProjectId, SkipReason, StepId, StepStatus, TokenUsage,
};
use rusqlite::Connection;
use tempfile::tempdir;

use maestro_store::{ApprovalStatus, Store};

const SCHEMA_V1: &str = include_str!("../src/schema_v1.sql");

fn proj(name: &str) -> ProjectId {
    ProjectId::new(name).unwrap()
}

fn job(name: &str) -> JobId {
    JobId::new(name).unwrap()
}

fn step(name: &str) -> StepId {
    StepId::new(name).unwrap()
}

fn env_at(
    profile: Profile,
    project: &ProjectId,
    job_id: Option<&JobId>,
    step_id: Option<&StepId>,
    ts_ms: i64,
    event: Event,
) -> EventEnvelope {
    EventEnvelope {
        seq: None,
        ts_ms,
        profile,
        project: project.clone(),
        job: job_id.cloned(),
        step: step_id.cloned(),
        event,
    }
}

fn env(
    profile: Profile,
    project: &ProjectId,
    job_id: Option<&JobId>,
    step_id: Option<&StepId>,
    event: Event,
) -> EventEnvelope {
    env_at(profile, project, job_id, step_id, now_ms(), event)
}

#[test]
fn open_new_db_creates_schema_v2() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("maestro.sqlite");
    let store = Store::open(&db_path, Profile::Personal).unwrap();
    assert_eq!(store.schema_version().unwrap(), 3);
    drop(store);

    let conn = Connection::open(&db_path).unwrap();
    let version: String = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(version, "3");

    for table in [
        "meta",
        "events",
        "jobs",
        "agent_sessions",
        "job_steps",
        "approvals",
        "job_controls",
        "idempotency",
    ] {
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
fn open_v1_db_migrates_preserving_events_and_jobs() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("v1.sqlite");
    let p = proj("maestro");
    let j = job("j20261126-081500-0001");

    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(SCHEMA_V1).unwrap();
        conn.execute(
            "INSERT INTO meta (key, value) VALUES ('schema_version', '1'), ('profile', 'personal')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO jobs (job_id, project_id, workflow, status, created_ms, updated_ms)
             VALUES (?1, ?2, 'hello-e2e', 'running', 1000, 1000)",
            [j.as_str(), p.as_str()],
        )
        .unwrap();
        let payload = serde_json::to_string(&Event::JobCreated {
            workflow: "hello-e2e".to_owned(),
            ticket: None,
            repos: Vec::new(),
            cwd_repo: None,
        })
        .unwrap();
        conn.execute(
            "INSERT INTO events (ts_ms, profile, project_id, job_id, step_id, kind, payload)
             VALUES (1000, 'personal', ?1, ?2, NULL, 'job_created', ?3)",
            [p.as_str(), j.as_str(), payload.as_str()],
        )
        .unwrap();
    }

    let store = Store::open(&db_path, Profile::Personal).unwrap();
    assert_eq!(store.schema_version().unwrap(), 3);

    let job_row = store.job(&j).unwrap().unwrap();
    assert_eq!(job_row.status, JobStatus::Running);
    assert_eq!(job_row.workflow, "hello-e2e");
    assert_eq!(job_row.runner_pid, None);
    assert_eq!(job_row.heartbeat_ms, None);

    let events = store.events_for_project(&p, 0, 10).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].event,
        Event::JobCreated {
            workflow: "hello-e2e".to_owned(),
            ticket: None,
            repos: Vec::new(),
            cwd_repo: None,
        }
    );
}

#[test]
fn failed_migration_leaves_v1_intact() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("v1_conflict.sqlite");

    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(SCHEMA_V1).unwrap();
        conn.execute(
            "INSERT INTO meta (key, value) VALUES ('schema_version', '1'), ('profile', 'personal')",
            [],
        )
        .unwrap();
        conn.execute("CREATE TABLE approvals (id INTEGER PRIMARY KEY)", [])
            .unwrap();
    }

    let err = match Store::open(&db_path, Profile::Personal) {
        Ok(_) => panic!("expected migration failure due to conflicting approvals table"),
        Err(e) => e,
    };
    assert_eq!(err.code, ErrorCode::StoreError);

    let conn = Connection::open(&db_path).unwrap();
    let version: String = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(version, "1");

    let job_steps_exists: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'job_steps'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(job_steps_exists, 0);
}

#[test]
fn step_projection_follows_step_events_in_same_tx() {
    let store = Store::open_in_memory(Profile::Personal).unwrap();
    let p = proj("maestro");
    let j = job("j-steps");
    let s = step("summarize");

    store.create_job(&p, &j, "hello-e2e").unwrap();

    store
        .append(env(
            Profile::Personal,
            &p,
            Some(&j),
            Some(&s),
            Event::StepStatusChanged {
                from: StepStatus::Queued,
                to: StepStatus::Running,
            },
        ))
        .unwrap();

    store
        .append(env(
            Profile::Personal,
            &p,
            Some(&j),
            Some(&s),
            Event::AgentInit {
                agent: AgentKind::Claude,
                model: "claude-haiku-4-5".to_owned(),
                external_session_id: "sess-1".to_owned(),
                permission_mode: Some("default".to_owned()),
            },
        ))
        .unwrap();

    store
        .append(env(
            Profile::Personal,
            &p,
            Some(&j),
            Some(&s),
            Event::TokenUsage {
                agent: AgentKind::Claude,
                usage: TokenUsage {
                    input: 100,
                    output: 50,
                    total: 150,
                    ..TokenUsage::default()
                },
            },
        ))
        .unwrap();

    store
        .append(env(
            Profile::Personal,
            &p,
            Some(&j),
            Some(&s),
            Event::StepStatusChanged {
                from: StepStatus::Running,
                to: StepStatus::Done,
            },
        ))
        .unwrap();

    // Retry: done -> queued -> running increments attempt to 2
    store
        .append(env(
            Profile::Personal,
            &p,
            Some(&j),
            Some(&s),
            Event::StepStatusChanged {
                from: StepStatus::Done,
                to: StepStatus::Queued,
            },
        ))
        .unwrap();
    store
        .append(env(
            Profile::Personal,
            &p,
            Some(&j),
            Some(&s),
            Event::StepStatusChanged {
                from: StepStatus::Queued,
                to: StepStatus::Running,
            },
        ))
        .unwrap();

    let rows = store.step_rows(&j).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].step, s);
    assert_eq!(rows[0].status, StepStatus::Running);
    assert!(!rows[0].skipped);
    assert_eq!(rows[0].attempt, 2);
    assert_eq!(rows[0].agent, Some(AgentKind::Claude));
    assert_eq!(rows[0].model.as_deref(), Some("claude-haiku-4-5"));
    assert_eq!(rows[0].tokens_total, 150);
}

#[test]
fn invalid_step_transition_rejected_and_not_appended() {
    let store = Store::open_in_memory(Profile::Personal).unwrap();
    let p = proj("maestro");
    let j = job("j-step-invalid");
    let s = step("spec");

    store.create_job(&p, &j, "hello-e2e").unwrap();
    let before = store.events_for_project(&p, 0, 100).unwrap();

    let err = store
        .append(env(
            Profile::Personal,
            &p,
            Some(&j),
            Some(&s),
            Event::StepStatusChanged {
                from: StepStatus::Queued,
                to: StepStatus::Done,
            },
        ))
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::WorkflowInvalid);

    assert!(store.step_rows(&j).unwrap().is_empty());
    let after = store.events_for_project(&p, 0, 100).unwrap();
    assert_eq!(after.len(), before.len());
}

#[test]
fn step_skipped_sets_flag_keeps_status() {
    let store = Store::open_in_memory(Profile::Personal).unwrap();
    let p = proj("maestro");
    let j = job("j-skip");
    let s = step("optional-step");

    store.create_job(&p, &j, "wf").unwrap();
    store
        .append(env(
            Profile::Personal,
            &p,
            Some(&j),
            Some(&s),
            Event::StepSkipped {
                reason: SkipReason::WhenFalse,
            },
        ))
        .unwrap();

    let rows = store.step_rows(&j).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, StepStatus::Queued);
    assert!(rows[0].skipped);
    assert_eq!(rows[0].attempt, 0);
}

#[test]
fn approval_requested_pending_and_first_resolution_wins() {
    let store = Store::open_in_memory(Profile::Personal).unwrap();
    let p = proj("maestro");
    let j = job("j-appr");
    let s = step("approve-implement");
    let aid = format!("{j}.{s}.1");

    store.create_job(&p, &j, "hello-e2e").unwrap();
    store
        .append(env(
            Profile::Personal,
            &p,
            Some(&j),
            Some(&s),
            Event::ApprovalRequested {
                id: aid.clone(),
                summary: "agy writes hello.txt".to_owned(),
            },
        ))
        .unwrap();

    let row = store.approval(&aid).unwrap().unwrap();
    assert_eq!(row.status, ApprovalStatus::Pending);
    assert_eq!(row.resolved_ms, None);

    store
        .append(env(
            Profile::Personal,
            &p,
            Some(&j),
            Some(&s),
            Event::ApprovalResolved {
                id: aid.clone(),
                approved: true,
            },
        ))
        .unwrap();

    let row = store.approval(&aid).unwrap().unwrap();
    assert_eq!(row.status, ApprovalStatus::Approved);
    assert!(row.resolved_ms.is_some());

    let before = store.events_for_project(&p, 0, 100).unwrap();
    let err = store
        .append(env(
            Profile::Personal,
            &p,
            Some(&j),
            Some(&s),
            Event::ApprovalResolved {
                id: aid.clone(),
                approved: false,
            },
        ))
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::PolicyDenied);

    let after = store.events_for_project(&p, 0, 100).unwrap();
    assert_eq!(after.len(), before.len());
    assert_eq!(
        store.approval(&aid).unwrap().unwrap().status,
        ApprovalStatus::Approved
    );
}

#[test]
fn controls_enqueue_pending_consume_once() {
    let store = Store::open_in_memory(Profile::Personal).unwrap();
    let p = proj("maestro");
    let j = job("j-ctrl");

    store.create_job(&p, &j, "wf").unwrap();
    let cid = store
        .enqueue(&j, Control::Cancel, ControlOrigin::Tui)
        .unwrap();

    let pending = store.pending(&j).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, cid);
    assert_eq!(pending[0].control, Control::Cancel);
    assert_eq!(pending[0].origin, ControlOrigin::Tui);

    store.consume(cid).unwrap();
    assert!(store.pending(&j).unwrap().is_empty());
}

#[test]
fn controls_rejected_for_unknown_or_terminal_job() {
    let store = Store::open_in_memory(Profile::Personal).unwrap();
    let p = proj("maestro");
    let unknown = job("j-unknown");
    let done_job = job("j-done");

    let err = store
        .enqueue(&unknown, Control::Cancel, ControlOrigin::Cli)
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ConfigInvalid);

    store.create_job(&p, &done_job, "wf").unwrap();
    store
        .append(env(
            Profile::Personal,
            &p,
            Some(&done_job),
            None,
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
            Some(&done_job),
            None,
            Event::JobStatusChanged {
                from: JobStatus::Running,
                to: JobStatus::Done,
            },
        ))
        .unwrap();

    let err = store
        .enqueue(&done_job, Control::Cancel, ControlOrigin::Cli)
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ConfigInvalid);
}

#[test]
fn approve_control_rejected_when_not_pending() {
    let store = Store::open_in_memory(Profile::Personal).unwrap();
    let p = proj("maestro");
    let j = job("j-appr-ctrl");
    let s = step("approve");
    let aid = format!("{j}.{s}.1");

    store.create_job(&p, &j, "wf").unwrap();

    // Unknown approval -> POLICY_DENIED
    let err = store
        .enqueue(
            &j,
            Control::Approve {
                approval_id: aid.clone(),
            },
            ControlOrigin::Cli,
        )
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::PolicyDenied);

    store
        .append(env(
            Profile::Personal,
            &p,
            Some(&j),
            Some(&s),
            Event::ApprovalRequested {
                id: aid.clone(),
                summary: "confirm".to_owned(),
            },
        ))
        .unwrap();
    store
        .append(env(
            Profile::Personal,
            &p,
            Some(&j),
            Some(&s),
            Event::ApprovalResolved {
                id: aid.clone(),
                approved: false,
            },
        ))
        .unwrap();

    let err = store
        .enqueue(
            &j,
            Control::Approve { approval_id: aid },
            ControlOrigin::Cli,
        )
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::PolicyDenied);
}

#[test]
fn idempotency_fresh_done_uncertain_and_restart() {
    let store = Store::open_in_memory(Profile::Personal).unwrap();
    let p = proj("maestro");
    let j1 = job("j-idem-1");
    let j2 = job("j-idem-2");
    let j3 = job("j-idem-3");
    let s = step("deploy");
    let key = "deploy-v1";

    assert_eq!(
        store.begin(&p, key, &j1, &s).unwrap(),
        IdempotencyState::Fresh
    );
    assert_eq!(
        store.begin(&p, key, &j2, &s).unwrap(),
        IdempotencyState::Uncertain
    );

    store.restart(&p, key, &j2, &s).unwrap();
    assert_eq!(
        store.begin(&p, key, &j3, &s).unwrap(),
        IdempotencyState::Uncertain
    );
    assert_eq!(
        store.begin(&p, key, &j2, &s).unwrap(),
        IdempotencyState::Fresh
    );

    store.complete(&p, key).unwrap();
    assert_eq!(
        store.begin(&p, key, &j2, &s).unwrap(),
        IdempotencyState::AlreadyDone
    );
}

#[test]
fn idempotency_started_same_job_is_fresh() {
    let store = Store::open_in_memory(Profile::Personal).unwrap();
    let p = proj("maestro");
    let j1 = job("j-same-1");
    let j2 = job("j-same-2");
    let s = step("verify");
    let key = "verify-step-key";

    // First begin for j1 -> Fresh; retry within the SAME job j1 -> still Fresh (no spurious approval).
    assert_eq!(
        store.begin(&p, key, &j1, &s).unwrap(),
        IdempotencyState::Fresh
    );
    assert_eq!(
        store.begin(&p, key, &j1, &s).unwrap(),
        IdempotencyState::Fresh
    );

    // Different job j2 sees Uncertain while j1's started row exists.
    assert_eq!(
        store.begin(&p, key, &j2, &s).unwrap(),
        IdempotencyState::Uncertain
    );

    // Wrong job j2 cannot clear j1's started row.
    store.abort(&p, key, &j2).unwrap();
    assert_eq!(
        store.begin(&p, key, &j2, &s).unwrap(),
        IdempotencyState::Uncertain
    );

    // When j1 fails cleanly and aborts its started row, j2 sees Fresh.
    store.abort(&p, key, &j1).unwrap();
    assert_eq!(
        store.begin(&p, key, &j2, &s).unwrap(),
        IdempotencyState::Fresh
    );

    // Once completed, abort must never clear a done row.
    store.complete(&p, key).unwrap();
    store.abort(&p, key, &j2).unwrap();
    assert_eq!(
        store.begin(&p, key, &j2, &s).unwrap(),
        IdempotencyState::AlreadyDone
    );
}

#[test]
fn job_created_event_inserts_row_idempotently_without_duplicate() {
    let store = Store::open_in_memory(Profile::Personal).unwrap();
    let p = proj("maestro");
    let j1 = job("j-append-created");
    let j2 = job("j-runner-created");

    // 1. Appending Event::JobCreated directly creates the jobs row so status transitions succeed.
    let seq1 = store
        .append(env(
            Profile::Personal,
            &p,
            Some(&j1),
            None,
            Event::JobCreated {
                workflow: "hello-e2e".to_owned(),
                ticket: None,
                repos: Vec::new(),
                cwd_repo: None,
            },
        ))
        .unwrap();
    assert_eq!(store.job(&j1).unwrap().unwrap().status, JobStatus::Queued);

    // Re-appending JobCreated for the same job is idempotent and does not duplicate the event.
    let seq1_dup = store
        .append(env(
            Profile::Personal,
            &p,
            Some(&j1),
            None,
            Event::JobCreated {
                workflow: "hello-e2e".to_owned(),
                ticket: None,
                repos: Vec::new(),
                cwd_repo: None,
            },
        ))
        .unwrap();
    assert_eq!(seq1_dup, seq1);

    // 2. After create_job_with_runner, appending JobCreated preserves runner_pid/heartbeat and does not duplicate.
    store
        .create_job_with_runner(&p, &j2, "hello-e2e", 4242)
        .unwrap();
    let before_count = store
        .events_for_project(&p, 0, 100)
        .unwrap()
        .iter()
        .filter(|e| e.job.as_ref() == Some(&j2) && matches!(e.event, Event::JobCreated { .. }))
        .count();
    assert_eq!(before_count, 1);

    store
        .append(env(
            Profile::Personal,
            &p,
            Some(&j2),
            None,
            Event::JobCreated {
                workflow: "hello-e2e".to_owned(),
                ticket: None,
                repos: Vec::new(),
                cwd_repo: None,
            },
        ))
        .unwrap();

    let row2 = store.job(&j2).unwrap().unwrap();
    assert_eq!(row2.runner_pid, Some(4242));
    assert!(row2.heartbeat_ms.is_some());

    let after_count = store
        .events_for_project(&p, 0, 100)
        .unwrap()
        .iter()
        .filter(|e| e.job.as_ref() == Some(&j2) && matches!(e.event, Event::JobCreated { .. }))
        .count();
    assert_eq!(after_count, 1);
}

#[test]
fn idempotency_scoped_by_project_stores_only_hash() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("idem.sqlite");
    let store = Store::open(&db_path, Profile::Work).unwrap();
    let p1 = proj("proj-a");
    let p2 = proj("proj-b");
    let j = job("j-idem");
    let s = step("run");
    let secret_key = "raw-secret-idempotency-key-42";

    assert_eq!(
        store.begin(&p1, secret_key, &j, &s).unwrap(),
        IdempotencyState::Fresh
    );
    store.complete(&p1, secret_key).unwrap();

    // Same key in another project is Fresh
    assert_eq!(
        store.begin(&p2, secret_key, &j, &s).unwrap(),
        IdempotencyState::Fresh
    );
    drop(store);

    let conn = Connection::open(&db_path).unwrap();
    let raw_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM idempotency WHERE key_sha256 = ?1",
            [secret_key],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(raw_count, 0);

    let expected_hash = sha256_hex(secret_key);
    let hash_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM idempotency WHERE key_sha256 = ?1",
            [expected_hash.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(hash_count, 2);
}

#[test]
fn heartbeat_updates_runner_columns_without_event() {
    let store = Store::open_in_memory(Profile::Personal).unwrap();
    let p = proj("maestro");
    let j = job("j-hb");

    store.create_job_with_runner(&p, &j, "wf", 1234).unwrap();
    let events_before = store.events_for_project(&p, 0, 100).unwrap();

    store.heartbeat(&j, 5678).unwrap();

    let row = store.job(&j).unwrap().unwrap();
    assert_eq!(row.runner_pid, Some(5678));
    assert!(row.heartbeat_ms.is_some());

    let events_after = store.events_for_project(&p, 0, 100).unwrap();
    assert_eq!(events_after.len(), events_before.len());
}

#[test]
fn stale_jobs_only_live_states_with_old_heartbeat() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("stale.sqlite");
    let store = Store::open(&db_path, Profile::Personal).unwrap();
    let p = proj("maestro");
    let j_stale = job("j-stale");
    let j_fresh = job("j-fresh");
    let j_done = job("j-done");

    store
        .create_job_with_runner(&p, &j_stale, "wf", 100)
        .unwrap();
    store
        .create_job_with_runner(&p, &j_fresh, "wf", 101)
        .unwrap();
    store
        .create_job_with_runner(&p, &j_done, "wf", 102)
        .unwrap();

    store
        .append(env(
            Profile::Personal,
            &p,
            Some(&j_done),
            None,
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
            Some(&j_done),
            None,
            Event::JobStatusChanged {
                from: JobStatus::Running,
                to: JobStatus::Done,
            },
        ))
        .unwrap();
    drop(store);

    let now = 1_000_000_i64;
    let conn = Connection::open(&db_path).unwrap();
    conn.execute(
        "UPDATE jobs SET heartbeat_ms = ?1 WHERE job_id IN (?2, ?3)",
        rusqlite::params![now - 60_000, j_stale.as_str(), j_done.as_str()],
    )
    .unwrap();
    conn.execute(
        "UPDATE jobs SET heartbeat_ms = ?1 WHERE job_id = ?2",
        rusqlite::params![now - 5_000, j_fresh.as_str()],
    )
    .unwrap();
    drop(conn);

    let store = Store::open(&db_path, Profile::Personal).unwrap();
    let stale = store.stale_jobs(now, 30_000).unwrap();
    assert_eq!(stale.len(), 1);
    assert_eq!(stale[0].job, j_stale);
}

#[test]
fn jobs_and_pending_approvals_filter_by_project() {
    let store = Store::open_in_memory(Profile::Personal).unwrap();
    let p1 = proj("proj-1");
    let p2 = proj("proj-2");
    let j1 = job("j-1");
    let j2 = job("j-2");
    let s = step("gate");

    store.create_job(&p1, &j1, "wf1").unwrap();
    store.create_job(&p2, &j2, "wf2").unwrap();

    store
        .append(env(
            Profile::Personal,
            &p1,
            Some(&j1),
            Some(&s),
            Event::ApprovalRequested {
                id: format!("{j1}.{s}.1"),
                summary: "p1 pending".to_owned(),
            },
        ))
        .unwrap();
    store
        .append(env(
            Profile::Personal,
            &p2,
            Some(&j2),
            Some(&s),
            Event::ApprovalRequested {
                id: format!("{j2}.{s}.1"),
                summary: "p2 pending".to_owned(),
            },
        ))
        .unwrap();

    assert_eq!(store.jobs(None, 10).unwrap().len(), 2);
    let p1_jobs = store.jobs(Some(&p1), 10).unwrap();
    assert_eq!(p1_jobs.len(), 1);
    assert_eq!(p1_jobs[0].job, j1);

    assert_eq!(store.pending_approvals(None).unwrap().len(), 2);
    let p2_apprs = store.pending_approvals(Some(&p2)).unwrap();
    assert_eq!(p2_apprs.len(), 1);
    assert_eq!(p2_apprs[0].job, j2);
}

#[test]
fn token_usage_and_agent_init_for_unknown_job_append_without_projection() {
    let store = Store::open_in_memory(Profile::Personal).unwrap();
    let p = proj("maestro");
    let j = job("j-unknown-telemetry");
    let s = step("run");

    let seq_init = store
        .append(env(
            Profile::Personal,
            &p,
            Some(&j),
            Some(&s),
            Event::AgentInit {
                agent: AgentKind::Claude,
                model: "claude-haiku-4-5".to_owned(),
                external_session_id: "sess-unknown".to_owned(),
                permission_mode: Some("default".to_owned()),
            },
        ))
        .unwrap();

    let seq_usage = store
        .append(env(
            Profile::Personal,
            &p,
            Some(&j),
            Some(&s),
            Event::TokenUsage {
                agent: AgentKind::Claude,
                usage: TokenUsage {
                    input: 40,
                    output: 20,
                    total: 60,
                    ..TokenUsage::default()
                },
            },
        ))
        .unwrap();

    assert!(seq_usage > seq_init);

    let events = store.events_for_project(&p, 0, 10).unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].seq, Some(seq_init));
    assert_eq!(events[0].job.as_ref(), Some(&j));
    assert_eq!(events[0].step.as_ref(), Some(&s));
    assert_eq!(
        events[0].event,
        Event::AgentInit {
            agent: AgentKind::Claude,
            model: "claude-haiku-4-5".to_owned(),
            external_session_id: "sess-unknown".to_owned(),
            permission_mode: Some("default".to_owned()),
        }
    );
    assert_eq!(events[1].seq, Some(seq_usage));
    assert_eq!(events[1].job.as_ref(), Some(&j));
    assert_eq!(events[1].step.as_ref(), Some(&s));
    assert_eq!(
        events[1].event,
        Event::TokenUsage {
            agent: AgentKind::Claude,
            usage: TokenUsage {
                input: 40,
                output: 20,
                total: 60,
                ..TokenUsage::default()
            },
        }
    );

    assert!(store.step_rows(&j).unwrap().is_empty());
    assert!(store.job(&j).unwrap().is_none());
}
