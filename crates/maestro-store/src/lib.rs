mod approvals;
mod controls;
mod events;
mod idempotency;
mod jobs;
mod migrate;
mod sessions;
mod steps;

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use maestro_core::{
    now_ms, sanitize_step_detail, sha256_hex, truncate_log_line, AgentKind, Control, ControlOrigin,
    ControlQueue, ControlRow, ErrorCode, Event, EventEnvelope, EventSink, IdempotencyLedger,
    IdempotencyState, JobId, JobStatus, MaestroError, Profile, ProjectId, Result, SessionRegistry,
    StepId, LOG_LINE_MAX_CHARS,
};
use rusqlite::{Connection, TransactionBehavior};

pub use approvals::{ApprovalRow, ApprovalStatus};
pub use jobs::JobRow;
use migrate::store_err;
pub use steps::StepRow;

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

    pub fn schema_version(&self) -> Result<u32> {
        let conn = self.lock_conn()?;
        migrate::read_schema_version(&conn)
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

    pub fn create_job_with_runner(
        &self,
        project: &ProjectId,
        job: &JobId,
        workflow: &str,
        pid: u32,
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(store_err)?;
        let ts = now_ms();

        jobs::insert_job_with_runner(&tx, project, job, workflow, pid, ts)?;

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

    /// Atomically creates a new job with runner metadata inside an `IMMEDIATE` SQLite transaction.
    ///
    /// - When `single_live_for_workflow` is `true` (e.g. `ask`), rejects creation with
    ///   `PolicyDenied` if any live job already exists for `(project, workflow)` (no `LIMIT`).
    /// - When `retry_of` is `Some(orig)`, verifies `orig` belongs to `project` and is `blocked`,
    ///   transitions `orig` from `blocked -> cancelled` in the same transaction, and emits
    ///   `Event::JobStatusChanged` so the same blocked job cannot be retried twice.
    pub fn create_job_with_runner_atomic(
        &self,
        project: &ProjectId,
        job: &JobId,
        workflow: &str,
        pid: u32,
        single_live_for_workflow: bool,
        retry_of: Option<&JobId>,
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(store_err)?;
        let ts = now_ms();

        if single_live_for_workflow && jobs::has_live_workflow(&tx, project, workflow)? {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                format!("ya hay un pedido corriendo en {project}"),
            ));
        }

        if let Some(orig) = retry_of {
            let orig_row = jobs::get_job(&tx, orig)?.ok_or_else(|| {
                MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    format!("el job '{orig}' no existe en el perfil '{}'", self.profile),
                )
            })?;
            if orig_row.project != *project {
                return Err(MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    format!(
                        "el job '{orig}' pertenece al proyecto '{}', no a '{project}'",
                        orig_row.project
                    ),
                ));
            }
            if orig_row.status != JobStatus::Blocked {
                return Err(MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    format!(
                        "el job '{orig}' no está bloqueado (estado: {})",
                        orig_row.status
                    ),
                ));
            }
            jobs::apply_status_change(&tx, orig, JobStatus::Blocked, JobStatus::Cancelled, ts)?;
            let cancel_env = EventEnvelope {
                seq: None,
                ts_ms: ts,
                profile: self.profile,
                project: project.clone(),
                job: Some(orig.clone()),
                step: None,
                event: Event::JobStatusChanged {
                    from: JobStatus::Blocked,
                    to: JobStatus::Cancelled,
                },
            };
            events::insert_event(&tx, &cancel_env)?;
        }

        jobs::insert_job_with_runner(&tx, project, job, workflow, pid, ts)?;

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

    /// Returns `true` when any live job exists for `(project, workflow)` without row limits.
    pub fn has_live_workflow(&self, project: &ProjectId, workflow: &str) -> Result<bool> {
        let conn = self.lock_conn()?;
        jobs::has_live_workflow(&conn, project, workflow)
    }

    pub fn heartbeat(&self, job: &JobId, pid: u32) -> Result<()> {
        let conn = self.lock_conn()?;
        jobs::update_heartbeat(&conn, job, pid, now_ms())
    }

    pub fn stale_jobs(&self, now_ms: i64, stale_after_ms: i64) -> Result<Vec<JobRow>> {
        let conn = self.lock_conn()?;
        jobs::list_stale_jobs(&conn, now_ms, stale_after_ms)
    }

    pub fn jobs(&self, project: Option<&ProjectId>, limit: usize) -> Result<Vec<JobRow>> {
        let conn = self.lock_conn()?;
        jobs::list_jobs(&conn, project, limit)
    }

    pub fn job(&self, job: &JobId) -> Result<Option<JobRow>> {
        let conn = self.lock_conn()?;
        jobs::get_job(&conn, job)
    }

    pub fn step_rows(&self, job: &JobId) -> Result<Vec<StepRow>> {
        let conn = self.lock_conn()?;
        steps::get_step_rows(&conn, job)
    }

    pub fn pending_approvals(&self, project: Option<&ProjectId>) -> Result<Vec<ApprovalRow>> {
        let conn = self.lock_conn()?;
        approvals::list_pending_approvals(&conn, project)
    }

    pub fn approval(&self, id: &str) -> Result<Option<ApprovalRow>> {
        let conn = self.lock_conn()?;
        approvals::get_approval(&conn, id)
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

    /// Returns the last non-cancelled `Event::StepFinished` failure `(code, detail)` for `job`.
    pub fn last_step_failure(&self, job: &JobId) -> Result<Option<(ErrorCode, Option<String>)>> {
        let conn = self.lock_conn()?;
        events::query_last_step_failure(&conn, job)
    }
}

fn require_job_id<'a>(job: Option<&'a JobId>, kind: &str) -> Result<&'a JobId> {
    job.ok_or_else(|| {
        MaestroError::new(
            ErrorCode::WorkflowInvalid,
            format!("{kind} event requires a job id"),
        )
    })
}

