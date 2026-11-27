use std::path::PathBuf;
use std::sync::{Arc, Barrier};
use std::thread;

use maestro_core::{
    now_ms, ErrorCode, Event, EventEnvelope, EventSink, JobId, JobStatus, Profile, ProjectId,
};
use rusqlite::Connection;
use tempfile::tempdir;

use maestro_store::Store;

const SCHEMA_V1: &str = include_str!("../src/schema_v1.sql");
const SCHEMA_V2: &str = include_str!("../src/schema_v2.sql");

fn proj(name: &str) -> ProjectId {
    ProjectId::new(name).expect("project id")
}

fn job(name: &str) -> JobId {
    JobId::new(name).expect("job id")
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
fn migrate_v1_to_v2_to_v3_and_v2_to_v3_idempotently() {
    let dir = tempdir().expect("tempdir");

    // 1. v1 -> v2 -> v3
    let v1_path = dir.path().join("v1.sqlite");
    {
        let conn = Connection::open(&v1_path).expect("open v1");
        conn.execute_batch(SCHEMA_V1).expect("v1 schema");
        conn.execute(
            "INSERT INTO meta (key, value) VALUES ('schema_version', '1'), ('profile', 'work')",
            [],
        )
        .expect("meta");
    }
    let store_v1 = Store::open(&v1_path, Profile::Work).expect("migrate v1->v3");
    assert_eq!(store_v1.schema_version().expect("version"), 3);
    drop(store_v1);
    // Re-opening v3 is idempotent
    let store_v1_again = Store::open(&v1_path, Profile::Work).expect("reopen v3");
    assert_eq!(store_v1_again.schema_version().expect("version"), 3);

    // 2. v2 -> v3 preserving existing job
    let v2_path = dir.path().join("v2.sqlite");
    let p = proj("tienda");
    let j = job("j-legacy-v2");
    {
        let conn = Connection::open(&v2_path).expect("open v2");
        conn.execute_batch(SCHEMA_V1).expect("v1");
        conn.execute(
            "INSERT INTO meta (key, value) VALUES ('schema_version', '1'), ('profile', 'work')",
            [],
        )
        .expect("meta");
        conn.execute_batch(SCHEMA_V2).expect("v2");
        conn.execute(
            "INSERT INTO jobs (job_id, project_id, workflow, status, created_ms, updated_ms)
             VALUES (?1, ?2, 'ask', 'done', 1000, 2000)",
            [j.as_str(), p.as_str()],
        )
        .expect("insert v2 job");
    }
    let store_v2 = Store::open(&v2_path, Profile::Work).expect("migrate v2->v3");
    assert_eq!(store_v2.schema_version().expect("version"), 3);
    let row = store_v2.job(&j).expect("query").expect("job exists");
    assert_eq!(row.ticket_key, None);
    assert!(row.repos.is_empty());
    assert_eq!(row.cwd_repo, None);
}

#[test]
fn disjoint_repos_run_concurrently_and_overlapping_repo_rejected_across_projects() {
    let store = Store::open_in_memory(Profile::Work).expect("store");
    let p1 = proj("tienda");
    let p2 = proj("otra-tienda");
    let j1 = job("j-back-1");
    let j2 = job("j-front-1");
    let j3 = job("j-conflict-same-proj");
    let j4 = job("j-conflict-other-proj");

    let back = ("back".to_owned(), PathBuf::from("/repos/tienda-api"));
    let front = ("front".to_owned(), PathBuf::from("/repos/tienda-web"));

    // Criterion 48: disjoint repos + distinct tickets in same project both live
    store
        .create_job_locked(
            &p1,
            &j1,
            "ask",
            1001,
            Some("PROJ-10"),
            std::slice::from_ref(&back),
            Some("back"),
        )
        .expect("first job acquires back");
    store
        .create_job_locked(
            &p1,
            &j2,
            "ask",
            1002,
            Some("PROJ-11"),
            std::slice::from_ref(&front),
            Some("front"),
        )
        .expect("second job acquires disjoint front");

    let row1 = store.job(&j1).expect("job1").expect("exists");
    assert_eq!(row1.ticket_key.as_deref(), Some("PROJ-10"));
    assert_eq!(row1.repos, vec!["back".to_owned()]);
    assert_eq!(row1.cwd_repo.as_deref(), Some("back"));
    assert_eq!(
        row1.repo_paths.get("back"),
        Some(&PathBuf::from("/repos/tienda-api"))
    );

    // Criterion 49: overlapping repo rejected naming job and ticket
    let err = store
        .create_job_locked(
            &p1,
            &j3,
            "ask",
            1003,
            Some("PROJ-12"),
            &[back.clone(), front.clone()],
            Some("back"),
        )
        .expect_err("overlapping repo must fail");
    assert_eq!(err.code, ErrorCode::RepoLocked);
    assert!(
        err.message
            .contains("repo back en uso por j-back-1 (PROJ-10)"),
        "unexpected error: {}",
        err.message
    );
    // Atomicity: j3 was NOT inserted and took no locks
    assert!(store.job(&j3).expect("query j3").is_none());

    // Cross-project lock conflict on same canonical path (E8 / criterion 49)
    let err2 = store
        .create_job_locked(
            &p2,
            &j4,
            "ask",
            1004,
            None,
            &[("api".to_owned(), PathBuf::from("/repos/tienda-api"))],
            Some("api"),
        )
        .expect_err("same canonical path in other project must fail");
    assert_eq!(err2.code, ErrorCode::RepoLocked);
    assert!(err2.message.contains("j-back-1"));
    assert!(err2.message.contains("PROJ-10"));
}

#[test]
fn duplicate_live_ticket_rejected_until_terminal() {
    let store = Store::open_in_memory(Profile::Work).expect("store");
    let p = proj("tienda");
    let j1 = job("j-tk-1");
    let j2 = job("j-tk-2");
    let j3 = job("j-tk-3");

    let back = ("back".to_owned(), PathBuf::from("/repos/back"));
    let front = ("front".to_owned(), PathBuf::from("/repos/front"));

    store
        .create_job_locked(
            &p,
            &j1,
            "ask",
            2001,
            Some("PROJ-42"),
            std::slice::from_ref(&back),
            Some("back"),
        )
        .expect("j1 created");

    // Criterion 51: duplicate live ticket rejected even on disjoint repo
    let err = store
        .create_job_locked(
            &p,
            &j2,
            "ask",
            2002,
            Some("PROJ-42"),
            std::slice::from_ref(&front),
            Some("front"),
        )
        .expect_err("duplicate live ticket must fail");
    assert_eq!(err.code, ErrorCode::TicketBusy);
    assert!(
        err.message.contains("ya hay un job vivo para PROJ-42"),
        "err: {}",
        err.message
    );
    assert!(store.job(&j2).expect("j2").is_none());
    assert!(store.is_repo_locked(&front.1).expect("lock").is_none());

    // Transition j1 -> running -> done releases both ticket busy and repo lock
    store
        .append(env(
            Profile::Work,
            &p,
            Some(&j1),
            Event::JobStatusChanged {
                from: JobStatus::Queued,
                to: JobStatus::Running,
            },
        ))
        .expect("queued->running");
    store
        .append(env(
            Profile::Work,
            &p,
            Some(&j1),
            Event::JobStatusChanged {
                from: JobStatus::Running,
                to: JobStatus::Done,
            },
        ))
        .expect("running->done");

    assert!(store
        .live_job_for_ticket("PROJ-42")
        .expect("live check")
        .is_none());
    assert!(store.is_repo_locked(&back.1).expect("lock check").is_none());

    // Now same ticket + same repo succeeds
    store
        .create_job_locked(
            &p,
            &j3,
            "ask",
            2003,
            Some("PROJ-42"),
            std::slice::from_ref(&back),
            Some("back"),
        )
        .expect("j3 succeeds after j1 done");

    // jobs_for_ticket returns both j3 and j1
    let found = store
        .jobs_for_ticket("PROJ-42", None, 20)
        .expect("jobs_for_ticket");
    assert_eq!(found.len(), 2);
}

#[test]
fn locks_released_on_done_blocked_cancelled_and_stale_queued_recovery() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("locks.sqlite");
    let store = Store::open(&db_path, Profile::Work).expect("store");
    let p = proj("tienda");
    let back = ("back".to_owned(), PathBuf::from("/repos/back"));

    for (idx, terminal) in [JobStatus::Done, JobStatus::Blocked, JobStatus::Cancelled]
        .into_iter()
        .enumerate()
    {
        let j = job(&format!("j-term-{idx}"));
        store
            .create_job_locked(
                &p,
                &j,
                "ask",
                3000 + u32::try_from(idx).expect("u32"),
                None,
                std::slice::from_ref(&back),
                Some("back"),
            )
            .expect("create job");
        assert!(store.is_repo_locked(&back.1).expect("locked").is_some());

        store
            .append(env(
                Profile::Work,
                &p,
                Some(&j),
                Event::JobStatusChanged {
                    from: JobStatus::Queued,
                    to: JobStatus::Running,
                },
            ))
            .expect("running");
        store
            .append(env(
                Profile::Work,
                &p,
                Some(&j),
                Event::JobStatusChanged {
                    from: JobStatus::Running,
                    to: terminal,
                },
            ))
            .expect("terminal");
        assert!(
            store.is_repo_locked(&back.1).expect("released").is_none(),
            "lock must be released on {terminal}"
        );
    }

    // F4: stale queued job without heartbeat older than 10 minutes
    let j_old_queued = job("j-stale-queued");
    store
        .create_job_locked(
            &p,
            &j_old_queued,
            "ask",
            3100,
            None,
            std::slice::from_ref(&back),
            Some("back"),
        )
        .expect("create queued");
    drop(store);

    let now = 2_000_000_i64;
    let conn = Connection::open(&db_path).expect("raw conn");
    conn.execute(
        "UPDATE jobs SET heartbeat_ms = NULL, created_ms = ?1 WHERE job_id = ?2",
        rusqlite::params![now - 700_000, j_old_queued.as_str()],
    )
    .expect("make old queued");
    drop(conn);

    let store = Store::open(&db_path, Profile::Work).expect("reopen");
    let stale = store.stale_jobs(now, 30_000).expect("stale_jobs");
    assert_eq!(stale.len(), 1);
    assert_eq!(stale[0].job, j_old_queued);

    // Recovering stale queued -> running -> blocked releases its repo lock (F4)
    store
        .append(env(
            Profile::Work,
            &p,
            Some(&j_old_queued),
            Event::JobStatusChanged {
                from: JobStatus::Queued,
                to: JobStatus::Running,
            },
        ))
        .expect("recover queued->running");
    store
        .append(env(
            Profile::Work,
            &p,
            Some(&j_old_queued),
            Event::JobStatusChanged {
                from: JobStatus::Running,
                to: JobStatus::Blocked,
            },
        ))
        .expect("recover running->blocked");
    assert!(store
        .is_repo_locked(&back.1)
        .expect("released after recovery")
        .is_none());

    // F7: last_blocked_job_for_repo reports the blocked job
    assert_eq!(
        store
            .last_blocked_job_for_repo(&p, "back")
            .expect("last blocked"),
        Some(j_old_queued)
    );
}

