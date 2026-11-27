mod approvals;
mod controls;
mod events;
mod idempotency;
mod jobs;
mod locks;
mod migrate;
mod sessions;
mod steps;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use maestro_core::{
    now_ms, sha256_hex, truncate_log_line, AgentKind, Control, ControlOrigin, ControlQueue,
    ControlRow, ErrorCode, Event, EventEnvelope, EventSink, IdempotencyLedger, IdempotencyState,
    JobId, MaestroError, Profile, ProjectId, Result, SessionRegistry, StepId, LOG_LINE_MAX_CHARS,
};
use rusqlite::{Connection, TransactionBehavior};

pub use approvals::{ApprovalRow, ApprovalStatus};
pub use jobs::{JobRow, QUEUED_NO_HEARTBEAT_STALE_MS};
pub use locks::{LockConflict, RepoLockRow};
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
                ticket: None,
                repos: Vec::new(),
                cwd_repo: None,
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
                ticket: None,
                repos: Vec::new(),
                cwd_repo: None,
            },
        };
        events::insert_event(&tx, &envelope)?;

        tx.commit().map_err(store_err)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_job_locked(
        &self,
        project: &ProjectId,
        job: &JobId,
        workflow: &str,
        runner_pid: u32,
        ticket: Option<&str>,
        repos: &[(String, PathBuf)],
        cwd_repo: Option<&str>,
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(store_err)?;
        let ts = now_ms();

        if let Some(tk) = ticket {
            if let Some(existing_job) = jobs::live_job_for_ticket(&tx, tk)? {
                return Err(MaestroError::new(
                    ErrorCode::TicketBusy,
                    format!("ya hay un job vivo para {tk} ({existing_job})"),
                ));
            }
        }

        locks::check_locks_available(&tx, repos)?;

        let repo_names: Vec<String> = repos.iter().map(|(n, _)| n.clone()).collect();
        let repo_paths: BTreeMap<String, PathBuf> =
            repos.iter().map(|(n, p)| (n.clone(), p.clone())).collect();

        jobs::insert_job_v3(
            &tx,
            project,
            job,
            workflow,
            Some(runner_pid),
            Some(ts),
            ts,
            ticket,
            &repo_names,
            cwd_repo,
            &repo_paths,
        )?;

        locks::insert_repo_locks_in_tx(&tx, job, project, ticket, repos, ts)?;

        let envelope = EventEnvelope {
            seq: None,
            ts_ms: ts,
            profile: self.profile,
            project: project.clone(),
            job: Some(job.clone()),
            step: None,
            event: Event::JobCreated {
                workflow: workflow.to_owned(),
                ticket: ticket.map(str::to_owned),
                repos: repo_names,
                cwd_repo: cwd_repo.map(str::to_owned),
            },
        };
        events::insert_event(&tx, &envelope)?;

        tx.commit().map_err(store_err)
    }

    pub fn acquire_repo_locks(
        &self,
        job: &JobId,
        project: &ProjectId,
        ticket: Option<&str>,
        repos: &[(String, PathBuf)],
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(store_err)?;
        let ts = now_ms();
        locks::check_locks_available(&tx, repos)?;
        locks::insert_repo_locks_in_tx(&tx, job, project, ticket, repos, ts)?;
        tx.commit().map_err(store_err)
    }

    pub fn release_repo_locks(&self, job: &JobId) -> Result<()> {
        let conn = self.lock_conn()?;
        locks::release_repo_locks_conn(&conn, job)
    }

    pub fn live_job_for_ticket(&self, ticket_key: &str) -> Result<Option<JobId>> {
        let conn = self.lock_conn()?;
        jobs::live_job_for_ticket(&conn, ticket_key)
    }

    pub fn repo_locks(&self) -> Result<Vec<RepoLockRow>> {
        let conn = self.lock_conn()?;
        locks::list_repo_locks(&conn)
    }

    pub fn is_repo_locked(&self, canonical_path: &Path) -> Result<Option<RepoLockRow>> {
        let conn = self.lock_conn()?;
        locks::get_repo_lock(&conn, canonical_path)
    }

    pub fn jobs_for_ticket(
        &self,
        ticket: &str,
        project: Option<&ProjectId>,
        limit: usize,
    ) -> Result<Vec<JobRow>> {
        let conn = self.lock_conn()?;
        jobs::list_jobs_filtered(&conn, project, Some(ticket), limit)
    }

    pub fn last_blocked_job_for_repo(
        &self,
        project: &ProjectId,
        repo_name: &str,
    ) -> Result<Option<JobId>> {
        let conn = self.lock_conn()?;
        jobs::last_blocked_job_for_repo(&conn, project, repo_name)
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
    let (prefix, body) = match summary.strip_prefix('[') {
        Some(rest) => match rest.split_once("] ") {
            Some((repo, after)) if !repo.is_empty() && !repo.contains('[') => (Some(repo), after),
            _ => (None, summary),
        },
        None => (None, summary),
    };

    let redacted_body = if let Some(rest) = body.strip_prefix("comando: ") {
        let digest = sha256_hex(rest);
        let short = digest.get(..8).unwrap_or(&digest);
        format!("comando: <sha256:{short}>")
    } else if let Some(rest) = body.strip_prefix("permiso: ") {
        let redacted = rest
            .split(", ")
            .map(redact_tool_rule_entry)
            .collect::<Vec<_>>()
            .join(", ");
        format!("permiso: {redacted}")
    } else {
        body.to_owned()
    };

    match prefix {
        Some(repo) => format!("[{repo}] {redacted_body}"),
        None => redacted_body,
    }
}

fn redact_tool_rule_entry(entry: &str) -> String {
    let (prefix, body) = match entry.strip_prefix('[') {
        Some(rest) => match rest.split_once("] ") {
            Some((repo, after)) if !repo.is_empty() && !repo.contains('[') => (Some(repo), after),
            _ => (None, entry),
        },
        None => (None, entry),
    };
    let redacted = if let Some((name, rest)) = body.split_once('(') {
        let spec = rest.strip_suffix(')').unwrap_or(rest);
        let digest = sha256_hex(spec);
        let short = digest.get(..8).unwrap_or(&digest);
        format!("{name}(<sha256:{short}>)")
    } else {
        body.to_owned()
    };
    match prefix {
        Some(repo) => format!("[{repo}] {redacted}"),
        None => redacted,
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

        let job_ref = e.job.as_ref();
        let step_ref = e.step.as_ref();
        let project_ref = &e.project;
        let ts_ms = e.ts_ms;

        match &mut e.event {
            Event::JobCreated {
                workflow,
                ticket,
                repos,
                cwd_repo,
            } => {
                let job_id = require_job_id(job_ref, "job_created")?;
                let inserted = jobs::ensure_job_exists(
                    &tx,
                    project_ref,
                    job_id,
                    workflow,
                    ts_ms,
                    ticket.as_deref(),
                    repos,
                    cwd_repo.as_deref(),
                )?;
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
                if to.is_terminal() {
                    locks::release_repo_locks_in_tx(&tx, job_id)?;
                }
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
