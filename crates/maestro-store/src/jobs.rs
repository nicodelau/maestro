use std::str::FromStr;

use maestro_core::{ErrorCode, JobId, JobStatus, MaestroError, ProjectId, Result};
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
}

pub(crate) fn is_valid_transition(from: JobStatus, to: JobStatus) -> bool {
    matches!(
        (from, to),
        (JobStatus::Queued, JobStatus::Running)
            | (
                JobStatus::Running,
                JobStatus::WaitingApproval
                    | JobStatus::Verifying
                    | JobStatus::Done
                    | JobStatus::Blocked
                    | JobStatus::Cancelled
            )
            | (
                JobStatus::WaitingApproval,
                JobStatus::Running | JobStatus::Blocked | JobStatus::Cancelled
            )
            | (
                JobStatus::Verifying,
                JobStatus::Done | JobStatus::Blocked | JobStatus::Running
            )
            | (JobStatus::Blocked, JobStatus::Queued | JobStatus::Cancelled)
    )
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

pub(crate) fn apply_status_change(
    tx: &Transaction<'_>,
    job: &JobId,
    from: JobStatus,
    to: JobStatus,
    ts_ms: i64,
) -> Result<()> {
    if !is_valid_transition(from, to) {
        return Err(MaestroError::new(
            ErrorCode::WorkflowInvalid,
            format!("invalid job status transition: {from} -> {to}"),
        ));
    }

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
            "SELECT job_id, project_id, workflow, status, created_ms, updated_ms
             FROM jobs WHERE job_id = ?1",
            params![job.as_str()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                ))
            },
        )
        .optional()
        .map_err(store_err)?;

    let Some((job_raw, project_raw, workflow, status_raw, created_ms, updated_ms)) = row else {
        return Ok(None);
    };

    Ok(Some(JobRow {
        job: JobId::new(job_raw)?,
        project: ProjectId::new(project_raw)?,
        workflow,
        status: JobStatus::from_str(&status_raw)?,
        created_ms,
        updated_ms,
    }))
}