fn require_job_and_step_ids<'a>(
    job: Option<&'a JobId>,
    step: Option<&'a StepId>,
    kind: &str,
) -> Result<(&'a JobId, &'a StepId)> {
    let job_id = require_job_id(job, kind)?;
    let step_id = step.ok_or_else(|| {
        MaestroError::new(
            ErrorCode::WorkflowInvalid,
            format!("{kind} event requires a step id"),
        )
    })?;
    Ok((job_id, step_id))
}

fn redact_approval_summary_for_event(summary: &str) -> String {
    if let Some(rest) = summary.strip_prefix("comando: ") {
        let digest = sha256_hex(rest);
        let short = digest.get(..8).unwrap_or(&digest);
        return format!("comando: <sha256:{short}>");
    }
    if let Some(rest) = summary.strip_prefix("permiso: ") {
        let redacted = rest
            .split(", ")
            .map(redact_tool_rule_entry)
            .collect::<Vec<_>>()
            .join(", ");
        return format!("permiso: {redacted}");
    }
    summary.to_owned()
}

fn redact_tool_rule_entry(entry: &str) -> String {
    if let Some((name, rest)) = entry.split_once('(') {
        let spec = rest.strip_suffix(')').unwrap_or(rest);
        let digest = sha256_hex(spec);
        let short = digest.get(..8).unwrap_or(&digest);
        return format!("{name}(<sha256:{short}>)");
    }
    entry.to_owned()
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
        if let Event::StepFinished { detail, .. } = &mut e.event {
            *detail = detail.as_deref().and_then(sanitize_step_detail);
        }

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(store_err)?;

        let job_ref = e.job.as_ref();
        let step_ref = e.step.as_ref();
        let project_ref = &e.project;
        let ts_ms = e.ts_ms;

        match &mut e.event {
            Event::JobCreated { workflow } => {
                let job_id = require_job_id(job_ref, "job_created")?;
                let inserted = jobs::ensure_job_exists(&tx, project_ref, job_id, workflow, ts_ms)?;
                if !inserted {
                    let existing = events::find_job_created_seq(&tx, job_id)?;
                    if let Some(existing_seq) = existing {
                        tx.commit().map_err(store_err)?;
                        return Ok(existing_seq);
                    }
                }
            }
            Event::JobStatusChanged { from, to } => {
                let job_id = require_job_id(job_ref, "job_status_changed")?;
                jobs::apply_status_change(&tx, job_id, *from, *to, ts_ms)?;
            }
            Event::StepStatusChanged { from, to } => {
                let (job_id, step_id) =
                    require_job_and_step_ids(job_ref, step_ref, "step_status_changed")?;
                steps::apply_step_status_change(&tx, job_id, step_id, *from, *to, ts_ms)?;
            }
            Event::StepSkipped { .. } => {
                let (job_id, step_id) =
                    require_job_and_step_ids(job_ref, step_ref, "step_skipped")?;
                steps::apply_step_skipped(&tx, job_id, step_id, ts_ms)?;
            }
            Event::TokenUsage { usage, .. } => {
                if let (Some(job_id), Some(step_id)) = (job_ref, step_ref) {
                    steps::apply_token_usage(&tx, job_id, step_id, usage, ts_ms)?;
                }
            }
            Event::AgentInit { agent, model, .. } => {
                if let (Some(job_id), Some(step_id)) = (job_ref, step_ref) {
                    steps::apply_agent_init(&tx, job_id, step_id, *agent, model, ts_ms)?;
                }
            }
            Event::ApprovalRequested { id, summary } => {
                let (job_id, step_id) =
                    require_job_and_step_ids(job_ref, step_ref, "approval_requested")?;
                let bounded = truncate_log_line(summary);
                approvals::insert_approval(&tx, id, job_id, step_id, &bounded, ts_ms)?;
                *summary = redact_approval_summary_for_event(&bounded);
            }
            Event::ApprovalResolved { id, approved } => {
                approvals::resolve_approval(&tx, id, *approved, ts_ms)?;
            }
            _ => {}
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

impl ControlQueue for Store {
    fn enqueue(&self, job: &JobId, c: Control, origin: ControlOrigin) -> Result<i64> {
        let mut conn = self.lock_conn()?;
        controls::enqueue_control(&mut conn, job, c, origin, now_ms())
    }

    fn pending(&self, job: &JobId) -> Result<Vec<ControlRow>> {
        let conn = self.lock_conn()?;
        controls::list_pending_controls(&conn, job)
    }

    fn consume(&self, id: i64) -> Result<()> {
        let conn = self.lock_conn()?;
        controls::consume_control(&conn, id, now_ms())
    }
}

impl IdempotencyLedger for Store {
    fn begin(
        &self,
        project: &ProjectId,
        key: &str,
        job: &JobId,
        step: &StepId,
    ) -> Result<IdempotencyState> {
        let mut conn = self.lock_conn()?;
        idempotency::begin_idempotency(&mut conn, project, key, job, step, now_ms())
    }

    fn restart(&self, project: &ProjectId, key: &str, job: &JobId, step: &StepId) -> Result<()> {
        let conn = self.lock_conn()?;
        idempotency::restart_idempotency(&conn, project, key, job, step, now_ms())
    }

    fn complete(&self, project: &ProjectId, key: &str) -> Result<()> {
        let conn = self.lock_conn()?;
        idempotency::complete_idempotency(&conn, project, key, now_ms())
    }

    fn abort(&self, project: &ProjectId, key: &str, job: &JobId) -> Result<()> {
        let conn = self.lock_conn()?;
        idempotency::abort_idempotency(&conn, project, key, job)
    }
}
