use maestro_core::JobId;

/// Commands emitted by the TUI for the runner/store control queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiCommand {
    Approve { approval_id: String },
    Reject { approval_id: String },
    CancelJob { job: JobId },
}
