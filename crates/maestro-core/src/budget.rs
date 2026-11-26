use serde::{Deserialize, Serialize};

use crate::execution::TokenUsage;

pub const DEFAULT_STEP_MINUTES: u32 = 30;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetParts {
    pub tokens: Option<u64>,
    pub turns: Option<u32>,
    pub minutes: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepBudget {
    pub tokens: Option<u64>,
    pub turns: Option<u32>,
    pub minutes: u32,
}

impl Default for StepBudget {
    fn default() -> Self {
        Self {
            tokens: None,
            turns: None,
            minutes: DEFAULT_STEP_MINUTES,
        }
    }
}

/// Returns the token count charged against a step budget, excluding `cache_read` (decision D4).
pub fn countable_tokens(usage: &TokenUsage) -> u64 {
    usage.total.saturating_sub(usage.cache_read)
}

impl StepBudget {
    pub fn resolve(step: BudgetParts, defaults: BudgetParts) -> Self {
        let minutes = step.minutes.or(defaults.minutes);
        Self {
            tokens: step.tokens.or(defaults.tokens),
            turns: step.turns.or(defaults.turns),
            minutes: minutes.unwrap_or(DEFAULT_STEP_MINUTES),
        }
    }

    pub fn exceeds_tokens(&self, usage: &TokenUsage) -> bool {
        let Some(limit) = self.tokens else {
            return false;
        };
        countable_tokens(usage) > limit
    }

    pub fn exceeds_turns(&self, turns: u32) -> bool {
        self.turns.is_some_and(|limit| turns > limit)
    }
}
