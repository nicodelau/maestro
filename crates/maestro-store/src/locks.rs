use std::collections::HashSet;
use std::path::{Path, PathBuf};

use maestro_core::{ErrorCode, JobId, MaestroError, ProjectId, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};

use crate::migrate::store_err;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoLockRow {
    pub repo_path: PathBuf,
    pub repo_name: String,
    pub job_id: JobId,
    pub project_id: ProjectId,
    pub ticket_key: Option<String>,
    pub acquired_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockConflict {
    pub repo_name: String,
    pub repo_path: PathBuf,
    pub job_id: JobId,
    pub project_id: ProjectId,
    pub ticket_key: Option<String>,
}

impl LockConflict {
    pub fn to_error(&self) -> MaestroError {
        let msg = match &self.ticket_key {
            Some(ticket) => format!(
                "repo {} en uso por {} ({ticket})",
                self.repo_name, self.job_id
            ),
            None => format!("repo {} en uso por {}", self.repo_name, self.job_id),
        };
        MaestroError::new(ErrorCode::RepoLocked, msg)
    }
}

pub(crate) fn check_locks_available(
    tx: &Transaction<'_>,
    repos: &[(String, PathBuf)],
) -> Result<()> {
    for (name, path) in repos {
        let key = path.to_string_lossy();
        let existing: Option<(String, String, Option<String>)> = tx
            .query_row(
                "SELECT job_id, project_id, ticket_key FROM repo_locks WHERE repo_path = ?1",
                params![key.as_ref()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(store_err)?;

        if let Some((holder_job, holder_project, holder_ticket)) = existing {
            let conflict = LockConflict {
                repo_name: name.clone(),
                repo_path: path.clone(),
                job_id: JobId::new(holder_job)?,
                project_id: ProjectId::new(holder_project)?,
                ticket_key: holder_ticket,
            };
            return Err(conflict.to_error());
        }
    }
    Ok(())
}

pub(crate) fn insert_repo_locks_in_tx(
    tx: &Transaction<'_>,
    job: &JobId,
    project: &ProjectId,
    ticket: Option<&str>,
    repos: &[(String, PathBuf)],
    ts_ms: i64,
) -> Result<()> {
    let mut seen: HashSet<String> = HashSet::with_capacity(repos.len());
    for (name, path) in repos {
        let key = path.to_string_lossy().into_owned();
        if !seen.insert(key.clone()) {
            continue;
        }
        tx.execute(
            "INSERT INTO repo_locks (repo_path, repo_name, job_id, project_id, ticket_key, acquired_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                key,
                name.as_str(),
                job.as_str(),
                project.as_str(),
                ticket,
                ts_ms,
            ],
        )
        .map_err(store_err)?;
    }
    Ok(())
}

pub(crate) fn release_repo_locks_in_tx(tx: &Transaction<'_>, job: &JobId) -> Result<()> {
    tx.execute(
        "DELETE FROM repo_locks WHERE job_id = ?1",
        params![job.as_str()],
    )
    .map_err(store_err)?;
    Ok(())
}

pub(crate) fn release_repo_locks_conn(conn: &Connection, job: &JobId) -> Result<()> {
    conn.execute(
        "DELETE FROM repo_locks WHERE job_id = ?1",
        params![job.as_str()],
    )
    .map_err(store_err)?;
    Ok(())
}

pub(crate) fn list_repo_locks(conn: &Connection) -> Result<Vec<RepoLockRow>> {
    let mut stmt = conn
        .prepare(
            "SELECT repo_path, repo_name, job_id, project_id, ticket_key, acquired_ms
             FROM repo_locks
             ORDER BY acquired_ms ASC, repo_path ASC",
        )
        .map_err(store_err)?;

    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })
        .map_err(store_err)?;

    let mut out = Vec::new();
    for item in rows {
        let (path_raw, repo_name, job_raw, proj_raw, ticket_key, acquired_ms) =
            item.map_err(store_err)?;
        out.push(RepoLockRow {
            repo_path: PathBuf::from(path_raw),
            repo_name,
            job_id: JobId::new(job_raw)?,
            project_id: ProjectId::new(proj_raw)?,
            ticket_key,
            acquired_ms,
        });
    }
    Ok(out)
}

pub(crate) fn get_repo_lock(
    conn: &Connection,
    canonical_path: &Path,
) -> Result<Option<RepoLockRow>> {
    let key = canonical_path.to_string_lossy();
    let row: Option<(String, String, String, String, Option<String>, i64)> = conn
        .query_row(
            "SELECT repo_path, repo_name, job_id, project_id, ticket_key, acquired_ms
             FROM repo_locks
             WHERE repo_path = ?1",
            params![key.as_ref()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .optional()
        .map_err(store_err)?;

    match row {
        Some((path_raw, repo_name, job_raw, proj_raw, ticket_key, acquired_ms)) => {
            Ok(Some(RepoLockRow {
                repo_path: PathBuf::from(path_raw),
                repo_name,
                job_id: JobId::new(job_raw)?,
                project_id: ProjectId::new(proj_raw)?,
                ticket_key,
                acquired_ms,
            }))
        }
        None => Ok(None),
    }
}
