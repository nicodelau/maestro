use std::collections::BTreeMap;

use maestro_core::{Profile, StepId};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workflow {
    pub name: String,
    pub profile: Profile,
    #[serde(default)]
    pub inputs: BTreeMap<String, InputSpec>,
    #[serde(default)]
    pub defaults: Option<WorkflowDefaults>,
    #[serde(default)]
    pub acceptance: Vec<String>,
    pub steps: Vec<Step>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputSpec {
    #[serde(rename = "type")]
    pub input_type: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub default: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowDefaults {
    #[serde(default)]
    pub budget: Option<BudgetSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BudgetSpec {
    #[serde(default)]
    pub tokens: Option<u64>,
    #[serde(default)]
    pub turns: Option<u32>,
    #[serde(default)]
    pub minutes: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    Spec,
    Review,
    Implement,
    FanoutWorker,
    Summarize,
    Classify,
    CommitMsg,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ApprovalShow {
    One(String),
    Many(Vec<String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NotifyMode {
    Ntfy,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalSpec {
    pub show: ApprovalShow,
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub notify: Option<NotifyMode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FanoutSpec {
    pub from: String,
    pub max: u8,
    pub require_disjoint_files: bool,
    pub worktree: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FanoutStepSpec {
    pub role: Role,
    #[serde(default)]
    pub skill: Option<String>,
    #[serde(default)]
    pub output_schema: Option<String>,
    #[serde(default)]
    pub out: Option<String>,
    #[serde(default)]
    pub context: Vec<String>,
    #[serde(default)]
    pub mcp: Option<Vec<String>>,
    #[serde(default)]
    pub budget: Option<BudgetSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OnFailSpec {
    pub retry_with: StepId,
    pub max: u8,
    #[serde(default)]
    pub context: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OnConflictSpec {
    pub role: Role,
    #[serde(default)]
    pub context: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForEachRepo {
    Job,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind {
    Run,
    Role,
    Approval,
    Fanout,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub id: StepId,
    #[serde(default)]
    pub run: Option<String>,
    #[serde(default)]
    pub for_each_repo: Option<ForEachRepo>,
    #[serde(default)]
    pub role: Option<Role>,
    #[serde(default)]
    pub approval: Option<ApprovalSpec>,
    #[serde(default)]
    pub fanout: Option<FanoutSpec>,
    #[serde(default)]
    pub step: Option<FanoutStepSpec>,
    #[serde(default)]
    pub when: Option<String>,
    #[serde(default)]
    pub budget: Option<BudgetSpec>,
    #[serde(default)]
    pub on_fail: Option<OnFailSpec>,
    #[serde(default)]
    pub on_conflict: Option<OnConflictSpec>,
    #[serde(default)]
    pub idempotency: Option<String>,
    #[serde(default)]
    pub context: Vec<String>,
    #[serde(default)]
    pub mcp: Option<Vec<String>>,
    #[serde(default)]
    pub out: Option<String>,
    #[serde(default)]
    pub skill: Option<String>,
    #[serde(default)]
    pub output_schema: Option<String>,
    #[serde(default)]
    pub acceptance: Vec<String>,
}

impl Step {
    /// Returns the step kind if and only if exactly one of `run`, `role`, `approval`, `fanout` is set.
    pub fn kind(&self) -> Option<StepKind> {
        let mut found = None;
        let mut count = 0u8;
        if self.run.is_some() {
            found = Some(StepKind::Run);
            count += 1;
        }
        if self.role.is_some() {
            found = Some(StepKind::Role);
            count += 1;
        }
        if self.approval.is_some() {
            found = Some(StepKind::Approval);
            count += 1;
        }
        if self.fanout.is_some() {
            found = Some(StepKind::Fanout);
            count += 1;
        }
        if count == 1 {
            found
        } else {
            None
        }
    }
}
