use maestro_core::{is_valid_job_transition, job_transition, Result, StepStatus};

/// Returns `true` if transitioning from `from` to `to` is allowed by spec §6.4.
pub fn is_valid_transition(from: StepStatus, to: StepStatus) -> bool {
    is_valid_job_transition(from, to)
}

/// Validates a job/step state transition against `maestro_core::job_transition`.
pub fn transition(from: StepStatus, to: StepStatus) -> Result<StepStatus> {
    job_transition(from, to)
}
