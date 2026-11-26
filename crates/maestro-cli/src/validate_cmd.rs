use std::fmt::Write as _;
use std::path::Path;

use maestro_core::AgentKind;
use maestro_engine::{
    load_workflow, Role as EngineRole, Step, ValidatedWorkflow, ValidationContext, ValidationIssue,
};
use maestro_router::{Role as RouterRole, RouterConfig};
use serde::Serialize;

use crate::config_loader::LoadedProfile;
use crate::paths::{resolve_workflow_path, ConfigPaths};

/// Non-fatal validation warning (for example `mcp:` declared on a step routed to `agy`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ValidationWarning {
    pub pointer: String,
    pub message: String,
}

/// Rendered output and exit code for the `validate` subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidateOutput {
    pub exit_code: u8,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Serialize)]
struct ValidJsonReport<'a> {
    valid: bool,
    workflow: &'a str,
    profile: &'a str,
    steps: usize,
    warnings: &'a [ValidationWarning],
    issues: &'a [ValidationIssue],
}

#[derive(Serialize)]
struct InvalidJsonReport<'a> {
    valid: bool,
    issues: &'a [ValidationIssue],
}

/// Validates a workflow YAML file against schema, profile, allowlist, and router warnings.
pub fn validate_workflow(
    workflow_path: &Path,
    loaded: &LoadedProfile,
    paths: &ConfigPaths,
    base_dir: Option<&Path>,
) -> std::result::Result<(ValidatedWorkflow, Vec<ValidationWarning>), Vec<ValidationIssue>> {
    let effective_base = base_dir.or(paths.maestro_home.as_deref());
    let guard = match effective_base {
        Some(base) => loaded.guard.clone().with_base_dir(base),
        None => loaded.guard.clone(),
    };
    let resolved_path = match effective_base {
        Some(home) => resolve_workflow_path(workflow_path, home),
        None => workflow_path.to_path_buf(),
    };
    let allowed_dirs = [paths.workflows_dir()];
    let ctx = ValidationContext {
        guard: &guard,
        allowed_dirs: &allowed_dirs,
    };

    let validated = load_workflow(&resolved_path, &ctx)?;
    let warnings = collect_agy_mcp_warnings(&validated, &loaded.router);
    Ok((validated, warnings))
}

/// Formats a validation result into exit code (`0` valid, `2` invalid) and stdout/stderr streams.
pub fn format_validation(
    result: &std::result::Result<(ValidatedWorkflow, Vec<ValidationWarning>), Vec<ValidationIssue>>,
    json: bool,
) -> ValidateOutput {
    match result {
        Ok((validated, warnings)) => {
            let wf = validated.workflow();
            if json {
                let report = ValidJsonReport {
                    valid: true,
                    workflow: &wf.name,
                    profile: wf.profile.as_str(),
                    steps: wf.steps.len(),
                    warnings,
                    issues: &[],
                };
                let body = serde_json::to_string_pretty(&report)
                    .unwrap_or_else(|err| format!("{{\"valid\":true,\"error\":\"{err}\"}}"));
                ValidateOutput {
                    exit_code: 0,
                    stdout: format!("{body}\n"),
                    stderr: String::new(),
                }
            } else {
                let stdout = format!(
                    "valid: {} ({}, {} steps)\n",
                    wf.name,
                    wf.profile,
                    wf.steps.len()
                );
                let mut stderr = String::new();
                for warn in warnings {
                    let _ = writeln!(stderr, "warning: {}: {}", warn.pointer, warn.message);
                }
                ValidateOutput {
                    exit_code: 0,
                    stdout,
                    stderr,
                }
            }
        }
        Err(issues) => {
            if json {
                let report = InvalidJsonReport {
                    valid: false,
                    issues,
                };
                let body = serde_json::to_string_pretty(&report)
                    .unwrap_or_else(|err| format!("{{\"valid\":false,\"error\":\"{err}\"}}"));
                ValidateOutput {
                    exit_code: 2,
                    stdout: String::new(),
                    stderr: format!("{body}\n"),
                }
            } else {
                let mut stderr = String::new();
                for issue in issues {
                    let _ = writeln!(stderr, "{issue}");
                }
                ValidateOutput {
                    exit_code: 2,
                    stdout: String::new(),
                    stderr,
                }
            }
        }
    }
}

/// Executes `maestro --profile <p> validate <workflow.yaml> [--json]`.
pub fn run_validate(
    workflow_path: &Path,
    loaded: &LoadedProfile,
    paths: &ConfigPaths,
    base_dir: Option<&Path>,
    json: bool,
) -> ValidateOutput {
    let result = validate_workflow(workflow_path, loaded, paths, base_dir);
    format_validation(&result, json)
}

fn to_router_role(role: EngineRole) -> RouterRole {
    match role {
        EngineRole::Spec => RouterRole::Spec,
        EngineRole::Review => RouterRole::Review,
        EngineRole::Implement => RouterRole::Implement,
        EngineRole::FanoutWorker => RouterRole::FanoutWorker,
        EngineRole::Summarize => RouterRole::Summarize,
        EngineRole::Classify => RouterRole::Classify,
        EngineRole::CommitMsg => RouterRole::CommitMsg,
    }
}

fn collect_agy_mcp_warnings(
    validated: &ValidatedWorkflow,
    router: &RouterConfig,
) -> Vec<ValidationWarning> {
    let mut warnings = Vec::new();
    for (idx, step) in validated.workflow().steps.iter().enumerate() {
        let step_mcp = step.mcp.as_deref().filter(|m| !m.is_empty());
        if let (Some(role), Some(mcp)) = (step.role, step_mcp) {
            if router
                .primary(to_router_role(role))
                .is_ok_and(|target| target.agent == AgentKind::Agy)
            {
                warnings.push(ValidationWarning {
                    pointer: format!("/steps/{idx}/mcp"),
                    message: format!(
                        "step '{}' is routed to agy, which ignores mcp config ({})",
                        step.id,
                        mcp.join(", ")
                    ),
                });
            }
        }

        if let Some((role, mcp)) = fanout_step_mcp(step) {
            if router
                .primary(to_router_role(role))
                .is_ok_and(|target| target.agent == AgentKind::Agy)
            {
                warnings.push(ValidationWarning {
                    pointer: format!("/steps/{idx}/step/mcp"),
                    message: format!(
                        "fanout step '{}' is routed to agy, which ignores mcp config ({})",
                        step.id,
                        mcp.join(", ")
                    ),
                });
            }
        }
    }
    warnings
}

fn fanout_step_mcp(step: &Step) -> Option<(EngineRole, &[String])> {
    let fs = step.step.as_ref()?;
    let mcp = fs.mcp.as_deref().filter(|m| !m.is_empty())?;
    Some((fs.role, mcp))
}
