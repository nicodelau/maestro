pub mod context_ref;
pub mod exec;
pub mod model;
pub mod plan;
pub mod schema;
pub mod state;
pub mod validate;
pub mod when;

pub use context_ref::{parse_builtin_context_ref, resolve_context_ref, ContextRef};
pub use exec::{
    preflight, preflight_with_repos, run_job, JobDeps, JobEnv, JobRepo, JobReport, PreflightIssue,
    RunInputs, RunPlan,
};
pub use model::{
    ApprovalShow, ApprovalSpec, BudgetSpec, FanoutSpec, FanoutStepSpec, ForEachRepo, InputSpec,
    NotifyMode, OnConflictSpec, OnFailSpec, Role, Step, StepKind, Workflow, WorkflowDefaults,
};
pub use plan::{Plan, PlannedStep, ValidatedWorkflow};
pub use schema::{
    is_schema_valid_draft_2020_12, schema_value, validate_schema, WORKFLOW_SCHEMA_JSON,
};
pub use state::{is_valid_transition, transition};
pub use validate::{load_workflow, parse_and_validate, Rule, ValidationContext, ValidationIssue};
pub use when::{parse_when, CmpOp, Literal, WhenExpr};
