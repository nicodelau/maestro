use std::fmt;
use std::str::FromStr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::error::{ErrorCode, MaestroError, Result};
use crate::execution::{AgentKind, ExitStatusInfo, Outcome, QuotaSnapshot, TokenUsage};
use crate::ids::{JobId, ProjectId, StepId};
use crate::notify::NotifyKind;
use crate::profile::Profile;
use crate::redact::RedactedArgv;

pub const LOG_LINE_MAX_CHARS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Queued,
    Running,
    WaitingApproval,
    Verifying,
    Done,
    Blocked,
    Cancelled,
}

impl JobStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::WaitingApproval => "waiting_approval",
            Self::Verifying => "verifying",
            Self::Done => "done",
            Self::Blocked => "blocked",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Blocked | Self::Cancelled)
    }

    pub fn is_live(self) -> bool {
        !self.is_terminal()
    }
}

impl fmt::Display for JobStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for JobStatus {
    type Err = MaestroError;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "queued" => Ok(Self::Queued),
            "running" => Ok(Self::Running),
            "waiting_approval" => Ok(Self::WaitingApproval),
            "verifying" => Ok(Self::Verifying),
            "done" => Ok(Self::Done),
            "blocked" => Ok(Self::Blocked),
            "cancelled" => Ok(Self::Cancelled),
            _ => Err(MaestroError::new(
                ErrorCode::WorkflowInvalid,
                format!("invalid job status '{s}'"),
            )),
        }
    }
}

pub type StepStatus = JobStatus;

pub fn truncate_log_line(text: &str) -> String {
    text.chars().take(LOG_LINE_MAX_CHARS).collect()
}

/// Sanitizes a failure detail for `Event::StepFinished`: single line, control chars stripped,
/// bounded to [`LOG_LINE_MAX_CHARS`] characters.
pub fn sanitize_step_detail(raw: &str) -> Option<String> {
    let mut cleaned = String::with_capacity(raw.len().min(LOG_LINE_MAX_CHARS));
    let mut prev_space = true;
    for ch in raw.chars() {
        if matches!(ch, '\r' | '\n' | '\t') || ch.is_whitespace() {
            if !prev_space {
                cleaned.push(' ');
                prev_space = true;
            }
        } else if !ch.is_control() {
            cleaned.push(ch);
            prev_space = false;
        }
    }
    let bounded = truncate_log_line(&cleaned);
    let trimmed = bounded.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    WhenFalse,
    Idempotent,
}

impl SkipReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WhenFalse => "when_false",
            Self::Idempotent => "idempotent",
        }
    }
}

impl fmt::Display for SkipReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    JobCreated {
        workflow: String,
    },
    JobStatusChanged {
        from: JobStatus,
        to: JobStatus,
    },
    StepStatusChanged {
        from: StepStatus,
        to: StepStatus,
    },
    ProcessSpawned {
        agent: AgentKind,
        pid: u32,
        pgid: i32,
        argv: RedactedArgv,
    },
    ProcessExited {
        pid: u32,
        exit: ExitStatusInfo,
    },
    AgentInit {
        agent: AgentKind,
        model: String,
        external_session_id: String,
        permission_mode: Option<String>,
    },
    LogLine {
        agent: Option<AgentKind>,
        text: String,
    },
    TokenUsage {
        agent: AgentKind,
        usage: TokenUsage,
    },
    QuotaObserved {
        agent: AgentKind,
        quota: QuotaSnapshot,
    },
    ApprovalRequested {
        id: String,
        summary: String,
    },
    ApprovalResolved {
        id: String,
        approved: bool,
    },
    StepFinished {
        outcome: Outcome,
        exit_code: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    Warning {
        code: ErrorCode,
        message: String,
    },
    StepSkipped {
        reason: SkipReason,
    },
    PermissionDenied {
        agent: AgentKind,
        tools: Vec<String>,
    },
    FallbackTriggered {
        from: AgentKind,
        from_model: String,
        to: AgentKind,
        to_model: String,
        code: ErrorCode,
    },
    NotificationSent {
        #[serde(rename = "notify_kind")]
        kind: NotifyKind,
        delivered: bool,
    },
    ArtifactWritten {
        rel_path: String,
        sha256: String,
        bytes: u64,
    },
}

impl Event {
    pub fn log_line(agent: Option<AgentKind>, text: impl AsRef<str>) -> Self {
        Self::LogLine {
            agent,
            text: truncate_log_line(text.as_ref()),
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::JobCreated { .. } => "job_created",
            Self::JobStatusChanged { .. } => "job_status_changed",
            Self::StepStatusChanged { .. } => "step_status_changed",
            Self::ProcessSpawned { .. } => "process_spawned",
            Self::ProcessExited { .. } => "process_exited",
            Self::AgentInit { .. } => "agent_init",
            Self::LogLine { .. } => "log_line",
            Self::TokenUsage { .. } => "token_usage",
            Self::QuotaObserved { .. } => "quota_observed",
            Self::ApprovalRequested { .. } => "approval_requested",
            Self::ApprovalResolved { .. } => "approval_resolved",
            Self::StepFinished { .. } => "step_finished",
            Self::Warning { .. } => "warning",
            Self::StepSkipped { .. } => "step_skipped",
            Self::PermissionDenied { .. } => "permission_denied",
            Self::FallbackTriggered { .. } => "fallback_triggered",
            Self::NotificationSent { .. } => "notification_sent",
            Self::ArtifactWritten { .. } => "artifact_written",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub seq: Option<i64>,
    pub ts_ms: i64,
    pub profile: Profile,
    pub project: ProjectId,
    pub job: Option<JobId>,
    pub step: Option<StepId>,
    pub event: Event,
}

pub trait EventSink: Send + Sync {
    fn append(&self, e: EventEnvelope) -> Result<i64>;
}

impl<T: EventSink + ?Sized> EventSink for Arc<T> {
    fn append(&self, e: EventEnvelope) -> Result<i64> {
        (**self).append(e)
    }
}

pub trait SessionRegistry: Send + Sync {
    fn is_recorded(&self, agent: AgentKind, external_id: &str) -> Result<bool>;
    fn record(
        &self,
        agent: AgentKind,
        external_id: &str,
        project: &ProjectId,
        job: &JobId,
        step: &StepId,
        model: &str,
    ) -> Result<()>;
}

impl<T: SessionRegistry + ?Sized> SessionRegistry for Arc<T> {
    fn is_recorded(&self, agent: AgentKind, external_id: &str) -> Result<bool> {
        (**self).is_recorded(agent, external_id)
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
        (**self).record(agent, external_id, project, job, step, model)
    }
}
