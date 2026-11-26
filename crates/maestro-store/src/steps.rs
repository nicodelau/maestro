use std::str::FromStr;

use maestro_core::{
    step_transition, AgentKind, ErrorCode, JobId, MaestroError, Result, StepId, StepStatus,
    TokenUsage,
};
use rusqlite::{params, Connection, OptionalExtension, Transaction};

use crate::migrate::store_err;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepRow {
    pub job: JobId,
    pub step: StepId,
    pub status: StepStatus,
    pub skipped: bool,
    pub attempt: u32,
    pub agent: Option<AgentKind>,
    pub model: Option<String>,
    pub tokens_total: u64,
}

pub(crate) fn apply_step_status_change(
    tx: &Transaction<'_>,
    job: &JobId,
    step: &StepId,
    from: StepStatus,
    to: StepStatus,
    ts_ms: i64,
) -> Result<()> {
    step_transition(from, to)?;

    let existing: Option<(String, i64)> = tx
        .query_row(
            "SELECT status, attempt FROM job_steps WHERE job_id = ?1 AND step_id = ?2",
            params![job.as_str(), step.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(store_err)?;

    let current_attempt: u32 = match existing {
        Some((status_raw, attempt_raw)) => {
            let current = StepStatus::from_str(&status_raw)?;
            if current != from {
                return Err(MaestroError::new(
                    ErrorCode::WorkflowInvalid,
                    format!(
                        "step '{job}.{step}' is in status '{current}', cannot transition from '{from}' to '{to}'"
                    ),
                ));
            }
            u32::try_from(attempt_raw).unwrap_or(0)
        }
        None => {
            if from != StepStatus::Queued {
                return Err(MaestroError::new(
                    ErrorCode::WorkflowInvalid,
                    format!(
                        "step '{job}.{step}' has no prior state, cannot transition from '{from}' to '{to}'"
                    ),
                ));
            }
            0
        }
    };

    let next_attempt = if from == StepStatus::Queued && to == StepStatus::Running {
        current_attempt.saturating_add(1)
    } else {
        current_attempt
    };

    tx.execute(
        "INSERT INTO job_steps (job_id, step_id, status, skipped, attempt, tokens_total, updated_ms)
         VALUES (?1, ?2, ?3, 0, ?4, 0, ?5)
         ON CONFLICT(job_id, step_id) DO UPDATE SET
           status = excluded.status,
           attempt = excluded.attempt,
           updated_ms = excluded.updated_ms",
        params![
            job.as_str(),
            step.as_str(),
            to.as_str(),
            i64::from(next_attempt),
            ts_ms,
        ],
    )
    .map_err(store_err)?;

    Ok(())
}

pub(crate) fn apply_step_skipped(
    tx: &Transaction<'_>,
    job: &JobId,
    step: &StepId,
    ts_ms: i64,
) -> Result<()> {
    tx.execute(
        "INSERT INTO job_steps (job_id, step_id, status, skipped, attempt, tokens_total, updated_ms)
         VALUES (?1, ?2, ?3, 1, 0, 0, ?4)
         ON CONFLICT(job_id, step_id) DO UPDATE SET
           skipped = 1,
           updated_ms = excluded.updated_ms",
        params![
            job.as_str(),
            step.as_str(),
            StepStatus::Queued.as_str(),
            ts_ms,
        ],
    )
    .map_err(store_err)?;
    Ok(())
}

fn job_exists(tx: &Transaction<'_>, job: &JobId) -> Result<bool> {
    let found = tx
        .query_row(
            "SELECT 1 FROM jobs WHERE job_id = ?1 LIMIT 1",
            params![job.as_str()],
            |_| Ok(()),
        )
        .optional()
        .map_err(store_err)?;
    Ok(found.is_some())
}

pub(crate) fn apply_token_usage(
    tx: &Transaction<'_>,
    job: &JobId,
    step: &StepId,
    usage: &TokenUsage,
    ts_ms: i64,
) -> Result<()> {
    if !job_exists(tx, job)? {
        return Ok(());
    }
    let delta = i64::try_from(usage.total).unwrap_or(i64::MAX);
    tx.execute(
        "INSERT INTO job_steps (job_id, step_id, status, skipped, attempt, tokens_total, updated_ms)
         VALUES (?1, ?2, ?3, 0, 0, ?4, ?5)
         ON CONFLICT(job_id, step_id) DO UPDATE SET
           tokens_total = job_steps.tokens_total + excluded.tokens_total,
           updated_ms = excluded.updated_ms",
        params![
            job.as_str(),
            step.as_str(),
            StepStatus::Queued.as_str(),
            delta,
            ts_ms,
        ],
    )
    .map_err(store_err)?;
    Ok(())
}

pub(crate) fn apply_agent_init(
    tx: &Transaction<'_>,
    job: &JobId,
    step: &StepId,
    agent: AgentKind,
    model: &str,
    ts_ms: i64,
) -> Result<()> {
    if !job_exists(tx, job)? {
        return Ok(());
    }
    tx.execute(
        "INSERT INTO job_steps (job_id, step_id, status, skipped, attempt, agent, model, tokens_total, updated_ms)
         VALUES (?1, ?2, ?3, 0, 0, ?4, ?5, 0, ?6)
         ON CONFLICT(job_id, step_id) DO UPDATE SET
           agent = excluded.agent,
           model = excluded.model,
           updated_ms = excluded.updated_ms",
        params![
            job.as_str(),
            step.as_str(),
            StepStatus::Queued.as_str(),
            agent.as_str(),
            model,
            ts_ms,
        ],
    )
    .map_err(store_err)?;
    Ok(())
}

pub(crate) fn get_step_rows(conn: &Connection, job: &JobId) -> Result<Vec<StepRow>> {
    let mut stmt = conn
        .prepare(
            "SELECT job_id, step_id, status, skipped, attempt, agent, model, tokens_total
             FROM job_steps
             WHERE job_id = ?1
             ORDER BY rowid ASC",
        )
        .map_err(store_err)?;

    let rows = stmt
        .query_map(params![job.as_str()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, i64>(7)?,
            ))
        })
        .map_err(store_err)?;

    let mut out = Vec::new();
    for item in rows {
        let (job_raw, step_raw, status_raw, skipped_raw, attempt_raw, agent_raw, model, tokens_raw) =
            item.map_err(store_err)?;
        let agent = agent_raw.as_deref().map(AgentKind::from_str).transpose()?;
        out.push(StepRow {
            job: JobId::new(job_raw)?,
            step: StepId::new(step_raw)?,
            status: StepStatus::from_str(&status_raw)?,
            skipped: skipped_raw != 0,
            attempt: u32::try_from(attempt_raw).unwrap_or(0),
            agent,
            model,
            tokens_total: u64::try_from(tokens_raw).unwrap_or(0),
        });
    }

    Ok(out)
}
