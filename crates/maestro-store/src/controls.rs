use std::str::FromStr;

use maestro_core::{
    Control, ControlOrigin, ControlRow, ErrorCode, JobId, JobStatus, MaestroError, Result,
};
use rusqlite::{params, Connection, OptionalExtension};

use crate::approvals::ApprovalStatus;
use crate::migrate::store_err;

pub(crate) fn enqueue_control(
    conn: &mut Connection,
    job: &JobId,
    control: Control,
    origin: ControlOrigin,
    ts_ms: i64,
) -> Result<i64> {
    let tx = conn.transaction().map_err(store_err)?;

    let job_status_raw: Option<String> = tx
        .query_row(
            "SELECT status FROM jobs WHERE job_id = ?1",
            params![job.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(store_err)?;

    let job_status_raw = job_status_raw.ok_or_else(|| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("cannot enqueue control for unknown job '{job}'"),
        )
    })?;

    let job_status = JobStatus::from_str(&job_status_raw)?;
    if job_status.is_terminal() {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("cannot enqueue control for terminal job '{job}' ({job_status})"),
        ));
    }

    let approval_id = match &control {
        Control::Cancel => None,
        Control::Approve { approval_id } | Control::Reject { approval_id } => {
            let approval_row: Option<(String, String)> = tx
                .query_row(
                    "SELECT job_id, status FROM approvals WHERE approval_id = ?1",
                    params![approval_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(store_err)?;

            let Some((approval_job, approval_status_raw)) = approval_row else {
                return Err(MaestroError::new(
                    ErrorCode::PolicyDenied,
                    format!("approval '{approval_id}' does not exist or is not pending"),
                ));
            };

            if approval_job != job.as_str() {
                return Err(MaestroError::new(
                    ErrorCode::PolicyDenied,
                    format!("approval '{approval_id}' does not belong to job '{job}'"),
                ));
            }

            let approval_status = ApprovalStatus::from_str(&approval_status_raw)?;
            if approval_status != ApprovalStatus::Pending {
                return Err(MaestroError::new(
                    ErrorCode::PolicyDenied,
                    format!("approval '{approval_id}' is not pending ({approval_status})"),
                ));
            }

            Some(approval_id.as_str())
        }
    };

    tx.execute(
        "INSERT INTO job_controls (job_id, kind, approval_id, origin, requested_ms)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            job.as_str(),
            control.kind_str(),
            approval_id,
            origin.as_str(),
            ts_ms,
        ],
    )
    .map_err(store_err)?;

    let id = tx.last_insert_rowid();
    tx.commit().map_err(store_err)?;
    Ok(id)
}

pub(crate) fn list_pending_controls(conn: &Connection, job: &JobId) -> Result<Vec<ControlRow>> {
    let mut stmt = conn
        .prepare(
            "SELECT id, job_id, kind, approval_id, origin
             FROM job_controls
             WHERE job_id = ?1 AND consumed_ms IS NULL
             ORDER BY id ASC",
        )
        .map_err(store_err)?;

    let rows = stmt
        .query_map(params![job.as_str()], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
            ))
        })
        .map_err(store_err)?;

    let mut out = Vec::new();
    for item in rows {
        let (id, job_raw, kind_raw, approval_id, origin_raw) = item.map_err(store_err)?;
        let control = match kind_raw.as_str() {
            "cancel" => Control::Cancel,
            "approve" => Control::Approve {
                approval_id: approval_id.ok_or_else(|| {
                    MaestroError::new(
                        ErrorCode::StoreError,
                        format!("approve control {id} missing approval_id"),
                    )
                })?,
            },
            "reject" => Control::Reject {
                approval_id: approval_id.ok_or_else(|| {
                    MaestroError::new(
                        ErrorCode::StoreError,
                        format!("reject control {id} missing approval_id"),
                    )
                })?,
            },
            other => {
                return Err(MaestroError::new(
                    ErrorCode::StoreError,
                    format!("invalid control kind '{other}'"),
                ));
            }
        };

        out.push(ControlRow {
            id,
            job: JobId::new(job_raw)?,
            control,
            origin: ControlOrigin::from_str(&origin_raw)?,
        });
    }

    Ok(out)
}

pub(crate) fn consume_control(conn: &Connection, id: i64, ts_ms: i64) -> Result<()> {
    let updated = conn
        .execute(
            "UPDATE job_controls SET consumed_ms = COALESCE(consumed_ms, ?1) WHERE id = ?2",
            params![ts_ms, id],
        )
        .map_err(store_err)?;

    if updated == 0 {
        return Err(MaestroError::new(
            ErrorCode::StoreError,
            format!("cannot consume unknown control {id}"),
        ));
    }

    Ok(())
}
