use std::fmt;
use std::ops::AddAssign;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{ErrorCode, MaestroError};

pub const STDERR_TAIL_MAX_BYTES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentKind {
    Claude,
    Agy,
    Grok,
}

impl AgentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Agy => "agy",
            Self::Grok => "grok",
        }
    }
}

impl fmt::Display for AgentKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AgentKind {
    type Err = MaestroError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "claude" => Ok(Self::Claude),
            "agy" => Ok(Self::Agy),
            "grok" => Ok(Self::Grok),
            _ => Err(MaestroError::new(
                ErrorCode::AdapterUnsupported,
                format!("unknown agent kind '{s}': expected 'claude', 'agy', or 'grok'"),
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Success,
    Failure(ErrorCode),
}

impl Outcome {
    pub fn is_success(self) -> bool {
        matches!(self, Self::Success)
    }

    pub fn error_code(self) -> Option<ErrorCode> {
        match self {
            Self::Success => None,
            Self::Failure(code) => Some(code),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_creation: u64,
    pub thinking: u64,
    pub total: u64,
}

impl AddAssign for TokenUsage {
    fn add_assign(&mut self, rhs: Self) {
        self.input = self.input.saturating_add(rhs.input);
        self.output = self.output.saturating_add(rhs.output);
        self.cache_read = self.cache_read.saturating_add(rhs.cache_read);
        self.cache_creation = self.cache_creation.saturating_add(rhs.cache_creation);
        self.thinking = self.thinking.saturating_add(rhs.thinking);
        self.total = self.total.saturating_add(rhs.total);
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct QuotaSnapshot {
    pub status: String,
    pub rate_limit_type: Option<String>,
    pub resets_at: Option<i64>,
    pub five_hour: Option<f64>,
    pub seven_day: Option<f64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExitStatusInfo {
    pub code: Option<i32>,
    pub signal: Option<i32>,
    pub timed_out: bool,
    pub cancelled: bool,
}

impl ExitStatusInfo {
    pub fn exited(code: i32) -> Self {
        Self {
            code: Some(code),
            signal: None,
            timed_out: false,
            cancelled: false,
        }
    }

    pub fn signaled(signal: i32) -> Self {
        Self {
            code: None,
            signal: Some(signal),
            timed_out: false,
            cancelled: false,
        }
    }

    pub fn timed_out() -> Self {
        Self {
            code: None,
            signal: None,
            timed_out: true,
            cancelled: false,
        }
    }

    pub fn cancelled() -> Self {
        Self {
            code: None,
            signal: None,
            timed_out: false,
            cancelled: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExecutionResult {
    pub agent: AgentKind,
    pub outcome: Outcome,
    pub exit: ExitStatusInfo,
    pub model_reported: Option<String>,
    pub external_session_id: Option<String>,
    pub permission_mode: Option<String>,
    pub response_text: Option<String>,
    pub usage: TokenUsage,
    pub quota: Option<QuotaSnapshot>,
    pub permission_denials: Vec<String>,
    #[serde(skip)]
    pub denied_tool_rules: Vec<String>,
    pub list_price_equivalent_usd: Option<f64>,
    pub duration_ms: u64,
    pub stderr_tail: String,
    pub error_detail: Option<String>,
}

impl Default for ExecutionResult {
    fn default() -> Self {
        Self {
            agent: AgentKind::Claude,
            outcome: Outcome::Success,
            exit: ExitStatusInfo::default(),
            model_reported: None,
            external_session_id: None,
            permission_mode: None,
            response_text: None,
            usage: TokenUsage::default(),
            quota: None,
            permission_denials: Vec::new(),
            denied_tool_rules: Vec::new(),
            list_price_equivalent_usd: None,
            duration_ms: 0,
            stderr_tail: String::new(),
            error_detail: None,
        }
    }
}

impl ExecutionResult {
    pub fn is_success(&self) -> bool {
        self.outcome.is_success()
    }

    pub fn error_code(&self) -> Option<ErrorCode> {
        self.outcome.error_code()
    }
}

pub fn truncate_stderr_tail(s: &str) -> String {
    if s.len() <= STDERR_TAIL_MAX_BYTES {
        return s.to_owned();
    }
    let mut start = s.len() - STDERR_TAIL_MAX_BYTES;
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    s[start..].to_owned()
}
