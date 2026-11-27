use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::ErrorCode;
use crate::ids::{JobId, ProjectId, StepId};
use crate::profile::Profile;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotifyKind {
    Fallback,
    WaitingApproval,
    JobBlocked,
    JobDone,
    Test,
}

impl NotifyKind {
    pub const ALL: &'static [NotifyKind] = &[
        Self::Fallback,
        Self::WaitingApproval,
        Self::JobBlocked,
        Self::JobDone,
        Self::Test,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fallback => "fallback",
            Self::WaitingApproval => "waiting_approval",
            Self::JobBlocked => "job_blocked",
            Self::JobDone => "job_done",
            Self::Test => "test",
        }
    }

    pub fn priority(self) -> &'static str {
        match self {
            Self::Fallback | Self::WaitingApproval | Self::JobBlocked => "high",
            Self::JobDone => "low",
            Self::Test => "default",
        }
    }
}

impl fmt::Display for NotifyKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotifyEvent {
    pub kind: NotifyKind,
    pub profile: Profile,
    pub project: ProjectId,
    pub workflow: String,
    pub job: JobId,
    pub step: Option<StepId>,
    pub code: Option<ErrorCode>,
    pub approval_id: Option<String>,
    pub tokens_total: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}
