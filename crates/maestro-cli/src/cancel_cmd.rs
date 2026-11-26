use maestro_core::{Control, ControlOrigin, ControlQueue, ErrorCode, JobId};
use maestro_store::Store;

/// Rendered output and exit code for `maestro --profile <p> cancel <job-id>` (§4.9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelOutput {
    pub exit_code: u8,
    pub stdout: String,
    pub stderr: String,
}

/// Enqueues a `Cancel` control for a live job in the active profile.
///
/// Exit codes (§4.9):
/// - `0`: cancel control enqueued;
/// - `3`: job does not exist in this profile or is already in a terminal state;
/// - `1`: unexpected store error.
pub fn run_cancel(store: &Store, job_id: &JobId) -> CancelOutput {
    let row = match store.job(job_id) {
        Ok(Some(row)) => row,
        Ok(None) => {
            return CancelOutput {
                exit_code: 3,
                stdout: String::new(),
                stderr: format!(
                    "job '{job_id}' not found in profile '{}'\n",
                    store.profile()
                ),
            };
        }
        Err(err) => {
            return CancelOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: format!("error: {err}\n"),
            };
        }
    };

    if row.status.is_terminal() {
        return CancelOutput {
            exit_code: 3,
            stdout: String::new(),
            stderr: format!("job '{job_id}' is already terminal ({})\n", row.status),
        };
    }

    match store.enqueue(job_id, Control::Cancel, ControlOrigin::Cli) {
        Ok(_) => CancelOutput {
            exit_code: 0,
            stdout: format!("cancel requested: {job_id}\n"),
            stderr: String::new(),
        },
        Err(err) if matches!(err.code, ErrorCode::ConfigInvalid | ErrorCode::PolicyDenied) => {
            CancelOutput {
                exit_code: 3,
                stdout: String::new(),
                stderr: format!("error: {err}\n"),
            }
        }
        Err(err) => CancelOutput {
            exit_code: 1,
            stdout: String::new(),
            stderr: format!("error: {err}\n"),
        },
    }
}
