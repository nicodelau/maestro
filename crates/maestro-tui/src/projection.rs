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

    pub fn fold(project: &ProjectId, events: &[EventEnvelope]) -> Self {
        let mut view = Self::default();
        let mut latest_job_status: Option<JobStatus> = None;
        let mut has_failure = false;

        for env in events.iter().filter(|e| &e.project == project) {
            match &env.event {
                Event::JobCreated { workflow } => {
                    view.workflow = Some(WorkflowRow {
                        job_id: env.job.clone(),
                        name: workflow.clone(),
                        status: JobStatus::Queued,
                        current_step: None,
                    });
                    latest_job_status = Some(JobStatus::Queued);
                }
                Event::JobStatusChanged { from: _, to } => {
                    if let Some(wf) = &mut view.workflow {
                        wf.status = *to;
                    }
                    latest_job_status = Some(*to);
                    if *to == JobStatus::Blocked {
                        has_failure = true;
                    }
                    if matches!(
                        to,
                        JobStatus::Done | JobStatus::Blocked | JobStatus::Cancelled
                    ) {
                        for agent in &mut view.agents {
                            if agent.status == JobStatus::Running {
                                agent.status = *to;
                            }
                        }
                    }
                }
                Event::StepStatusChanged { from: _, to } => {
                    if let Some(wf) = &mut view.workflow {
                        if let Some(step) = &env.step {
                            wf.current_step = Some(step.clone());
                        }
                    }
                    if *to == JobStatus::Blocked {
                        has_failure = true;
                    }
                }
                Event::ProcessSpawned { .. } => {}
                Event::ProcessExited { pid: _, exit } => {
                    if exit.timed_out || exit.cancelled || exit.code.is_some_and(|c| c != 0) {
                        has_failure = true;
                    }
                }
                Event::AgentInit {
                    agent,
                    model,
                    external_session_id,
                    permission_mode: _,
                } => {
                    if let Some(existing) = view.agents.iter_mut().find(|row| {
                        row.agent == *agent && row.external_session_id == *external_session_id
                    }) {
                        existing.model = model.clone();
                        existing.status = JobStatus::Running;
                    } else {
                        view.agents.push(AgentRow {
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
                    if view.log.len() >= MAX_LOG_LINES {
                        view.log.pop_front();
                    }
                    view.log.push_back(line);
                }
                Event::TokenUsage { agent: _, usage } => {
                    view.tokens.step_tokens = usage.total;
                    view.tokens.job_tokens = view.tokens.job_tokens.saturating_add(usage.total);
                    view.tokens.total_usage += *usage;
                }
                Event::QuotaObserved { agent, quota } => {
                    view.tokens.quota = Some(quota.clone());
                    for row in &mut view.agents {
                        if row.agent == *agent {
                            row.quota_pct = quota.five_hour;
                        }
                    }
                }
                Event::ApprovalRequested { id, summary } => {
                    if !view.approvals.iter().any(|a| a.id == *id) {
                        view.approvals.push(ApprovalRow {
                            id: id.clone(),
                            summary: summary.clone(),
                            step: env.step.clone(),
                        });
                    }
                }
                Event::ApprovalResolved { id, approved: _ } => {
                    view.approvals.retain(|a| a.id != *id);
                }
                Event::StepFinished {
                    outcome,
                    exit_code: _,
                } => {
                    if !outcome.is_success() {
                        has_failure = true;
                    }
                }
                Event::Warning { code, message } => {
                    if view.log.len() >= MAX_LOG_LINES {
                        view.log.pop_front();
                    }
                    view.log.push_back(format!("WARN {code}: {message}"));
                }
            }
        }

        view.badge = if !view.approvals.is_empty() {
            TabBadge::Approvals(u32::try_from(view.approvals.len()).unwrap_or(u32::MAX))
        } else if matches!(
            latest_job_status,
            Some(
                JobStatus::Queued
                    | JobStatus::Running
                    | JobStatus::WaitingApproval
                    | JobStatus::Verifying
            )
        ) {
            TabBadge::Running
        } else if matches!(
            latest_job_status,
            Some(JobStatus::Blocked | JobStatus::Cancelled)
        ) || has_failure
        {
            TabBadge::Failed
        } else if matches!(latest_job_status, Some(JobStatus::Done)) {
            TabBadge::Done
        } else {
            TabBadge::Idle
        };

        view
    }
}
