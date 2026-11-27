use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use maestro_core::{job_transition, ErrorCode, JobId, JobStatus, MaestroError, ProjectId, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};

use crate::migrate::store_err;

pub const QUEUED_NO_HEARTBEAT_STALE_MS: i64 = 10 * 60 * 1_000;

const SELECT_JOB_COLS: &str = "job_id, project_id, workflow, status, created_ms, updated_ms, \
    runner_pid, heartbeat_ms, ticket_key, repos, cwd_repo, repo_paths";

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
    pub ticket_key: Option<String>,
    pub repos: Vec<String>,
    pub cwd_repo: Option<String>,
    pub repo_paths: BTreeMap<String, PathBuf>,
}

impl JobRow {
    pub fn cwd_path(&self) -> Option<&Path> {
        self.cwd_repo
            .as_deref()
            .and_then(|name| self.repo_paths.get(name))
            .map(PathBuf::as_path)
    }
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
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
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
        row.get(8)?,
        row.get(9)?,
        row.get(10)?,
        row.get(11)?,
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
        ticket_key,
        repos_raw,
        cwd_repo,
        repo_paths_raw,
    ) = tuple;
    let repos: Vec<String> = match repos_raw {
        Some(raw) if !raw.is_empty() => serde_json::from_str(&raw).map_err(store_err)?,
        _ => Vec::new(),
    };
    let repo_paths_str: BTreeMap<String, String> = match repo_paths_raw {
        Some(raw) if !raw.is_empty() => serde_json::from_str(&raw).map_err(store_err)?,
        _ => BTreeMap::new(),
    };
    let repo_paths = repo_paths_str
        .into_iter()
        .map(|(k, v)| (k, PathBuf::from(v)))
        .collect();
    Ok(JobRow {
        job: JobId::new(job_raw)?,
        project: ProjectId::new(project_raw)?,
        workflow,
        status: JobStatus::from_str(&status_raw)?,
        created_ms,
        updated_ms,
        runner_pid: runner_pid.and_then(|v| u32::try_from(v).ok()),
        heartbeat_ms,
        ticket_key,
        repos,
        cwd_repo,
        repo_paths,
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

#[allow(clippy::too_many_arguments)]
pub(crate) fn insert_job_v3(
    tx: &Transaction<'_>,
    project: &ProjectId,
    job: &JobId,
    workflow: &str,
    runner_pid: Option<u32>,
    heartbeat_ms: Option<i64>,
    ts_ms: i64,
    ticket_key: Option<&str>,
    repos: &[String],
    cwd_repo: Option<&str>,
    repo_paths: &BTreeMap<String, PathBuf>,
) -> Result<()> {
    let repos_json = if repos.is_empty() {
        None
    } else {
        Some(serde_json::to_string(repos).map_err(store_err)?)
    };
    let repo_paths_json = if repo_paths.is_empty() {
        None
    } else {
        let str_map: BTreeMap<&str, String> = repo_paths
            .iter()
            .map(|(k, v)| (k.as_str(), v.to_string_lossy().into_owned()))
            .collect();
        Some(serde_json::to_string(&str_map).map_err(store_err)?)
    };
    tx.execute(
        "INSERT INTO jobs (
            job_id, project_id, workflow, status, created_ms, updated_ms,
            runner_pid, heartbeat_ms, ticket_key, repos, cwd_repo, repo_paths
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            job.as_str(),
            project.as_str(),
            workflow,
            JobStatus::Queued.as_str(),
            ts_ms,
            ts_ms,
            runner_pid.map(i64::from),
            heartbeat_ms,
            ticket_key,
            repos_json,
            cwd_repo,
            repo_paths_json,
        ],
    )
    .map_err(store_err)?;
    Ok(())
}

/// Ensures a `jobs` row exists for `job`, returning `true` if a new row was inserted.
#[allow(clippy::too_many_arguments)]
pub(crate) fn ensure_job_exists(
    tx: &Transaction<'_>,
    project: &ProjectId,
    job: &JobId,
    workflow: &str,
    ts_ms: i64,
    ticket_key: Option<&str>,
    repos: &[String],
    cwd_repo: Option<&str>,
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

    insert_job_v3(
        tx,
        project,
        job,
        workflow,
        None,
        None,
        ts_ms,
        ticket_key,
        repos,
        cwd_repo,
        &BTreeMap::new(),
    )?;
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
    insert_job_v3(
        tx,
        project,
        job,
        workflow,
        Some(pid),
        Some(ts_ms),
        ts_ms,
        None,
        &[],
        None,
        &BTreeMap::new(),
    )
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
    let sql = format!("SELECT {SELECT_JOB_COLS} FROM jobs WHERE job_id = ?1");
    let row = conn
        .query_row(&sql, params![job.as_str()], row_to_tuple)
        .optional()
        .map_err(store_err)?;

    row.map(tuple_to_job_row).transpose()
}

pub(crate) fn live_job_for_ticket(conn: &Connection, ticket_key: &str) -> Result<Option<JobId>> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT job_id
             FROM jobs
             WHERE ticket_key = ?1
               AND status IN ('queued', 'running', 'waiting_approval', 'verifying')
             ORDER BY created_ms DESC, job_id DESC
             LIMIT 1",
            params![ticket_key],
            |row| row.get(0),
        )
        .optional()
        .map_err(store_err)?;

    raw.map(JobId::new).transpose()
}

