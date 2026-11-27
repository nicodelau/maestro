use std::str::FromStr;

use maestro_core::{job_transition, ErrorCode, JobId, JobStatus, MaestroError, ProjectId, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};

use crate::migrate::store_err;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRow {
    pub job: JobId,
    pub project: ProjectId,
    pub workflow: String,
    pub status: JobStatus,
    pub created_ms: i64,
    pub updated_ms: i64,
    pub runner_pid: Option<u32>,
    pub heartbeat_ms: Option<i64>,
}

type RawJobTuple = (
    String,
    String,
    String,
    String,
    i64,
    i64,
    Option<i64>,
    Option<i64>,
);

fn row_to_tuple(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawJobTuple> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
    ))
}

fn tuple_to_job_row(tuple: RawJobTuple) -> Result<JobRow> {
    let (
        job_raw,
        project_raw,
        workflow,
        status_raw,
        created_ms,
        updated_ms,
        runner_pid,
        heartbeat_ms,
    ) = tuple;
    Ok(JobRow {
        job: JobId::new(job_raw)?,
        project: ProjectId::new(project_raw)?,
        workflow,
        status: JobStatus::from_str(&status_raw)?,
        created_ms,
        updated_ms,
        runner_pid: runner_pid.and_then(|v| u32::try_from(v).ok()),
        heartbeat_ms,
    })
}

pub(crate) fn insert_job(
    tx: &Transaction<'_>,
    project: &ProjectId,
    job: &JobId,
    workflow: &str,
    ts_ms: i64,
) -> Result<()> {
    tx.execute(
        "INSERT INTO jobs (job_id, project_id, workflow, status, created_ms, updated_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            job.as_str(),
            project.as_str(),
            workflow,
            JobStatus::Queued.as_str(),
            ts_ms,
            ts_ms,
        ],
    )
    .map_err(store_err)?;
    Ok(())
}

