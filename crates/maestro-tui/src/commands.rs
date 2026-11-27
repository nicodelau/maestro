use std::fmt;

use maestro_core::{sha256_hex, JobId, ProjectId};

/// Commands emitted by the TUI for the runner/store control queue and workspace actions.
#[derive(Clone, PartialEq, Eq)]
pub enum UiCommand {
    Approve {
        approval_id: String,
    },
    Reject {
        approval_id: String,
    },
    CancelJob {
        job: JobId,
    },
    RetryJob {
        job: JobId,
    },
    CreateProject {
        id: String,
        repo: String,
        check: Option<Vec<String>>,
    },
    SubmitRequest {
        project: ProjectId,
        text: String,
    },
}

impl fmt::Debug for UiCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Approve { approval_id } => f
                .debug_struct("Approve")
                .field("approval_id", approval_id)
                .finish(),
            Self::Reject { approval_id } => f
                .debug_struct("Reject")
                .field("approval_id", approval_id)
                .finish(),
            Self::CancelJob { job } => f.debug_struct("CancelJob").field("job", job).finish(),
            Self::RetryJob { job } => f.debug_struct("RetryJob").field("job", job).finish(),
            Self::CreateProject { id, repo, check } => f
                .debug_struct("CreateProject")
                .field("id", id)
                .field("repo", repo)
                .field("check", check)
                .finish(),
            Self::SubmitRequest { project, text } => {
                let hash = sha256_hex(text);
                let short = &hash[..12.min(hash.len())];
                f.debug_struct("SubmitRequest")
                    .field("project", project)
                    .field("text", &format!("<request sha256:{short}>"))
                    .finish()
            }
        }
    }
}