#[test]
fn concurrent_create_job_locked_same_repo_leaves_exactly_one_live() {
    // Criterion 60: concurrent launches on separate Store connections against the same SQLite DB
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("race.sqlite");
    // Initialize DB schema once
    let _init = Store::open(&db_path, Profile::Work).expect("init store");
    drop(_init);

    let workers = 6;
    let barrier = Arc::new(Barrier::new(workers));
    let mut handles = Vec::with_capacity(workers);

    for i in 0..workers {
        let path = db_path.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            let store = Store::open(&path, Profile::Work).expect("open worker store");
            let p = proj("tienda");
            let j = job(&format!("j-race-{i}"));
            let repo = ("back".to_owned(), PathBuf::from("/repos/shared-back"));
            barrier.wait();
            store.create_job_locked(
                &p,
                &j,
                "ask",
                4000 + u32::try_from(i).expect("u32"),
                Some(&format!("PROJ-{i}")),
                &[repo],
                Some("back"),
            )
        }));
    }

    let mut winners = 0usize;
    let mut locked_errors = 0usize;
    for h in handles {
        match h.join().expect("thread join") {
            Ok(()) => winners += 1,
            Err(err) => {
                assert_eq!(err.code, ErrorCode::RepoLocked, "unexpected error: {err}");
                locked_errors += 1;
            }
        }
    }

    assert_eq!(winners, 1, "exactly one concurrent launch must win");
    assert_eq!(locked_errors, workers - 1);

    let store = Store::open(&db_path, Profile::Work).expect("verify store");
    let live: Vec<_> = store
        .jobs(None, 20)
        .expect("jobs")
        .into_iter()
        .filter(|j| j.status.is_live())
        .collect();
    assert_eq!(live.len(), 1);
    assert_eq!(store.repo_locks().expect("locks").len(), 1);
}