/// Ensures a `jobs` row exists for `job`, returning `true` if a new row was inserted.
pub(crate) fn ensure_job_exists(
    tx: &Transaction<'_>,
    project: &ProjectId,
    job: &JobId,
    workflow: &str,
    ts_ms: i64,
) -> Result<bool> {
    let existing_project: Option<String> = tx
        .query_row(
            "SELECT project_id FROM jobs WHERE job_id = ?1",
            params![job.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(store_err)?;

    if let Some(existing_proj) = existing_project {
        if existing_proj != project.as_str() {
            return Err(MaestroError::new(
                ErrorCode::StoreError,
                format!(
                    "job '{job}' already belongs to project '{existing_proj}', cannot associate with '{project}'"
                ),
            ));
        }
        return Ok(false);
    }

    insert_job(tx, project, job, workflow, ts_ms)?;
    Ok(true)
}

pub(crate) fn insert_job_with_runner(
    tx: &Transaction<'_>,
    project: &ProjectId,
    job: &JobId,
    workflow: &str,
    pid: u32,
    ts_ms: i64,
) -> Result<()> {
    tx.execute(
        "INSERT INTO jobs (job_id, project_id, workflow, status, created_ms, updated_ms, runner_pid, heartbeat_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            job.as_str(),
            project.as_str(),
            workflow,
            JobStatus::Queued.as_str(),
            ts_ms,
            ts_ms,
            i64::from(pid),
            ts_ms,
        ],
    )
    .map_err(store_err)?;
    Ok(())
}

pub(crate) fn update_heartbeat(conn: &Connection, job: &JobId, pid: u32, ts_ms: i64) -> Result<()> {
    let updated = conn
        .execute(
            "UPDATE jobs SET runner_pid = ?1, heartbeat_ms = ?2 WHERE job_id = ?3",
            params![i64::from(pid), ts_ms, job.as_str()],
        )
        .map_err(store_err)?;
    if updated == 0 {
        return Err(MaestroError::new(
            ErrorCode::StoreError,
            format!("cannot update heartbeat for unknown job '{job}'"),
        ));
    }
    Ok(())
}

pub(crate) fn apply_status_change(
    tx: &Transaction<'_>,
    job: &JobId,
    from: JobStatus,
    to: JobStatus,
    ts_ms: i64,
) -> Result<()> {
    job_transition(from, to)?;

    let current_raw: Option<String> = tx
        .query_row(
            "SELECT status FROM jobs WHERE job_id = ?1",
            params![job.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(store_err)?;

    let current_raw = current_raw.ok_or_else(|| {
        MaestroError::new(
            ErrorCode::StoreError,
            format!("cannot transition unknown job '{job}'"),
        )
    })?;

    let current = JobStatus::from_str(&current_raw)?;
    if current != from {
        return Err(MaestroError::new(
            ErrorCode::WorkflowInvalid,
            format!(
                "job '{job}' is in status '{current}', cannot transition from '{from}' to '{to}'"
            ),
        ));
    }

    tx.execute(
        "UPDATE jobs SET status = ?1, updated_ms = ?2 WHERE job_id = ?3",
        params![to.as_str(), ts_ms, job.as_str()],
    )
    .map_err(store_err)?;

    Ok(())
}

pub(crate) fn get_job(conn: &Connection, job: &JobId) -> Result<Option<JobRow>> {
    let row = conn
        .query_row(
            "SELECT job_id, project_id, workflow, status, created_ms, updated_ms, runner_pid, heartbeat_ms
             FROM jobs WHERE job_id = ?1",
            params![job.as_str()],
            row_to_tuple,
        )
        .optional()
        .map_err(store_err)?;

    row.map(tuple_to_job_row).transpose()
}

pub(crate) fn has_live_workflow(
    conn: &Connection,
    project: &ProjectId,
    workflow: &str,
) -> Result<bool> {
    let exists: i64 = conn
        .query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM jobs
                 WHERE project_id = ?1
                   AND workflow = ?2
                   AND status IN ('queued', 'running', 'waiting_approval', 'verifying')
             )",
            params![project.as_str(), workflow],
            |row| row.get(0),
        )
        .map_err(store_err)?;
    Ok(exists != 0)
}

pub(crate) fn list_stale_jobs(
    conn: &Connection,
    now_ms: i64,
    stale_after_ms: i64,
) -> Result<Vec<JobRow>> {
    let cutoff_ms = now_ms.saturating_sub(stale_after_ms);
    let mut stmt = conn
        .prepare(
            "SELECT job_id, project_id, workflow, status, created_ms, updated_ms, runner_pid, heartbeat_ms
             FROM jobs
             WHERE status IN ('queued', 'running', 'waiting_approval', 'verifying')
               AND heartbeat_ms IS NOT NULL
               AND heartbeat_ms < ?1
             ORDER BY created_ms ASC, job_id ASC",
        )
        .map_err(store_err)?;

    let rows = stmt
        .query_map(params![cutoff_ms], row_to_tuple)
        .map_err(store_err)?;

    let mut out = Vec::new();
    for item in rows {
        out.push(tuple_to_job_row(item.map_err(store_err)?)?);
    }
    Ok(out)
}

pub(crate) fn list_jobs(
    conn: &Connection,
    project: Option<&ProjectId>,
    limit: usize,
) -> Result<Vec<JobRow>> {
    let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut out = Vec::new();

    if let Some(proj) = project {
        let mut stmt = conn
            .prepare(
                "SELECT job_id, project_id, workflow, status, created_ms, updated_ms, runner_pid, heartbeat_ms
                 FROM jobs
                 WHERE project_id = ?1
                 ORDER BY created_ms DESC, job_id DESC
                 LIMIT ?2",
            )
            .map_err(store_err)?;
        let rows = stmt
            .query_map(params![proj.as_str(), limit_i64], row_to_tuple)
            .map_err(store_err)?;
        for item in rows {
            out.push(tuple_to_job_row(item.map_err(store_err)?)?);
        }
    } else {
        let mut stmt = conn
            .prepare(
                "SELECT job_id, project_id, workflow, status, created_ms, updated_ms, runner_pid, heartbeat_ms
                 FROM jobs
                 ORDER BY created_ms DESC, job_id DESC
                 LIMIT ?1",
            )
            .map_err(store_err)?;
        let rows = stmt
            .query_map(params![limit_i64], row_to_tuple)
            .map_err(store_err)?;
        for item in rows {
            out.push(tuple_to_job_row(item.map_err(store_err)?)?);
        }
    }

    Ok(out)
}
