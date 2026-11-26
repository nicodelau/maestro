use std::collections::VecDeque;

use maestro_core::{
    AgentKind, Event, EventEnvelope, JobId, JobStatus, ProjectId, QuotaSnapshot, StepId,
    ThemeIcons, TokenUsage,
};

const MAX_LOG_LINES: usize = 200;

#[derive(Debug, Clone, PartialEq)]
pub struct AgentRow {
    pub agent: AgentKind,
    pub model: String,
    pub external_session_id: String,
    pub status: JobStatus,
    pub quota_pct: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowRow {
    pub job_id: Option<JobId>,
    pub name: String,
    pub status: JobStatus,
    pub current_step: Option<StepId>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TokenPanel {
    pub step_tokens: u64,
    pub job_tokens: u64,
    pub total_usage: TokenUsage,
    pub quota: Option<QuotaSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRow {
    pub id: String,
    pub summary: String,
    pub step: Option<StepId>,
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
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectView {
    pub agents: Vec<AgentRow>,
    pub workflow: Option<WorkflowRow>,
    pub log: VecDeque<String>,
    pub tokens: TokenPanel,
    pub approvals: Vec<ApprovalRow>,
    pub badge: TabBadge,
    pub last_seq: i64,
    latest_job_status: Option<JobStatus>,
    has_failure: bool,
}

impl Default for ProjectView {
    fn default() -> Self {
        Self {
            agents: Vec::new(),
            workflow: None,
            log: VecDeque::new(),
            tokens: TokenPanel::default(),
            approvals: Vec::new(),
            badge: TabBadge::Idle,
            last_seq: 0,
            latest_job_status: None,
            has_failure: false,
        }
    }
}

impl ProjectView {
    pub fn has_live_jobs(&self) -> bool {
        matches!(self.badge, TabBadge::Running | TabBadge::Approvals(_))
            || self.workflow.as_ref().is_some_and(|wf| {
                matches!(
                    wf.status,
                    JobStatus::Queued
                        | JobStatus::Running
                        | JobStatus::WaitingApproval
                        | JobStatus::Verifying
                )
            })
    }

    pub fn push_log_line(&mut self, line: String) {
        if self.log.len() >= MAX_LOG_LINES {
            self.log.pop_front();
        }
        self.log.push_back(line);
    }

    pub fn fold(project: &ProjectId, events: &[EventEnvelope]) -> Self {
        let mut view = Self::default();
        view.apply_events(project, events);
        view
    }

    pub fn apply_events(&mut self, project: &ProjectId, events: &[EventEnvelope]) {
        for env in events.iter().filter(|e| &e.project == project) {
            self.apply_event(env);
        }
        self.recompute_badge();
    }

    fn apply_event(&mut self, env: &EventEnvelope) {
        if let Some(seq) = env.seq {
            self.last_seq = self.last_seq.max(seq);
        }

        match &env.event {
            Event::JobCreated { workflow } => {
                self.workflow = Some(WorkflowRow {
                    job_id: env.job.clone(),
                    name: workflow.clone(),
                    status: JobStatus::Queued,
                    current_step: None,
                });
                self.latest_job_status = Some(JobStatus::Queued);
                self.has_failure = false;
                self.tokens.step_tokens = 0;
                self.tokens.job_tokens = 0;
            }
            Event::JobStatusChanged { from: _, to } => {
                if let Some(wf) = &mut self.workflow {
                    wf.status = *to;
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
            Event::StepStatusChanged { from: _, to } => {
                if let (Some(wf), Some(step)) = (&mut self.workflow, &env.step) {
                    wf.current_step = Some(step.clone());
                }
                if *to == JobStatus::Blocked {
                    self.has_failure = true;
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
                if let Some(existing) = self.agents.iter_mut().find(|row| {
                    row.agent == *agent && row.external_session_id == *external_session_id
                }) {
                    existing.model = model.clone();
                    existing.status = JobStatus::Running;
                } else {
                    self.agents.push(AgentRow {
                        agent: *agent,
                        model: model.clone(),
                        external_session_id: external_session_id.clone(),
                        status: JobStatus::Running,
                        quota_pct: None,
                    });
                }
            }
            Event::LogLine { agent, text } => {
                let line = match agent {
                    Some(kind) => format!("[{kind}] {text}"),
                    None => text.clone(),
                };
                self.push_log_line(line);
            }
            Event::TokenUsage { agent: _, usage } => {
                self.tokens.step_tokens = usage.total;
                self.tokens.job_tokens = self.tokens.job_tokens.saturating_add(usage.total);
                self.tokens.total_usage += *usage;
            }
            Event::QuotaObserved { agent, quota } => {
                self.tokens.quota = Some(quota.clone());
                for row in &mut self.agents {
                    if row.agent == *agent {
                        row.quota_pct = quota.five_hour;
                    }
                }
            }
            Event::ApprovalRequested { id, summary } => {
                if !self.approvals.iter().any(|a| a.id == *id) {
                    self.approvals.push(ApprovalRow {
                        id: id.clone(),
                        summary: summary.clone(),
                        step: env.step.clone(),
                    });
                }
            }
            Event::ApprovalResolved { id, approved: _ } => {
                self.approvals.retain(|a| a.id != *id);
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
