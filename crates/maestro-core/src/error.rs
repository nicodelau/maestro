use std::fmt;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    QuotaExhausted,
    AuthRequired,
    PolicyDenied,
    Network,
    AdapterUnsupported,
    OutputInvalid,
    PaidApiRequired,
    Unknown,
    WorkflowInvalid,
    ProfileMismatch,
    ConfigInvalid,
    Timeout,
    Cancelled,
    BudgetExceeded,
    StoreError,
    OutOfScopeWrite,
    RepoLocked,
    TicketBusy,
}

impl ErrorCode {
    pub const ALL: &'static [ErrorCode] = &[
        Self::QuotaExhausted,
        Self::AuthRequired,
        Self::PolicyDenied,
        Self::Network,
        Self::AdapterUnsupported,
        Self::OutputInvalid,
        Self::PaidApiRequired,
        Self::Unknown,
        Self::WorkflowInvalid,
        Self::ProfileMismatch,
        Self::ConfigInvalid,
        Self::Timeout,
        Self::Cancelled,
        Self::BudgetExceeded,
        Self::StoreError,
        Self::OutOfScopeWrite,
        Self::RepoLocked,
        Self::TicketBusy,
    ];

    pub fn is_fallback_eligible(self) -> bool {
        matches!(self, Self::QuotaExhausted)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::QuotaExhausted => "QUOTA_EXHAUSTED",
            Self::AuthRequired => "AUTH_REQUIRED",
            Self::PolicyDenied => "POLICY_DENIED",
            Self::Network => "NETWORK",
            Self::AdapterUnsupported => "ADAPTER_UNSUPPORTED",
            Self::OutputInvalid => "OUTPUT_INVALID",
            Self::PaidApiRequired => "PAID_API_REQUIRED",
            Self::Unknown => "UNKNOWN",
            Self::WorkflowInvalid => "WORKFLOW_INVALID",
            Self::ProfileMismatch => "PROFILE_MISMATCH",
            Self::ConfigInvalid => "CONFIG_INVALID",
            Self::Timeout => "TIMEOUT",
            Self::Cancelled => "CANCELLED",
            Self::BudgetExceeded => "BUDGET_EXCEEDED",
            Self::StoreError => "STORE_ERROR",
            Self::OutOfScopeWrite => "OUT_OF_SCOPE_WRITE",
            Self::RepoLocked => "REPO_LOCKED",
            Self::TicketBusy => "TICKET_BUSY",
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(thiserror::Error, Debug, Clone, PartialEq, Eq)]
#[error("{code}: {message}")]
pub struct MaestroError {
    pub code: ErrorCode,
    pub message: String,
    pub detail: Option<serde_json::Value>,
}

impl MaestroError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            detail: None,
        }
    }

    pub fn with_detail(
        code: ErrorCode,
        message: impl Into<String>,
        detail: serde_json::Value,
    ) -> Self {
        Self {
            code,
            message: message.into(),
            detail: Some(detail),
        }
    }
}

pub type Result<T> = std::result::Result<T, MaestroError>;
