use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::budget::StepBudget;
use crate::error::{ErrorCode, MaestroError, Result};
use crate::execution::{AgentKind, ExecutionResult};
use crate::ids::{JobId, ProjectId, StepId};
use crate::notify::NotifyEvent;
use crate::redact::sha256_hex;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoMount {
    pub name: String,
    pub path: PathBuf,
    pub in_job: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeRequest {
    pub agent: AgentKind,
    pub external_id: String,
}

#[derive(Clone, PartialEq, Eq)]
pub struct RoleRequest {
    pub project: ProjectId,
    pub workflow: String,
    pub job: JobId,
    pub step: StepId,
    pub role: String,
    pub attempt: u32,
    pub prompt: String,
    pub mcp: Vec<String>,
    pub budget: StepBudget,
    pub cwd: PathBuf,
    pub repos: Vec<RepoMount>,
    pub checkpoint: PathBuf,
    pub resume: Option<ResumeRequest>,
    pub extra_allowed_tools: Vec<String>,
}

impl fmt::Debug for RoleRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let prompt_redacted = format!("<prompt sha256:{}>", sha256_hex(&self.prompt));
        f.debug_struct("RoleRequest")
            .field("project", &self.project)
            .field("workflow", &self.workflow)
            .field("job", &self.job)
            .field("step", &self.step)
            .field("role", &self.role)
            .field("attempt", &self.attempt)
            .field("prompt", &prompt_redacted)
            .field("mcp", &self.mcp)
            .field("budget", &self.budget)
            .field("cwd", &self.cwd)
            .field("repos", &self.repos)
            .field("checkpoint", &self.checkpoint)
            .field("resume", &self.resume)
            .field("extra_allowed_tools", &self.extra_allowed_tools)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoleReport {
    pub result: ExecutionResult,
    pub agent: AgentKind,
    pub model_slug: String,
    pub turns: Option<u32>,
    pub fell_back: bool,
}

#[async_trait]
pub trait RoleBackend: Send + Sync {
    async fn run_role(&self, req: RoleRequest, cancel: CancellationToken) -> RoleReport;
}

#[async_trait]
impl<T: RoleBackend + ?Sized> RoleBackend for Arc<T> {
    async fn run_role(&self, req: RoleRequest, cancel: CancellationToken) -> RoleReport {
        (**self).run_role(req, cancel).await
    }
}

pub trait Notifier: Send + Sync {
    fn notify(&self, ev: &NotifyEvent) -> Result<()>;
}

impl<T: Notifier + ?Sized> Notifier for Arc<T> {
    fn notify(&self, ev: &NotifyEvent) -> Result<()> {
        (**self).notify(ev)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Control {
    Cancel,
    Approve { approval_id: String },
    Reject { approval_id: String },
}

impl Control {
    pub fn kind_str(&self) -> &'static str {
        match self {
            Self::Cancel => "cancel",
            Self::Approve { .. } => "approve",
            Self::Reject { .. } => "reject",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlOrigin {
    Tui,
    Cli,
    Signal,
}

impl ControlOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tui => "tui",
            Self::Cli => "cli",
            Self::Signal => "signal",
        }
    }
}

impl fmt::Display for ControlOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ControlOrigin {
    type Err = MaestroError;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "tui" => Ok(Self::Tui),
            "cli" => Ok(Self::Cli),
            "signal" => Ok(Self::Signal),
            _ => Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("invalid control origin '{s}': expected 'tui', 'cli', or 'signal'"),
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlRow {
    pub id: i64,
    pub job: JobId,
    pub control: Control,
    pub origin: ControlOrigin,
}

pub trait ControlQueue: Send + Sync {
    fn enqueue(&self, job: &JobId, c: Control, origin: ControlOrigin) -> Result<i64>;
    fn pending(&self, job: &JobId) -> Result<Vec<ControlRow>>;
    fn consume(&self, id: i64) -> Result<()>;
}

impl<T: ControlQueue + ?Sized> ControlQueue for Arc<T> {
    fn enqueue(&self, job: &JobId, c: Control, origin: ControlOrigin) -> Result<i64> {
        (**self).enqueue(job, c, origin)
    }

    fn pending(&self, job: &JobId) -> Result<Vec<ControlRow>> {
        (**self).pending(job)
    }

    fn consume(&self, id: i64) -> Result<()> {
        (**self).consume(id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdempotencyState {
    Fresh,
    AlreadyDone,
    Uncertain,
}

pub trait IdempotencyLedger: Send + Sync {
    fn begin(
        &self,
        project: &ProjectId,
        key: &str,
        job: &JobId,
        step: &StepId,
    ) -> Result<IdempotencyState>;
    fn restart(&self, project: &ProjectId, key: &str, job: &JobId, step: &StepId) -> Result<()>;
    fn complete(&self, project: &ProjectId, key: &str) -> Result<()>;
    fn abort(&self, _project: &ProjectId, _key: &str, _job: &JobId) -> Result<()> {
        Ok(())
    }
}

impl<T: IdempotencyLedger + ?Sized> IdempotencyLedger for Arc<T> {
    fn begin(
        &self,
        project: &ProjectId,
        key: &str,
        job: &JobId,
        step: &StepId,
    ) -> Result<IdempotencyState> {
        (**self).begin(project, key, job, step)
    }

    fn restart(&self, project: &ProjectId, key: &str, job: &JobId, step: &StepId) -> Result<()> {
        (**self).restart(project, key, job, step)
    }

    fn complete(&self, project: &ProjectId, key: &str) -> Result<()> {
        (**self).complete(project, key)
    }

    fn abort(&self, project: &ProjectId, key: &str, job: &JobId) -> Result<()> {
        (**self).abort(project, key, job)
    }
}
