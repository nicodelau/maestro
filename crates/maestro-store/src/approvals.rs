use std::fmt;
use std::str::FromStr;

use maestro_core::{ErrorCode, JobId, MaestroError, ProjectId, Result, StepId};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};

use crate::migrate::store_err;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    Pending,
    Approved,
    Rejected,
}

impl ApprovalStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
        }
    }
}

impl fmt::Display for ApprovalStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ApprovalStatus {
    type Err = MaestroError;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "pending" => Ok(Self::Pending),
            "approved" => Ok(Self::Approved),
            "rejected" => Ok(Self::Rejected),
            _ => Err(MaestroError::new(
                ErrorCode::StoreError,
                format!("invalid approval status '{s}'"),
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRow {
    pub id: String,
    pub job: JobId,
    pub step: StepId,
    pub summary: String,
    pub status: ApprovalStatus,
    pub created_ms: i64,
    pub resolved_ms: Option<i64>,
}

type RawApprovalTuple = (String, String, String, String, String, i64, Option<i64>);

fn row_to_tuple(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawApprovalTuple> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
    ))
}

fn tuple_to_approval_row(tuple: RawApprovalTuple) -> Result<ApprovalRow> {
    let (id, job_raw, step_raw, summary, status_raw, created_ms, resolved_ms) = tuple;
    Ok(ApprovalRow {
        id,
        job: JobId::new(job_raw)?,
        step: StepId::new(step_raw)?,
        summary,
        status: ApprovalStatus::from_str(&status_raw)?,
        created_ms,
        resolved_ms,
    })
}

pub(crate) fn insert_approval(
    tx: &Transaction<'_>,
    id: &str,
    job: &JobId,
    step: &StepId,
    summary: &str,
    ts_ms: i64,
) -> Result<()> {
    tx.execute(
        "INSERT INTO approvals (approval_id, job_id, step_id, summary, status, created_ms, resolved_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL)",
        params![
            id,
            job.as_str(),
            step.as_str(),
            summary,
            ApprovalStatus::Pending.as_str(),
            ts_ms,
        ],
    )
    .map_err(store_err)?;
    Ok(())
}

pub(crate) fn resolve_approval(
    tx: &Transaction<'_>,
    id: &str,
    approved: bool,
    ts_ms: i64,
) -> Result<()> {
    let current_raw: Option<String> = tx
        .query_row(
            "SELECT status FROM approvals WHERE approval_id = ?1",
            params![id],
            |row| row.get(0),
        )
        .optional()
        .map_err(store_err)?;

    let current_raw = current_raw.ok_or_else(|| {
        MaestroError::new(
            ErrorCode::PolicyDenied,
            format!("cannot resolve unknown approval '{id}'"),
        )
    })?;

    let current = ApprovalStatus::from_str(&current_raw)?;
    if current != ApprovalStatus::Pending {
        return Err(MaestroError::new(
            ErrorCode::PolicyDenied,
            format!("approval '{id}' is already resolved as '{current}'"),
        ));
    }

    let next = if approved {
        ApprovalStatus::Approved
    } else {
        ApprovalStatus::Rejected
    };

    tx.execute(
        "UPDATE approvals SET status = ?1, resolved_ms = ?2 WHERE approval_id = ?3",
        params![next.as_str(), ts_ms, id],
    )
    .map_err(store_err)?;

    Ok(())
}

pub(crate) fn get_approval(conn: &Connection, id: &str) -> Result<Option<ApprovalRow>> {
    let row = conn
        .query_row(
            "SELECT approval_id, job_id, step_id, summary, status, created_ms, resolved_ms
             FROM approvals
             WHERE approval_id = ?1",
            params![id],
            row_to_tuple,
        )
        .optional()
        .map_err(store_err)?;

    row.map(tuple_to_approval_row).transpose()
}

pub(crate) fn list_pending_approvals(
    conn: &Connection,
    project: Option<&ProjectId>,
) -> Result<Vec<ApprovalRow>> {
    let mut out = Vec::new();
    if let Some(proj) = project {
        let mut stmt = conn
            .prepare(
                "SELECT a.approval_id, a.job_id, a.step_id, a.summary, a.status, a.created_ms, a.resolved_ms
                 FROM approvals a
                 JOIN jobs j ON a.job_id = j.job_id
                 WHERE a.status = 'pending' AND j.project_id = ?1
                 ORDER BY a.created_ms ASC, a.approval_id ASC",
            )
            .map_err(store_err)?;
        let rows = stmt
            .query_map(params![proj.as_str()], row_to_tuple)
            .map_err(store_err)?;
        for item in rows {
            out.push(tuple_to_approval_row(item.map_err(store_err)?)?);
        }
    } else {
        let mut stmt = conn
            .prepare(
                "SELECT approval_id, job_id, step_id, summary, status, created_ms, resolved_ms
                 FROM approvals
                 WHERE status = 'pending'
                 ORDER BY created_ms ASC, approval_id ASC",
            )
            .map_err(store_err)?;
        let rows = stmt.query_map([], row_to_tuple).map_err(store_err)?;
        for item in rows {
            out.push(tuple_to_approval_row(item.map_err(store_err)?)?);
        }
    }
    Ok(out)
}