#[test]
fn approval_redaction_preserves_repo_prefix_without_leaking_paths() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("redact.sqlite");
    let store = Store::open(&db_path, Profile::Work).expect("store");
    let p = proj("tienda");
    let j = job("j-redact-multi");
    let st = maestro_core::StepId::new("implement").expect("step");

    store.create_job(&p, &j, "ask").expect("create job");
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: Profile::Work,
            project: p.clone(),
            job: Some(j.clone()),
            step: Some(st.clone()),
            event: Event::ApprovalRequested {
                id: "j-redact-multi.implement.1".to_owned(),
                summary: "[back] permiso: Edit(//home/user/secret-repo/src/lib.rs)".to_owned(),
            },
        })
        .expect("append");
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: Profile::Work,
            project: p,
            job: Some(j),
            step: Some(st),
            event: Event::ApprovalRequested {
                id: "j-redact-multi.implement.2".to_owned(),
                summary: "[front] comando: npm test --secret-flag".to_owned(),
            },
        })
        .expect("append");
    drop(store);

    let conn = Connection::open(&db_path).expect("conn");
    let mut stmt = conn.prepare("SELECT payload FROM events").expect("stmt");
    let payloads: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .expect("query")
        .map(|r| r.expect("row"))
        .collect();
    for payload in &payloads {
        assert!(!payload.contains("secret-repo"), "path leaked: {payload}");
        assert!(!payload.contains("secret-flag"), "cmd leaked: {payload}");
    }
}
