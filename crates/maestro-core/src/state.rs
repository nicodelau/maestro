use crate::error::{ErrorCode, MaestroError, Result};
use crate::event::{JobStatus, StepStatus};

/// Returns `true` if a job may transition from `from` to `to` (spec 0001 §6.4).
pub fn is_valid_job_transition(from: JobStatus, to: JobStatus) -> bool {
    matches!(
        (from, to),
        (JobStatus::Queued, JobStatus::Running)
            | (
                JobStatus::Running,
                JobStatus::WaitingApproval
                    | JobStatus::Verifying
                    | JobStatus::Done
                    | JobStatus::Blocked
                    | JobStatus::Cancelled
            )
            | (
                JobStatus::WaitingApproval,
                JobStatus::Running | JobStatus::Blocked | JobStatus::Cancelled
            )
            | (
                JobStatus::Verifying,
                JobStatus::Done | JobStatus::Blocked | JobStatus::Running
            )
            | (JobStatus::Blocked, JobStatus::Queued | JobStatus::Cancelled)
    )
}

/// Validates a job state transition against the single source-of-truth table (0001 §6.4).
pub fn job_transition(from: JobStatus, to: JobStatus) -> Result<JobStatus> {
    if is_valid_job_transition(from, to) {
        Ok(to)
    } else {
        Err(MaestroError::new(
            ErrorCode::WorkflowInvalid,
            format!("invalid job state transition from '{from}' to '{to}'"),
        ))
    }
}

/// Returns `true` if a step may transition from `from` to `to`.
///
/// Matches the job transition table plus `done -> queued` for `on_fail.retry_with`.
pub fn is_valid_step_transition(from: StepStatus, to: StepStatus) -> bool {
    is_valid_job_transition(from, to)
        || matches!((from, to), (StepStatus::Done, StepStatus::Queued))
}

/// Validates a step state transition (job transitions plus `done -> queued` for retry).
pub fn step_transition(from: StepStatus, to: StepStatus) -> Result<StepStatus> {
    if is_valid_step_transition(from, to) {
        Ok(to)
    } else {
        Err(MaestroError::new(
            ErrorCode::WorkflowInvalid,
            format!("invalid step state transition from '{from}' to '{to}'"),
        ))
    }
}
