use maestro_core::{AgentKind, ErrorCode, JobId, MaestroError, ProjectId, Result, StepId};
use rusqlite::{params, Connection, OptionalExtension};

use crate::migrate::store_err;

pub(crate) fn is_session_recorded(
    conn: &Connection,
    agent: AgentKind,
    external_id: &str,
) -> Result<bool> {
    let found = conn
        .query_row(
            "SELECT 1 FROM agent_sessions WHERE agent = ?1 AND external_id = ?2 LIMIT 1",
            params![agent.as_str(), external_id],
            |_| Ok(()),
        )
        .optional()
        .map_err(store_err)?;

    Ok(found.is_some())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn record_session(
    conn: &Connection,
    agent: AgentKind,
    external_id: &str,
    project: &ProjectId,
    job: &JobId,
    step: &StepId,
    model: &str,
    created_ms: i64,
) -> Result<()> {
    if agent == AgentKind::Grok {
        return Err(MaestroError::new(
            ErrorCode::AdapterUnsupported,
            "grok sessions cannot be recorded",
        ));
    }

    conn.execute(
        "INSERT INTO agent_sessions (agent, external_id, project_id, job_id, step_id, model, created_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(agent, external_id) DO UPDATE SET
           project_id = excluded.project_id,
           job_id = excluded.job_id,
           step_id = excluded.step_id,
           model = excluded.model",
        params![
            agent.as_str(),
            external_id,
            project.as_str(),
            job.as_str(),
            step.as_str(),
            model,
            created_ms,
        ],
    )
    .map_err(store_err)?;

    Ok(())
}
