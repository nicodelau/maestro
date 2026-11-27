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

/// Formats a user-facing Spanish block reason using only `code` and numeric bounds parsed from
/// known budget/timeout details (never interpolating free agent text).
pub fn block_reason_es(code: ErrorCode, detail: Option<&str>) -> String {
    match code {
        ErrorCode::BudgetExceeded => {
            if let Some(raw) = detail {
                if let Some((used, limit)) = parse_budget_pair(raw, "step exceeded turns budget:") {
                    return format!("presupuesto excedido (turnos {used} > {limit})");
                }
                if let Some((used, limit)) = parse_budget_pair(raw, "step exceeded token budget:") {
                    return format!("presupuesto excedido (tokens {used} > {limit})");
                }
            }
            "presupuesto excedido".to_owned()
        }
        ErrorCode::Timeout => {
            if let Some(ms) = detail.and_then(parse_timeout_ms).filter(|&ms| ms > 0) {
                if ms % 60_000 == 0 {
                    return format!("tiempo agotado ({}m)", ms / 60_000);
                }
                if ms % 1_000 == 0 {
                    return format!("tiempo agotado ({}s)", ms / 1_000);
                }
                return format!("tiempo agotado ({ms}ms)");
            }
            "tiempo agotado".to_owned()
        }
        ErrorCode::PolicyDenied => "permiso denegado".to_owned(),
        ErrorCode::QuotaExhausted => "sin cupo del agente".to_owned(),
        other => other.as_str().to_ascii_lowercase(),
    }
}

/// Normalizes an error detail for persistence in `Event::StepFinished.detail`.
///
/// Only structured budget/timeout details recognized by `parse_budget_pair` or `parse_timeout_ms`
/// are kept, reconstructed strictly from parsed integers so free agent text, stderr, or paths can
/// never be persisted in the event log.
pub(crate) fn canonical_step_detail(raw: &str) -> Option<String> {
    if let Some((used, limit)) = parse_budget_pair(raw, "step exceeded turns budget:") {
        return Some(format!("step exceeded turns budget: {used} > {limit}"));
    }
    if let Some((used, limit)) = parse_budget_pair(raw, "step exceeded token budget:") {
        return Some(format!("step exceeded token budget: {used} > {limit}"));
    }
    if let Some(ms) = parse_timeout_ms(raw).filter(|&ms| ms > 0) {
        return Some(format!("step timed out after {ms}ms"));
    }
    None
}

fn parse_budget_pair(detail: &str, prefix: &str) -> Option<(u64, u64)> {
    let rest = detail.trim().strip_prefix(prefix)?.trim();
    let (lhs, rhs) = rest.split_once('>')?;
    let used = lhs.trim().parse::<u64>().ok()?;
    let limit_digits = rhs.trim().split(|c: char| !c.is_ascii_digit()).next()?;
    let limit = limit_digits.parse::<u64>().ok()?;
    Some((used, limit))
}

fn parse_timeout_ms(detail: &str) -> Option<u64> {
    let rest = detail.trim().strip_prefix("step timed out after ")?.trim();
    let (digits, _) = rest.split_once("ms")?;
    digits.trim().parse::<u64>().ok()
}
