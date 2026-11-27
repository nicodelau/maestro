use std::collections::{BTreeMap, VecDeque};

use maestro_core::{
    AgentKind, Event, EventEnvelope, JobId, JobStatus, NotifyKind, ProjectId, QuotaSnapshot,
    SkipReason, StepId, StepStatus, ThemeIcons, TokenUsage,
};

use crate::jira::sanitize_inline;

const MAX_LOG_LINES: usize = 200;
const MS_PER_DAY: i64 = 86_400_000;

#[derive(Debug, Clone, PartialEq)]
pub struct AgentRow {
    pub agent: AgentKind,
    pub model: String,
    pub external_session_id: String,
    pub status: JobStatus,
    pub quota_pct: Option<f64>,
    pub seven_day_pct: Option<f64>,
    pub fell_back: bool,
    pub fallback_from: Option<AgentKind>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowRow {
    pub job_id: Option<JobId>,
    pub name: String,
    pub status: JobStatus,
    pub current_step: Option<StepId>,
    pub ticket: Option<String>,
    pub repos: Vec<String>,
    pub cwd_repo: Option<String>,
}

/// Summary row for a job observed in a project's event stream (§4.3, §11.3, F2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRow {
    pub job_id: JobId,
    pub workflow: String,
    pub status: JobStatus,
    pub ticket: Option<String>,
    pub repos: Vec<String>,
    pub cwd_repo: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepRow {
    pub step: StepId,
    pub status: StepStatus,
    pub skipped: bool,
    pub skip_reason: Option<SkipReason>,
    pub attempt: u32,
    pub agent: Option<AgentKind>,
    pub model: Option<String>,
    pub tokens: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct QuotaMeter {
    pub status: String,
    pub rate_limit_type: Option<String>,
    pub resets_at: Option<i64>,
    pub five_hour: Option<f64>,
    pub seven_day: Option<f64>,
    pub observed_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactRow {
    pub job: Option<JobId>,
    pub step: Option<StepId>,
    pub rel_path: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TokenPanel {
    pub step_tokens: u64,
    pub job_tokens: u64,
    pub today_tokens: u64,
    pub total_usage: TokenUsage,
    pub by_agent: BTreeMap<AgentKind, TokenUsage>,
    pub quota: Option<QuotaSnapshot>,
    today_day: Option<i64>,
    last_token_step: Option<StepId>,
}

impl TokenPanel {
    pub fn tokens_for_agent(&self, agent: AgentKind) -> u64 {
        self.by_agent.get(&agent).map_or(0, |u| u.total)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRow {
    pub id: String,
    pub summary: String,
    pub step: Option<StepId>,
    pub job: Option<JobId>,
    pub denied_tools: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabBadge {
    Running,
    Approvals(u32),
    Failed,
    Done,
    Idle,
}

impl TabBadge {
    pub fn symbol(self, icons: &ThemeIcons) -> String {
        match self {
            Self::Running => icons.running.clone(),
            Self::Approvals(n) => format!("{}{n}", icons.approval),
            Self::Failed => icons.failed.clone(),
            Self::Done => icons.done.clone(),
            Self::Idle => icons.idle.clone(),
        }
    }
}

/// Event-sourced projection of a single project's state for the TUI.
#[derive(Debug, Clone)]
pub struct ProjectView {
    pub agents: Vec<AgentRow>,
    pub workflow: Option<WorkflowRow>,
    pub jobs: Vec<JobRow>,
    pub steps: Vec<StepRow>,
    pub log: VecDeque<String>,
    pub tokens: TokenPanel,
    pub quota_meter: Option<QuotaMeter>,
    pub approvals: Vec<ApprovalRow>,
    pub artifacts: Vec<ArtifactRow>,
    pub last_notification: Option<(NotifyKind, bool)>,
    pub badge: TabBadge,
    pub last_seq: i64,
    project: Option<ProjectId>,
    latest_job_status: Option<JobStatus>,
    has_failure: bool,
    pending_denied_tools: BTreeMap<Option<StepId>, Vec<String>>,
}

impl PartialEq for ProjectView {
    fn eq(&self, other: &Self) -> bool {
        self.agents == other.agents
            && self.workflow == other.workflow
            && self.jobs == other.jobs
            && self.steps == other.steps
            && self.log == other.log
            && self.tokens == other.tokens
            && self.quota_meter == other.quota_meter
            && self.approvals == other.approvals
            && self.artifacts == other.artifacts
            && self.last_notification == other.last_notification
            && self.badge == other.badge
            && self.last_seq == other.last_seq
            && self.latest_job_status == other.latest_job_status
            && self.has_failure == other.has_failure
            && self.pending_denied_tools == other.pending_denied_tools
    }
}

impl Default for ProjectView {
    fn default() -> Self {
        Self {
            agents: Vec::new(),
            workflow: None,
            jobs: Vec::new(),
            steps: Vec::new(),
            log: VecDeque::new(),
            tokens: TokenPanel::default(),
            quota_meter: None,
            approvals: Vec::new(),
            artifacts: Vec::new(),
            last_notification: None,
            badge: TabBadge::Idle,
            last_seq: 0,
            project: None,
            latest_job_status: None,
            has_failure: false,
            pending_denied_tools: BTreeMap::new(),
        }
    }
}

impl ProjectView {
    pub fn for_project(project: ProjectId) -> Self {
        Self {
            project: Some(project),
            ..Self::default()
        }
    }

    pub fn project(&self) -> Option<&ProjectId> {
        self.project.as_ref()
    }

    pub fn step_row(&self, step: &StepId) -> Option<&StepRow> {
        self.steps.iter().find(|r| &r.step == step)
    }

    pub fn has_live_jobs(&self) -> bool {
        matches!(self.badge, TabBadge::Running | TabBadge::Approvals(_))
            || self.workflow.as_ref().is_some_and(|wf| wf.status.is_live())
            || self.jobs.iter().any(|j| j.status.is_live())
    }

    pub fn has_live_ask(&self) -> bool {
        self.workflow
            .as_ref()
            .is_some_and(|wf| wf.name == "ask" && wf.status.is_live())
    }

    pub fn push_log_line(&mut self, line: String) {
        if self.log.len() >= MAX_LOG_LINES {
            self.log.pop_front();
        }
        self.log.push_back(line);
    }

    pub fn fold(project: &ProjectId, events: &[EventEnvelope]) -> Self {
        let mut view = Self::for_project(project.clone());
        view.apply_events(project, events);
        view
    }

    pub fn apply_events(&mut self, project: &ProjectId, events: &[EventEnvelope]) {
        match &self.project {
            Some(bound) if bound != project => return,
            Some(_) => {}
            None => self.project = Some(project.clone()),
        }
        for env in events.iter().filter(|e| &e.project == project) {
            self.apply_event(env);
        }
        self.recompute_badge();
    }

    pub fn apply(&mut self, env: &EventEnvelope) {
        match &self.project {
            Some(bound) if bound != &env.project => return,
            Some(_) => {}
            None => self.project = Some(env.project.clone()),
        }
        self.apply_event(env);
        self.recompute_badge();
    }

    fn ensure_step_mut(&mut self, step: &StepId) -> &mut StepRow {
        if let Some(pos) = self.steps.iter().position(|r| &r.step == step) {
            &mut self.steps[pos]
        } else {
            self.steps.push(StepRow {
                step: step.clone(),
                status: StepStatus::Queued,
                skipped: false,
                skip_reason: None,
                attempt: 0,
                agent: None,
                model: None,
                tokens: 0,
            });
            let idx = self.steps.len() - 1;
            &mut self.steps[idx]
        }
    }

    fn apply_event(&mut self, env: &EventEnvelope) {
        if let Some(seq) = env.seq {
            self.last_seq = self.last_seq.max(seq);
        }

        match &env.event {
            Event::JobCreated {
                workflow,
                ticket,
                repos,
                cwd_repo,
            } => {
                let clean_ticket = ticket
                    .as_deref()
                    .map(sanitize_inline)
                    .filter(|s| !s.is_empty());
                let clean_repos: Vec<String> = repos
                    .iter()
                    .map(|r| sanitize_inline(r))
                    .filter(|s| !s.is_empty())
                    .collect();
                let clean_cwd_repo = cwd_repo
                    .as_deref()
                    .map(sanitize_inline)
                    .filter(|s| !s.is_empty());

                self.workflow = Some(WorkflowRow {
                    job_id: env.job.clone(),
                    name: workflow.clone(),
                    status: JobStatus::Queued,
                    current_step: None,
                    ticket: clean_ticket.clone(),
                    repos: clean_repos.clone(),
                    cwd_repo: clean_cwd_repo.clone(),
                });
                if let Some(job_id) = &env.job {
                    if let Some(existing) = self.jobs.iter_mut().find(|j| &j.job_id == job_id) {
                        existing.workflow = workflow.clone();
                        existing.status = JobStatus::Queued;
                        existing.ticket = clean_ticket;
                        existing.repos = clean_repos;
                        existing.cwd_repo = clean_cwd_repo;
                    } else {
                        self.jobs.push(JobRow {
                            job_id: job_id.clone(),
                            workflow: workflow.clone(),
                            status: JobStatus::Queued,
                            ticket: clean_ticket,
                            repos: clean_repos,
                            cwd_repo: clean_cwd_repo,
                        });
                    }
                }
                self.steps.clear();
                self.artifacts.clear();
                self.pending_denied_tools.clear();
                self.latest_job_status = Some(JobStatus::Queued);
                self.has_failure = false;
                self.tokens.step_tokens = 0;
                self.tokens.job_tokens = 0;
                self.tokens.last_token_step = None;
            }
            Event::JobStatusChanged { from: _, to } => {
                if let Some(job_id) = &env.job {
                    if let Some(row) = self.jobs.iter_mut().find(|j| &j.job_id == job_id) {
                        row.status = *to;
                    }
                }
                if let Some(wf) = &mut self.workflow {
                    if env.job.is_none() || wf.job_id == env.job {
                        wf.status = *to;
                    }
                }
                self.latest_job_status = Some(*to);
                if *to == JobStatus::Blocked {
                    self.has_failure = true;
                }
                if matches!(
                    to,
                    JobStatus::Done | JobStatus::Blocked | JobStatus::Cancelled
                ) {
                    for agent in &mut self.agents {
                        if agent.status == JobStatus::Running {
                            agent.status = *to;
                        }
                    }
                }
            }
            Event::StepStatusChanged { from, to } => {
                if let Some(step) = &env.step {
                    if let Some(wf) = &mut self.workflow {
                        wf.current_step = Some(step.clone());
                    }
                    let started = *from == StepStatus::Queued && *to == StepStatus::Running;
                    {
                        let row = self.ensure_step_mut(step);
                        row.status = *to;
                        if started {
                            row.attempt = row.attempt.saturating_add(1);
                        }
                    }
                    if started {
                        self.tokens.step_tokens = 0;
                        self.tokens.last_token_step = Some(step.clone());
                    }
                }
                if *to == JobStatus::Blocked {
                    self.has_failure = true;
                }
            }
            Event::StepSkipped { reason } => {
                if let Some(step) = &env.step {
                    let row = self.ensure_step_mut(step);
                    row.skipped = true;
                    row.skip_reason = Some(*reason);
                }
            }
            Event::ProcessSpawned { .. } => {}
            Event::ProcessExited { pid: _, exit } => {
                if exit.timed_out || exit.cancelled || exit.code.is_some_and(|c| c != 0) {
                    self.has_failure = true;
                }
            }
            Event::AgentInit {
                agent,
                model,
                external_session_id,
                permission_mode: _,
            } => {
                let existing = self.agents.iter_mut().find(|row| {
                    row.agent == *agent
                        && (row.external_session_id == *external_session_id
                            || (row.external_session_id.is_empty() && row.fell_back))
                });
                if let Some(row) = existing {
                    row.model = model.clone();
                    row.external_session_id = external_session_id.clone();
                    row.status = JobStatus::Running;
                } else {
                    let (quota_pct, seven_day_pct) = match (*agent, &self.quota_meter) {
                        (AgentKind::Claude, Some(q)) => (q.five_hour, q.seven_day),
                        _ => (None, None),
                    };
                    self.agents.push(AgentRow {
                        agent: *agent,
                        model: model.clone(),
                        external_session_id: external_session_id.clone(),
                        status: JobStatus::Running,
                        quota_pct,
                        seven_day_pct,
                        fell_back: false,
                        fallback_from: None,
                    });
                }
                if let Some(step) = &env.step {
                    let row = self.ensure_step_mut(step);
                    row.agent = Some(*agent);
                    row.model = Some(model.clone());
                }
            }
            Event::LogLine { agent, text } => {
                let line = match agent {
                    Some(kind) => format!("[{kind}] {text}"),
                    None => text.clone(),
                };
                self.push_log_line(line);
            }
            Event::TokenUsage { agent, usage } => {
                if env.step != self.tokens.last_token_step {
                    self.tokens.step_tokens = 0;
                    self.tokens.last_token_step = env.step.clone();
                }
                self.tokens.step_tokens = self.tokens.step_tokens.saturating_add(usage.total);
                self.tokens.job_tokens = self.tokens.job_tokens.saturating_add(usage.total);
                self.tokens.total_usage += *usage;
                *self.tokens.by_agent.entry(*agent).or_default() += *usage;

                let day = env.ts_ms.div_euclid(MS_PER_DAY);
                match self.tokens.today_day {
                    None => {
                        self.tokens.today_day = Some(day);
                        self.tokens.today_tokens = usage.total;
                    }
                    Some(cur) if day > cur => {
                        self.tokens.today_day = Some(day);
                        self.tokens.today_tokens = usage.total;
                    }
                    Some(cur) if day == cur => {
                        let next = self.tokens.today_tokens.saturating_add(usage.total);
                        self.tokens.today_tokens = next;
                    }
                    Some(_) => {}
                }

                if let Some(step) = &env.step {
                    let row = self.ensure_step_mut(step);
                    row.tokens = row.tokens.saturating_add(usage.total);
                }
            }
            Event::QuotaObserved { agent, quota } => {
                if *agent == AgentKind::Claude {
                    self.tokens.quota = Some(quota.clone());
                    self.quota_meter = Some(QuotaMeter {
                        status: quota.status.clone(),
                        rate_limit_type: quota.rate_limit_type.clone(),
                        resets_at: quota.resets_at,
                        five_hour: quota.five_hour,
                        seven_day: quota.seven_day,
                        observed_ms: env.ts_ms,
                    });
                }
                for row in &mut self.agents {
                    if row.agent == *agent {
                        row.quota_pct = quota.five_hour;
                        row.seven_day_pct = quota.seven_day;
                    }
                }
            }
            Event::PermissionDenied { agent: _, tools } => {
                let key = env.step.clone();
                self.pending_denied_tools.insert(key, tools.clone());
            }
            Event::FallbackTriggered {
                from,
                from_model: _,
                to,
                to_model,
                code: _,
            } => {
                let existing = self.agents.iter_mut().rev().find(|r| r.agent == *to);
                if let Some(row) = existing {
                    row.model = to_model.clone();
                    row.fell_back = true;
                    row.fallback_from = Some(*from);
                } else {
                    self.agents.push(AgentRow {
                        agent: *to,
                        model: to_model.clone(),
                        external_session_id: String::new(),
                        status: JobStatus::Running,
                        quota_pct: None,
                        seven_day_pct: None,
                        fell_back: true,
                        fallback_from: Some(*from),
                    });
                }
                if let Some(step) = &env.step {
                    let row = self.ensure_step_mut(step);
                    row.agent = Some(*to);
                    row.model = Some(to_model.clone());
                }
            }
            Event::ApprovalRequested { id, summary } => {
                let denied = self.pending_denied_tools.remove(&env.step);
                let denied_tools = denied.unwrap_or_default();
                if !self.approvals.iter().any(|a| a.id == *id) {
                    self.approvals.push(ApprovalRow {
                        id: id.clone(),
                        summary: summary.clone(),
                        step: env.step.clone(),
                        job: env.job.clone(),
                        denied_tools,
                    });
                }
            }
            Event::ApprovalResolved { id, approved: _ } => {
                self.approvals.retain(|a| a.id != *id);
            }
            Event::NotificationSent { kind, delivered } => {
                self.last_notification = Some((*kind, *delivered));
            }
            Event::ArtifactWritten {
                rel_path,
                sha256,
                bytes,
            } => {
                let existing = self
                    .artifacts
                    .iter_mut()
                    .find(|a| a.rel_path == *rel_path && a.job == env.job);
                if let Some(row) = existing {
                    row.step = env.step.clone();
                    row.sha256 = sha256.clone();
                    row.bytes = *bytes;
                } else {
                    self.artifacts.push(ArtifactRow {
                        job: env.job.clone(),
                        step: env.step.clone(),
                        rel_path: rel_path.clone(),
                        sha256: sha256.clone(),
                        bytes: *bytes,
                    });
                }
            }
            Event::StepFinished {
                outcome,
                exit_code: _,
            } => {
                if !outcome.is_success() {
                    self.has_failure = true;
                }
            }
            Event::Warning { code, message } => {
                self.push_log_line(format!("WARN {code}: {message}"));
            }
        }
    }

    fn recompute_badge(&mut self) {
        self.badge = if !self.approvals.is_empty() {
            TabBadge::Approvals(u32::try_from(self.approvals.len()).unwrap_or(u32::MAX))
        } else if matches!(
            self.latest_job_status,
            Some(
                JobStatus::Queued
                    | JobStatus::Running
                    | JobStatus::WaitingApproval
                    | JobStatus::Verifying
            )
        ) {
            TabBadge::Running
        } else if matches!(
            self.latest_job_status,
            Some(JobStatus::Blocked | JobStatus::Cancelled)
        ) || self.has_failure
        {
            TabBadge::Failed
        } else if matches!(self.latest_job_status, Some(JobStatus::Done)) {
            TabBadge::Done
        } else {
            TabBadge::Idle
        };
    }
}
