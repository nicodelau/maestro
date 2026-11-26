use maestro_core::StepId;

use crate::model::Workflow;
use crate::when::WhenExpr;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedStep {
    pub id: StepId,
    pub index: usize,
    pub when: Option<WhenExpr>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub steps: Vec<PlannedStep>,
}

/// A workflow that has passed JSON Schema and all semantic validations.
/// Can only be constructed by `parse_and_validate` / `load_workflow`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedWorkflow {
    workflow: Workflow,
    plan: Plan,
}

impl ValidatedWorkflow {
    pub(crate) fn new(workflow: Workflow, plan: Plan) -> Self {
        Self { workflow, plan }
    }

    pub fn workflow(&self) -> &Workflow {
        &self.workflow
    }

    pub fn plan(&self) -> Plan {
        self.plan.clone()
    }
}
