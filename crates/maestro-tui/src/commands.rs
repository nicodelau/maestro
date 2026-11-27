use std::fmt;

use maestro_core::{sha256_hex, JobId, ProjectId};

/// Editable draft for a single repository inside a multi-repo project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoDraft {
    pub name: String,
    pub path: String,
    pub primary: bool,
    pub check: Option<Vec<String>>,
}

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
    CreateProject {
        id: String,
        name: Option<String>,
        repos: Vec<RepoDraft>,
    },
    UpdateProjectRepos {
        project: ProjectId,
        repos: Vec<RepoDraft>,
    },
    SubmitRequest {
        project: ProjectId,
        text: String,
        ticket: Option<String>,
        repos: Vec<String>,
    },
    JiraList,
    JiraFetch {
        key: String,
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
            Self::CreateProject { id, name, repos } => f
                .debug_struct("CreateProject")
                .field("id", id)
                .field("name", name)
                .field("repos", repos)
                .finish(),
            Self::UpdateProjectRepos { project, repos } => f
                .debug_struct("UpdateProjectRepos")
                .field("project", project)
                .field("repos", repos)
                .finish(),
            Self::SubmitRequest {
                project,
                text,
                ticket,
                repos,
            } => {
                let hash = sha256_hex(text);
                let short = &hash[..12.min(hash.len())];
                f.debug_struct("SubmitRequest")
                    .field("project", project)
                    .field("text", &format!("<request sha256:{short}>"))
                    .field("ticket", ticket)
                    .field("repos", repos)
                    .finish()
            }
            Self::JiraList => f.write_str("JiraList"),
            Self::JiraFetch { key } => f.debug_struct("JiraFetch").field("key", key).finish(),
        }
    }
}