pub(crate) fn list_stale_jobs(
    conn: &Connection,
    now_ms: i64,
    stale_after_ms: i64,
) -> Result<Vec<JobRow>> {
    let cutoff_ms = now_ms.saturating_sub(stale_after_ms);
    let queued_cutoff_ms = now_ms.saturating_sub(QUEUED_NO_HEARTBEAT_STALE_MS);
    let sql = format!(
        "SELECT {SELECT_JOB_COLS}
         FROM jobs
         WHERE (
             status IN ('queued', 'running', 'waiting_approval', 'verifying')
             AND heartbeat_ms IS NOT NULL
             AND heartbeat_ms < ?1
         ) OR (
             status = 'queued'
             AND heartbeat_ms IS NULL
             AND created_ms < ?2
         )
         ORDER BY created_ms ASC, job_id ASC"
    );
    let mut stmt = conn.prepare(&sql).map_err(store_err)?;

    let rows = stmt
        .query_map(params![cutoff_ms, queued_cutoff_ms], row_to_tuple)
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
    list_jobs_filtered(conn, project, None, limit)
}

pub(crate) fn list_jobs_filtered(
    conn: &Connection,
    project: Option<&ProjectId>,
    ticket: Option<&str>,
    limit: usize,
) -> Result<Vec<JobRow>> {
    let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut out = Vec::new();

    match (project, ticket) {
        (Some(proj), Some(tk)) => {
            let sql = format!(
                "SELECT {SELECT_JOB_COLS}
                 FROM jobs
                 WHERE project_id = ?1 AND ticket_key = ?2
                 ORDER BY created_ms DESC, job_id DESC
                 LIMIT ?3"
            );
            let mut stmt = conn.prepare(&sql).map_err(store_err)?;
            let rows = stmt
                .query_map(params![proj.as_str(), tk, limit_i64], row_to_tuple)
                .map_err(store_err)?;
            for item in rows {
                out.push(tuple_to_job_row(item.map_err(store_err)?)?);
            }
        }
        (Some(proj), None) => {
            let sql = format!(
                "SELECT {SELECT_JOB_COLS}
                 FROM jobs
                 WHERE project_id = ?1
                 ORDER BY created_ms DESC, job_id DESC
                 LIMIT ?2"
            );
            let mut stmt = conn.prepare(&sql).map_err(store_err)?;
            let rows = stmt
                .query_map(params![proj.as_str(), limit_i64], row_to_tuple)
                .map_err(store_err)?;
            for item in rows {
                out.push(tuple_to_job_row(item.map_err(store_err)?)?);
            }
        }
        (None, Some(tk)) => {
            let sql = format!(
                "SELECT {SELECT_JOB_COLS}
                 FROM jobs
                 WHERE ticket_key = ?1
                 ORDER BY created_ms DESC, job_id DESC
                 LIMIT ?2"
            );
            let mut stmt = conn.prepare(&sql).map_err(store_err)?;
            let rows = stmt
                .query_map(params![tk, limit_i64], row_to_tuple)
                .map_err(store_err)?;
            for item in rows {
                out.push(tuple_to_job_row(item.map_err(store_err)?)?);
            }
        }
        (None, None) => {
            let sql = format!(
                "SELECT {SELECT_JOB_COLS}
                 FROM jobs
                 ORDER BY created_ms DESC, job_id DESC
                 LIMIT ?1"
            );
            let mut stmt = conn.prepare(&sql).map_err(store_err)?;
            let rows = stmt
                .query_map(params![limit_i64], row_to_tuple)
                .map_err(store_err)?;
            for item in rows {
                out.push(tuple_to_job_row(item.map_err(store_err)?)?);
            }
        }
    }

    Ok(out)
}

pub(crate) fn last_blocked_job_for_repo(
    conn: &Connection,
    project: &ProjectId,
    repo_name: &str,
) -> Result<Option<JobId>> {
    let sql = format!(
        "SELECT {SELECT_JOB_COLS}
         FROM jobs
         WHERE project_id = ?1
           AND status IN ('done', 'blocked', 'cancelled')
         ORDER BY updated_ms DESC, created_ms DESC, job_id DESC
         LIMIT 50"
    );
    let mut stmt = conn.prepare(&sql).map_err(store_err)?;
    let rows = stmt
        .query_map(params![project.as_str()], row_to_tuple)
        .map_err(store_err)?;

    for item in rows {
        let row = tuple_to_job_row(item.map_err(store_err)?)?;
        let touches_repo = row.repos.is_empty() || row.repos.iter().any(|r| r == repo_name);
        if touches_repo {
            return Ok((row.status == JobStatus::Blocked).then_some(row.job));
        }
    }
    Ok(None)
}
