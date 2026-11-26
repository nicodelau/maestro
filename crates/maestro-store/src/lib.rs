mod events;
mod jobs;
mod migrate;
mod sessions;

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use maestro_core::{
    now_ms, truncate_log_line, AgentKind, ErrorCode, Event, EventEnvelope, EventSink, JobId,
    MaestroError, Profile, ProjectId, Result, SessionRegistry, StepId, LOG_LINE_MAX_CHARS,
};
use rusqlite::Connection;

pub use jobs::JobRow;
use migrate::store_err;

pub struct Store {
    conn: Mutex<Connection>,
    profile: Profile,
}

impl Store {
    pub fn open(path: &Path, profile: Profile) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(store_err)?;
            }
        }
        let mut conn = Connection::open(path).map_err(store_err)?;
        migrate::configure_connection(&conn)?;
        migrate::init_or_verify(&mut conn, profile)?;
        Ok(Self {
            conn: Mutex::new(conn),
            profile,
        })
    }

    pub fn open_in_memory(profile: Profile) -> Result<Self> {
        let mut conn = Connection::open_in_memory().map_err(store_err)?;
        migrate::configure_connection(&conn)?;
        migrate::init_or_verify(&mut conn, profile)?;
        Ok(Self {
            conn: Mutex::new(conn),
            profile,
        })
    }

    pub fn profile(&self) -> Profile {
        self.profile
    }

    fn lock_conn(&self) -> Result<MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| MaestroError::new(ErrorCode::StoreError, "store mutex poisoned"))
    }

    pub fn create_job(&self, project: &ProjectId, job: &JobId, workflow: &str) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(store_err)?;
        let ts = now_ms();

        jobs::insert_job(&tx, project, job, workflow, ts)?;

        let envelope = EventEnvelope {
            seq: None,
            ts_ms: ts,
            profile: self.profile,
            project: project.clone(),
            job: Some(job.clone()),
            step: None,
            event: Event::JobCreated {
                workflow: workflow.to_owned(),
            },
        };
        events::insert_event(&tx, &envelope)?;

        tx.commit().map_err(store_err)
    }

    pub fn job(&self, job: &JobId) -> Result<Option<JobRow>> {
        let conn = self.lock_conn()?;
        jobs::get_job(&conn, job)
    }

    pub fn events_for_project(
        &self,
        project: &ProjectId,
        after_seq: i64,
        limit: usize,
    ) -> Result<Vec<EventEnvelope>> {
        let conn = self.lock_conn()?;
        events::query_events_for_project(&conn, project, after_seq, limit)
    }
}

impl EventSink for Store {
    fn append(&self, mut e: EventEnvelope) -> Result<i64> {
        if e.profile != self.profile {
            return Err(MaestroError::new(
                ErrorCode::ProfileMismatch,
                format!(
                    "event profile '{}' does not match store profile '{}'",
                    e.profile, self.profile
                ),
            ));
        }

        if let Event::LogLine { text, .. } = &mut e.event {
            if text.chars().count() > LOG_LINE_MAX_CHARS {
                *text = truncate_log_line(text);
            }
        }

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(store_err)?;

        if let Event::JobStatusChanged { from, to } = e.event {
            let job_id = e.job.as_ref().ok_or_else(|| {
                MaestroError::new(
                    ErrorCode::WorkflowInvalid,
                    "job_status_changed event requires a job id",
                )
            })?;
            jobs::apply_status_change(&tx, job_id, from, to, e.ts_ms)?;
        }

        let seq = events::insert_event(&tx, &e)?;
        tx.commit().map_err(store_err)?;
        Ok(seq)
    }
}

impl SessionRegistry for Store {
    fn is_recorded(&self, agent: AgentKind, external_id: &str) -> Result<bool> {
        let conn = self.lock_conn()?;
        sessions::is_session_recorded(&conn, agent, external_id)
    }

    fn record(
        &self,
        agent: AgentKind,
        external_id: &str,
        project: &ProjectId,
        job: &JobId,
        step: &StepId,
        model: &str,
    ) -> Result<()> {
        let conn = self.lock_conn()?;
        sessions::record_session(
            &conn,
            agent,
            external_id,
            project,
            job,
            step,
            model,
            now_ms(),
        )
    }
}
