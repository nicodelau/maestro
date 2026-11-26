use maestro_core::{
    sha256_hex, ErrorCode, IdempotencyState, JobId, MaestroError, ProjectId, Result, StepId,
};
use rusqlite::{params, Connection, OptionalExtension};

use crate::migrate::store_err;

pub(crate) fn begin_idempotency(
    conn: &mut Connection,
    project: &ProjectId,
    key: &str,
    job: &JobId,
    step: &StepId,
    ts_ms: i64,
) -> Result<IdempotencyState> {
    let key_hash = sha256_hex(key);
    let tx = conn.transaction().map_err(store_err)?;

    let existing: Option<String> = tx
        .query_row(
            "SELECT status FROM idempotency WHERE project_id = ?1 AND key_sha256 = ?2",
            params![project.as_str(), key_hash],
            |row| row.get(0),
        )
        .optional()
        .map_err(store_err)?;

    let state = match existing.as_deref() {
        None => {
            tx.execute(
                "INSERT INTO idempotency (project_id, key_sha256, job_id, step_id, status, created_ms, done_ms)
                 VALUES (?1, ?2, ?3, ?4, 'started', ?5, NULL)",
                params![
                    project.as_str(),
                    key_hash,
                    job.as_str(),
                    step.as_str(),
                    ts_ms,
                ],
            )
            .map_err(store_err)?;
            IdempotencyState::Fresh
        }
        Some("done") => IdempotencyState::AlreadyDone,
        Some("started") => IdempotencyState::Uncertain,
        Some(other) => {
            return Err(MaestroError::new(
                ErrorCode::StoreError,
                format!("invalid idempotency status '{other}'"),
            ));
        }
    };

    tx.commit().map_err(store_err)?;
    Ok(state)
}

pub(crate) fn restart_idempotency(
    conn: &Connection,
    project: &ProjectId,
    key: &str,
    job: &JobId,
    step: &StepId,
    ts_ms: i64,
) -> Result<()> {
    let key_hash = sha256_hex(key);
    conn.execute(
        "INSERT INTO idempotency (project_id, key_sha256, job_id, step_id, status, created_ms, done_ms)
         VALUES (?1, ?2, ?3, ?4, 'started', ?5, NULL)
         ON CONFLICT(project_id, key_sha256) DO UPDATE SET
           job_id = excluded.job_id,
           step_id = excluded.step_id,
           status = 'started',
           created_ms = excluded.created_ms,
           done_ms = NULL",
        params![
            project.as_str(),
            key_hash,
            job.as_str(),
            step.as_str(),
            ts_ms,
        ],
    )
    .map_err(store_err)?;
    Ok(())
}

pub(crate) fn complete_idempotency(
    conn: &Connection,
    project: &ProjectId,
    key: &str,
    ts_ms: i64,
) -> Result<()> {
    let key_hash = sha256_hex(key);
    let updated = conn
        .execute(
            "UPDATE idempotency SET status = 'done', done_ms = ?1
             WHERE project_id = ?2 AND key_sha256 = ?3",
            params![ts_ms, project.as_str(), key_hash],
        )
        .map_err(store_err)?;

    if updated == 0 {
        return Err(MaestroError::new(
            ErrorCode::StoreError,
            format!("cannot complete unknown idempotency key for project '{project}'"),
        ));
    }

    Ok(())
}
