use maestro_core::{ExecutionResult, TokenUsage};

/// Permission mode passed to Claude Code in Phase 2 (`acceptEdits` and `bypassPermissions` are never allowed).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum PermissionMode {
    #[default]
    Default,
    Plan,
}

impl PermissionMode {
    /// Returns the CLI flag value expected by `claude --permission-mode`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Plan => "plan",
        }
    }
}

/// Execution policy and budgets applied by [`crate::Supervisor::run_step_with`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LlmPolicy {
    pub allowed_tools: Vec<String>,
    pub permission_mode: PermissionMode,
    pub max_turns: Option<u32>,
    pub budget_tokens: Option<u64>,
    pub budget_turns: Option<u32>,
}

/// Result of a supervised LLM step including observed turns and budget enforcement state.
#[derive(Debug, Clone, PartialEq)]
pub struct StepReport {
    pub result: ExecutionResult,
    pub turns: Option<u32>,
    pub budget_exceeded: bool,
}

/// Returns the token count charged against step budgets, excluding `cache_read` (Decision D4).
pub fn billable_tokens(usage: &TokenUsage) -> u64 {
    let explicit = usage
        .input
        .saturating_add(usage.output)
        .saturating_add(usage.cache_creation);
    if explicit > 0 {
        explicit
    } else {
        usage.total.saturating_sub(usage.cache_read)
    }
}
