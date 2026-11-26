use maestro_core::{Control, ControlOrigin, ControlQueue, ErrorCode};
use maestro_store::{ApprovalStatus, Store};

/// Rendered output and exit code for `approve` and `reject` commands (§4.9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalCommandOutput {
    pub exit_code: u8,
    pub stdout: String,
    pub stderr: String,
}

/// Enqueues an `Approve` or `Reject` control for a pending approval in the active profile.
///
/// Exit codes (§4.9):
/// - `0`: control enqueued;
/// - `3`: approval does not exist, belongs to another profile, or is not pending;
/// - `1`: unexpected store error.
pub fn run_approval_decision(
    store: &Store,
    approval_id: &str,
    approved: bool,
) -> ApprovalCommandOutput {
    let row = match store.approval(approval_id) {
        Ok(Some(row)) => row,
        Ok(None) => {
            return ApprovalCommandOutput {
                exit_code: 3,
                stdout: String::new(),
                stderr: format!(
                    "approval '{approval_id}' not found in profile '{}'\n",
                    store.profile()
                ),
            };
        }
        Err(err) => {
            return ApprovalCommandOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: format!("error: {err}\n"),
            };
        }
    };

    if row.status != ApprovalStatus::Pending {
        return ApprovalCommandOutput {
            exit_code: 3,
            stdout: String::new(),
            stderr: format!(
                "approval '{approval_id}' is not pending (status: {})\n",
                row.status
            ),
        };
    }

    let control = if approved {
        Control::Approve {
            approval_id: approval_id.to_owned(),
        }
    } else {
        Control::Reject {
            approval_id: approval_id.to_owned(),
        }
    };

    match store.enqueue(&row.job, control, ControlOrigin::Cli) {
        Ok(_) => {
            let verb = if approved { "approved" } else { "rejected" };
            ApprovalCommandOutput {
                exit_code: 0,
                stdout: format!("{verb}: {approval_id} (job {})\n", row.job),
                stderr: String::new(),
            }
        }
        Err(err) if matches!(err.code, ErrorCode::PolicyDenied | ErrorCode::ConfigInvalid) => {
            ApprovalCommandOutput {
                exit_code: 3,
                stdout: String::new(),
                stderr: format!("error: {err}\n"),
            }
        }
        Err(err) => ApprovalCommandOutput {
            exit_code: 1,
            stdout: String::new(),
            stderr: format!("error: {err}\n"),
        },
    }
}
