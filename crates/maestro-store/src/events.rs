use std::str::FromStr;

use maestro_core::{
    ErrorCode, Event, EventEnvelope, JobId, Outcome, Profile, ProjectId, Result, StepId,
};
use rusqlite::{params, Connection, OptionalExtension, Transaction};

use crate::migrate::store_err;

pub(crate) fn find_job_created_seq(tx: &Transaction<'_>, job: &JobId) -> Result<Option<i64>> {
    tx.query_row(
        "SELECT seq FROM events WHERE job_id = ?1 AND kind = 'job_created' ORDER BY seq ASC LIMIT 1",
        params![job.as_str()],
        |row| row.get(0),
    )
    .optional()
    .map_err(store_err)
}

pub(crate) fn insert_event(tx: &Transaction<'_>, envelope: &EventEnvelope) -> Result<i64> {
    let payload = serde_json::to_string(&envelope.event).map_err(store_err)?;
    let kind = envelope.event.kind();

    tx.execute(
        "INSERT INTO events (ts_ms, profile, project_id, job_id, step_id, kind, payload)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            envelope.ts_ms,
            envelope.profile.as_str(),
            envelope.project.as_str(),
            envelope.job.as_ref().map(JobId::as_str),
            envelope.step.as_ref().map(StepId::as_str),
            kind,
            payload,
        ],
    )
    .map_err(store_err)?;

    Ok(tx.last_insert_rowid())
}

pub(crate) fn query_events_for_project(
    conn: &Connection,
    project: &ProjectId,
    after_seq: i64,
    limit: usize,
) -> Result<Vec<EventEnvelope>> {
    let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut stmt = conn
        .prepare(
            "SELECT seq, ts_ms, profile, project_id, job_id, step_id, payload
             FROM events
             WHERE project_id = ?1 AND seq > ?2
             ORDER BY seq ASC
             LIMIT ?3",
        )
        .map_err(store_err)?;

    let rows = stmt
        .query_map(params![project.as_str(), after_seq, limit_i64], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, String>(6)?,
            ))
        })
        .map_err(store_err)?;

    let mut out = Vec::new();
    for item in rows {
        let (seq, ts_ms, profile_raw, project_raw, job_raw, step_raw, payload_raw) =
            item.map_err(store_err)?;

        let profile = Profile::from_str(&profile_raw)?;
        let project = ProjectId::new(project_raw)?;
        let job = job_raw.map(JobId::new).transpose()?;
        let step = step_raw.map(StepId::new).transpose()?;
        let event: Event = serde_json::from_str(&payload_raw).map_err(store_err)?;

        out.push(EventEnvelope {
            seq: Some(seq),
            ts_ms,
            profile,
            project,
            job,
            step,
            event,
        });
    }

    Ok(out)
}

pub(crate) fn query_last_step_failure(
    conn: &Connection,
    job: &JobId,
) -> Result<Option<(ErrorCode, Option<String>)>> {
    let mut stmt = conn
        .prepare(
            "SELECT payload
             FROM events
             WHERE job_id = ?1 AND kind = 'step_finished'
             ORDER BY seq DESC
             LIMIT 50",
        )
        .map_err(store_err)?;

    let rows = stmt
        .query_map(params![job.as_str()], |row| row.get::<_, String>(0))
        .map_err(store_err)?;

    for item in rows {
        let payload_raw = item.map_err(store_err)?;
        let event: Event = serde_json::from_str(&payload_raw).map_err(store_err)?;
        if let Event::StepFinished {
            outcome: Outcome::Failure(code),
            detail,
            ..
        } = event
        {
            if code != ErrorCode::Cancelled {
                return Ok(Some((code, detail)));
            }
        }
    }

    Ok(None)
}
