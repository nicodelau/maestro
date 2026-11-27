use std::collections::{BTreeMap, BTreeSet};

use maestro_core::{ErrorCode, ProfileGuard, RepoConfig, StepId};

use crate::exec::inputs::{resolve_all_inputs, validate_var_refs, RunInputs};
use crate::exec::shell::{parse_run_command, ParsedCommandSegment};
use crate::model::Workflow;
use crate::plan::{Plan, ValidatedWorkflow};
use crate::validate::extract_whole_input_ref;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreflightIssue {
    pub code: ErrorCode,
    pub pointer: String,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct RunPlan {
    pub(crate) workflow: Workflow,
    pub(crate) plan: Plan,
    pub(crate) resolved_inputs: BTreeMap<String, String>,
    pub(crate) parsed_runs: BTreeMap<StepId, Vec<ParsedCommandSegment>>,
    pub(crate) for_each_repo_check: BTreeSet<StepId>,
    pub(crate) legacy_check_argv: Option<Vec<String>>,
}

impl RunPlan {
    pub fn workflow(&self) -> &Workflow {
        &self.workflow
    }

    pub fn resolved_inputs(&self) -> &BTreeMap<String, String> {
        &self.resolved_inputs
    }
}

pub fn preflight(
    wf: &ValidatedWorkflow,
    inputs: RunInputs,
    guard: &ProfileGuard,
) -> std::result::Result<(RunPlan, Vec<PreflightIssue>), Vec<PreflightIssue>> {
    preflight_with_repos(wf, inputs, guard, &[])
}

pub fn preflight_with_repos(
    wf: &ValidatedWorkflow,
    inputs: RunInputs,
    guard: &ProfileGuard,
    job_repos: &[RepoConfig],
) -> std::result::Result<(RunPlan, Vec<PreflightIssue>), Vec<PreflightIssue>> {
    let workflow = wf.workflow().clone();
    let plan = wf.plan();
    let mut errors = Vec::new();
    let mut warnings = Vec::new();

    if workflow.profile != guard.profile() {
        errors.push(PreflightIssue {
            code: ErrorCode::ProfileMismatch,
            pointer: "/profile".to_owned(),
            message: format!(
                "workflow profile '{}' does not match active profile '{}'",
                workflow.profile,
                guard.profile()
            ),
        });
    }

    let (resolved_inputs, resolved_argv) = match resolve_all_inputs(&workflow.inputs, &inputs) {
        Ok(maps) => maps,
        Err(mut input_issues) => {
            errors.append(&mut input_issues);
            (BTreeMap::new(), BTreeMap::new())
        }
    };

    let mut allowed_vars: BTreeSet<String> = workflow.inputs.keys().cloned().collect();
    allowed_vars.insert("job".to_owned());
    allowed_vars.insert("profile".to_owned());
    allowed_vars.insert("project".to_owned());

    let mut parsed_runs = BTreeMap::new();
    let mut for_each_repo_check = BTreeSet::new();
    let mut legacy_check_argv = None;

    for (idx, step) in workflow.steps.iter().enumerate() {
        if let Some(out) = &step.out {
            if !is_valid_out_name(out, step.for_each_repo.is_some()) {
                errors.push(PreflightIssue {
                    code: ErrorCode::WorkflowInvalid,
                    pointer: format!("/steps/{idx}/out"),
                    message: format!("invalid out artifact name '{out}'"),
                });
            }
        }
        if let Some(fstep) = &step.step {
            if let Some(out) = &fstep.out {
                if !is_valid_out_name(out, false) {
                    errors.push(PreflightIssue {
                        code: ErrorCode::WorkflowInvalid,
                        pointer: format!("/steps/{idx}/step/out"),
                        message: format!("invalid out artifact name '{out}'"),
                    });
                }
            }
        }

        if let Some(raw_run) = &step.run {
            let trimmed_run = raw_run.trim();
            if step.for_each_repo.is_some() && matches!(trimmed_run, "${repo.check}" | "${check}") {
                for_each_repo_check.insert(step.id.clone());
                for repo in job_repos {
                    if let Some(argv) = &repo.check {
                        if let Err((code, message)) = ParsedCommandSegment::from_argv(argv, guard) {
                            errors.push(PreflightIssue {
                                code,
                                pointer: format!("/steps/{idx}/run"),
                                message: format!("repo '{}': {message}", repo.name),
                            });
                        }
                    }
                }
                if let Some(argv) = resolved_argv.get("check") {
                    match ParsedCommandSegment::from_argv(argv, guard) {
                        Ok(_) => {
                            legacy_check_argv = Some(argv.clone());
                        }
                        Err((code, message)) => {
                            errors.push(PreflightIssue {
                                code,
                                pointer: format!("/steps/{idx}/run"),
                                message,
                            });
                        }
                    }
                }
            } else {
                let is_argv_ref = extract_whole_input_ref(raw_run).filter(|input_name| {
                    workflow
                        .inputs
                        .get(*input_name)
                        .is_some_and(|spec| spec.input_type.eq_ignore_ascii_case("argv"))
                });

                if let Some(input_name) = is_argv_ref {
                    if let Some(argv) = resolved_argv.get(input_name) {
                        match ParsedCommandSegment::from_argv(argv, guard) {
                            Ok(seg) => {
                                parsed_runs.insert(step.id.clone(), vec![seg]);
                            }
                            Err((code, message)) => {
                                errors.push(PreflightIssue {
                                    code,
                                    pointer: format!("/steps/{idx}/run"),
                                    message,
                                });
                            }
                        }
                    } else if step.when.is_none() {
                        errors.push(PreflightIssue {
                            code: ErrorCode::WorkflowInvalid,
                            pointer: format!("/steps/{idx}/run"),
                            message: format!(
                                "run command resolved from argv input '{input_name}' is empty"
                            ),
                        });
                    }
                } else {
                    match parse_run_command(raw_run, guard) {
                        Ok(segments) => {
                            for seg in &segments {
                                for arg in &seg.args {
                                    if let Err(msg) = validate_var_refs(arg, &allowed_vars) {
                                        errors.push(PreflightIssue {
                                            code: ErrorCode::WorkflowInvalid,
                                            pointer: format!("/steps/{idx}/run"),
                                            message: msg,
                                        });
                                    }
                                }
                            }
                            parsed_runs.insert(step.id.clone(), segments);
                        }
                        Err((code, message)) => {
                            errors.push(PreflightIssue {
                                code,
                                pointer: format!("/steps/{idx}/run"),
                                message,
                            });
                        }
                    }
                }
            }
        }

        if step.fanout.is_some() {
            warnings.push(PreflightIssue {
                code: ErrorCode::AdapterUnsupported,
                pointer: format!("/steps/{idx}/fanout"),
                message: "fanout steps are not supported in Phase 2 and will block if executed"
                    .to_owned(),
            });
        }

        if step.on_conflict.is_some() {
            warnings.push(PreflightIssue {
                code: ErrorCode::AdapterUnsupported,
                pointer: format!("/steps/{idx}/on_conflict"),
                message: "on_conflict is ignored in Phase 2".to_owned(),
            });
        }
    }

    if errors.is_empty() {
        Ok((
            RunPlan {
                workflow,
                plan,
                resolved_inputs,
                parsed_runs,
                for_each_repo_check,
                legacy_check_argv,
            },
            warnings,
        ))
    } else {
        Err(errors)
    }
}

fn is_valid_out_name(out: &str, allow_repo_var: bool) -> bool {
    let trimmed = out.trim();
    if trimmed.is_empty()
        || trimmed != out
        || out.contains('/')
        || out.contains('\\')
        || out.contains("..")
    {
        return false;
    }
    let without_repo = if allow_repo_var {
        out.replace("${repo}", "repo")
    } else {
        out.to_owned()
    };
    !without_repo.contains("${")
}
