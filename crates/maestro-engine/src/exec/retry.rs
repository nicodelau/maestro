use std::collections::HashMap;

use maestro_adapters::AGY_QUOTA_EXHAUSTED_DETAIL;
use maestro_core::{AgentKind, ErrorCode, ExecutionResult, StepId};

use crate::model::OnFailSpec;

pub fn is_retry_eligible(code: ErrorCode) -> bool {
    !matches!(
        code,
        ErrorCode::BudgetExceeded | ErrorCode::Cancelled | ErrorCode::PolicyDenied
    )
}

pub fn is_non_retryable_result(result: &ExecutionResult) -> bool {
    result.agent == AgentKind::Agy
        && result.error_code() == Some(ErrorCode::Unknown)
        && result.error_detail.as_deref() == Some(AGY_QUOTA_EXHAUSTED_DETAIL)
}

pub fn should_retry_on_fail(
    step_id: &StepId,
    on_fail: Option<&OnFailSpec>,
    code: ErrorCode,
    retries_used: &mut HashMap<StepId, u32>,
) -> Option<(StepId, Vec<String>)> {
    if !is_retry_eligible(code) {
        return None;
    }
    let spec = on_fail?;
    let max_effective = u32::from(spec.max.min(1));
    let count = retries_used.entry(step_id.clone()).or_insert(0);
    if *count >= max_effective {
        return None;
    }
    *count += 1;
    Some((spec.retry_with.clone(), spec.context.clone()))
}
