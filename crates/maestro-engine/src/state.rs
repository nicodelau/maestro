use maestro_core::{ErrorCode, MaestroError, Result, StepStatus};

/// Returns `true` if transitioning from `from` to `to` is allowed by spec §6.4.
pub fn is_valid_transition(from: StepStatus, to: StepStatus) -> bool {
    matches!(
        (from, to),
        (StepStatus::Queued, StepStatus::Running)
            | (
                StepStatus::Running,
                StepStatus::WaitingApproval
                    | StepStatus::Verifying
                    | StepStatus::Done
                    | StepStatus::Blocked
                    | StepStatus::Cancelled
            )
            | (
                StepStatus::WaitingApproval,
                StepStatus::Running | StepStatus::Blocked | StepStatus::Cancelled
            )
            | (
                StepStatus::Verifying,
                StepStatus::Done | StepStatus::Blocked | StepStatus::Running
            )
            | (
                StepStatus::Blocked,
                StepStatus::Queued | StepStatus::Cancelled
            )
    )
}

/// Validates a job/step state transition against the §6.4 transition table.
pub fn transition(from: StepStatus, to: StepStatus) -> Result<StepStatus> {
    if is_valid_transition(from, to) {
        Ok(to)
    } else {
        Err(MaestroError::new(
            ErrorCode::WorkflowInvalid,
            format!("invalid state transition from '{from}' to '{to}'"),
        ))
    }
}
