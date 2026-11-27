use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};

use maestro_core::ProfileGuard;
use serde::{Deserialize, Serialize};

use crate::context_ref::resolve_context_ref;
use crate::model::{Step, Workflow};
use crate::plan::{Plan, PlannedStep, ValidatedWorkflow};
use crate::schema::validate_schema;
use crate::when::{parse_when, WhenExpr};

pub struct ValidationContext<'a> {
    pub guard: &'a ProfileGuard,
    pub allowed_dirs: &'a [PathBuf],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rule {
    Schema,
    DuplicateStepId,
    UnknownStepRef,
    WhenSyntax,
    ContextRefUnknown,
    AcceptanceNotYesNo,
    ProfileMismatch,
    PathOutsideProfile,
    BinaryNotAllowed,
    McpNotAllowed,
    McpOnNonLlmStep,
    IdempotencyNotOnRun,
    FanoutMaxExceeded,
}

impl fmt::Display for Rule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Schema => "schema",
            Self::DuplicateStepId => "duplicate_step_id",
            Self::UnknownStepRef => "unknown_step_ref",
            Self::WhenSyntax => "when_syntax",
            Self::ContextRefUnknown => "context_ref_unknown",
            Self::AcceptanceNotYesNo => "acceptance_not_yes_no",
            Self::ProfileMismatch => "profile_mismatch",
            Self::PathOutsideProfile => "path_outside_profile",
            Self::BinaryNotAllowed => "binary_not_allowed",
            Self::McpNotAllowed => "mcp_not_allowed",
            Self::McpOnNonLlmStep => "mcp_on_non_llm_step",
            Self::IdempotencyNotOnRun => "idempotency_not_on_run",
            Self::FanoutMaxExceeded => "fanout_max_exceeded",
        };
        f.write_str(name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationIssue {
    pub rule: Rule,
    pub pointer: String,
    pub message: String,
}

impl fmt::Display for ValidationIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}: {}", self.rule, self.pointer, self.message)
    }
}

/// Reads a workflow YAML file from disk and runs `parse_and_validate`.
pub fn load_workflow(
    path: &Path,
    ctx: &ValidationContext<'_>,
) -> std::result::Result<ValidatedWorkflow, Vec<ValidationIssue>> {
    let yaml = fs::read_to_string(path).map_err(|err| {
        vec![ValidationIssue {
            rule: Rule::Schema,
            pointer: "/".to_owned(),
            message: format!("failed to read workflow '{}': {err}", path.display()),
        }]
    })?;
    parse_and_validate(&yaml, path, ctx)
}

/// Parses and validates a workflow YAML string in order:
/// (1) YAML parseable, (2) JSON Schema, (3) typed deserialization, (4) semantic rules.
/// Accumulates all issues before returning.
pub fn parse_and_validate(
    yaml: &str,
    origin: &Path,
    ctx: &ValidationContext<'_>,
) -> std::result::Result<ValidatedWorkflow, Vec<ValidationIssue>> {
    let yaml_val: serde_yaml::Value = match serde_yaml::from_str(yaml) {
        Ok(v) => v,
        Err(err) => {
            return Err(vec![ValidationIssue {
                rule: Rule::Schema,
                pointer: "/".to_owned(),
                message: format!("invalid YAML: {err}"),
            }]);
        }
    };

    let json_val: serde_json::Value = match serde_json::to_value(&yaml_val) {
        Ok(v) => v,
        Err(err) => {
            return Err(vec![ValidationIssue {
                rule: Rule::Schema,
                pointer: "/".to_owned(),
                message: format!("workflow cannot be represented as JSON: {err}"),
            }]);
        }
    };

    let mut issues = validate_schema(&json_val);

    let workflow: Workflow = match serde_yaml::from_value(yaml_val) {
        Ok(w) => w,
        Err(err) => {
            if issues.is_empty() {
                issues.push(ValidationIssue {
                    rule: Rule::Schema,
                    pointer: "/".to_owned(),
                    message: format!("invalid workflow structure: {err}"),
                });
            }
            return Err(issues);
        }
    };

    let planned_steps = validate_semantics(&workflow, origin, ctx, &mut issues);

    if issues.is_empty() {
        Ok(ValidatedWorkflow::new(
            workflow,
            Plan {
                steps: planned_steps,
            },
        ))
    } else {
        Err(issues)
    }
}

fn validate_semantics(
    workflow: &Workflow,
    origin: &Path,
    ctx: &ValidationContext<'_>,
    issues: &mut Vec<ValidationIssue>,
) -> Vec<PlannedStep> {
    if workflow.profile != ctx.guard.profile() {
        issues.push(ValidationIssue {
            rule: Rule::ProfileMismatch,
            pointer: "/profile".to_owned(),
            message: format!(
                "workflow profile '{}' does not match active profile '{}'",
                workflow.profile,
                ctx.guard.profile()
            ),
        });
    }

    if !is_origin_allowed(origin, ctx) {
        issues.push(ValidationIssue {
            rule: Rule::PathOutsideProfile,
            pointer: "/".to_owned(),
            message: format!(
                "workflow path '{}' is outside allowed directories for profile '{}'",
                origin.display(),
                ctx.guard.profile()
            ),
        });
    }

    for (idx, acc) in workflow.acceptance.iter().enumerate() {
        if !is_yes_no_question(acc) {
            issues.push(ValidationIssue {
                rule: Rule::AcceptanceNotYesNo,
                pointer: format!("/acceptance/{idx}"),
                message: "acceptance criterion must be non-empty and end with '?'".to_owned(),
            });
        }
    }

    let all_step_ids: HashSet<&str> = workflow.steps.iter().map(|s| s.id.as_str()).collect();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut prior_step_ids: HashSet<String> = HashSet::new();
    let mut prior_outputs: HashSet<String> = HashSet::new();
    let mut planned_steps = Vec::with_capacity(workflow.steps.len());

    for (idx, step) in workflow.steps.iter().enumerate() {
        let id_str = step.id.as_str();
        if !seen_ids.insert(id_str.to_owned()) {
            issues.push(ValidationIssue {
                rule: Rule::DuplicateStepId,
                pointer: format!("/steps/{idx}/id"),
                message: format!("duplicate step id '{id_str}'"),
            });
        }

        for (j, acc) in step.acceptance.iter().enumerate() {
            if !is_yes_no_question(acc) {
                issues.push(ValidationIssue {
                    rule: Rule::AcceptanceNotYesNo,
                    pointer: format!("/steps/{idx}/acceptance/{j}"),
                    message: "acceptance criterion must be non-empty and end with '?'".to_owned(),
                });
            }
        }

        let parsed_when = validate_step_when(step, idx, workflow, &prior_step_ids, issues);
        validate_step_for_each_repo(step, idx, issues);
        validate_step_run(step, idx, workflow, ctx, issues);
        validate_step_idempotency(step, idx, issues);
        validate_step_mcp(step, idx, ctx, issues);
        validate_step_fanout(step, idx, workflow, &prior_outputs, ctx, issues);
        validate_step_on_fail(step, idx, workflow, &all_step_ids, &prior_outputs, issues);
        validate_step_on_conflict(step, idx, workflow, &prior_outputs, issues);
        validate_context_list(
            &step.context,
            &format!("/steps/{idx}/context"),
            workflow,
            &prior_outputs,
            issues,
        );

        prior_step_ids.insert(id_str.to_owned());
        if let Some(out) = &step.out {
            if !out.trim().is_empty() {
                prior_outputs.insert(out.clone());
            }
        }
        if let Some(fstep) = &step.step {
            if let Some(out) = &fstep.out {
                if !out.trim().is_empty() {
                    prior_outputs.insert(out.clone());
                }
            }
        }

        planned_steps.push(PlannedStep {
            id: step.id.clone(),
            index: idx,
            when: parsed_when,
        });
    }

    planned_steps
}

pub(crate) fn extract_whole_input_ref(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let inner = trimmed.strip_prefix("${")?.strip_suffix('}')?;
    if inner.is_empty()
        || inner.contains('{')
        || inner.contains('}')
        || !inner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    Some(inner)
}

fn validate_step_when(
    step: &Step,
    idx: usize,
    workflow: &Workflow,
    prior_step_ids: &HashSet<String>,
    issues: &mut Vec<ValidationIssue>,
) -> Option<WhenExpr> {
    let when_raw = step.when.as_deref()?;
    match parse_when(when_raw) {
        Ok(expr) => {
            let WhenExpr::Cmp { path, .. } = &expr;
            if path.len() == 2 && path[0] == "job" && path[1] == "has_check" {
                // Built-in job predicate (0004 E11 / D8).
            } else if path.len() == 2 && path[0] == "inputs" {
                let input_name = &path[1];
                if !workflow.inputs.contains_key(input_name) {
                    issues.push(ValidationIssue {
                        rule: Rule::UnknownStepRef,
                        pointer: format!("/steps/{idx}/when"),
                        message: format!(
                            "when references unknown input '{input_name}' on step '{}'",
                            step.id
                        ),
                    });
                }
            } else if let Some(target_step) = path.first() {
                if !prior_step_ids.contains(target_step) {
                    issues.push(ValidationIssue {
                        rule: Rule::UnknownStepRef,
                        pointer: format!("/steps/{idx}/when"),
                        message: format!(
                            "when references step '{target_step}' which has not been declared before step '{}'",
                            step.id
                        ),
                    });
                }
            }
            Some(expr)
        }
        Err(msg) => {
            issues.push(ValidationIssue {
                rule: Rule::WhenSyntax,
                pointer: format!("/steps/{idx}/when"),
                message: msg,
            });
            None
        }
    }
}

fn validate_step_for_each_repo(step: &Step, idx: usize, issues: &mut Vec<ValidationIssue>) {
    if step.for_each_repo.is_some() && step.run.is_none() {
        issues.push(ValidationIssue {
            rule: Rule::Schema,
            pointer: format!("/steps/{idx}/for_each_repo"),
            message: "'for_each_repo' is only allowed on 'run' steps".to_owned(),
        });
    }
}

fn validate_step_run(
    step: &Step,
    idx: usize,
    workflow: &Workflow,
    ctx: &ValidationContext<'_>,
    issues: &mut Vec<ValidationIssue>,
) {
    let Some(cmd) = &step.run else {
        return;
    };
    if step.for_each_repo.is_some() && matches!(cmd.trim(), "${repo.check}" | "${check}") {
        return;
    }
    if let Some(input_name) = extract_whole_input_ref(cmd) {
        if workflow
            .inputs
            .get(input_name)
            .is_some_and(|spec| spec.input_type.eq_ignore_ascii_case("argv"))
        {
            return;
        }
    }
    let Some(first_token) = cmd.split_whitespace().next() else {
        issues.push(ValidationIssue {
            rule: Rule::BinaryNotAllowed,
            pointer: format!("/steps/{idx}/run"),
            message: "run command must not be empty".to_owned(),
        });
        return;
    };
    if first_token.contains("${") {
        issues.push(ValidationIssue {
            rule: Rule::BinaryNotAllowed,
            pointer: format!("/steps/{idx}/run"),
            message: format!(
                "variable interpolation is not allowed in the binary token '{first_token}'"
            ),
        });
        return;
    }
    if let Err(err) = ctx.guard.check_binary(first_token) {
        issues.push(ValidationIssue {
            rule: Rule::BinaryNotAllowed,
            pointer: format!("/steps/{idx}/run"),
            message: err.message,
        });
    }
}

fn validate_step_idempotency(step: &Step, idx: usize, issues: &mut Vec<ValidationIssue>) {
    if step.idempotency.is_some() && step.run.is_none() {
        issues.push(ValidationIssue {
            rule: Rule::IdempotencyNotOnRun,
            pointer: format!("/steps/{idx}/idempotency"),
            message: "'idempotency' is only allowed on 'run' steps".to_owned(),
        });
    }
}

fn validate_step_mcp(
    step: &Step,
    idx: usize,
    ctx: &ValidationContext<'_>,
    issues: &mut Vec<ValidationIssue>,
) {
    let Some(mcp_list) = &step.mcp else {
        return;
    };
    if step.role.is_none() && step.fanout.is_none() {
        issues.push(ValidationIssue {
            rule: Rule::McpOnNonLlmStep,
            pointer: format!("/steps/{idx}/mcp"),
            message: "'mcp' is only allowed on 'role' or 'fanout' steps".to_owned(),
        });
        return;
    }
    for (j, name) in mcp_list.iter().enumerate() {
        if let Err(err) = ctx.guard.check_mcp(name) {
            issues.push(ValidationIssue {
                rule: Rule::McpNotAllowed,
                pointer: format!("/steps/{idx}/mcp/{j}"),
                message: err.message,
            });
        }
    }
}

fn validate_step_fanout(
    step: &Step,
    idx: usize,
    workflow: &Workflow,
    prior_outputs: &HashSet<String>,
    ctx: &ValidationContext<'_>,
    issues: &mut Vec<ValidationIssue>,
) {
    let Some(fanout) = &step.fanout else {
        return;
    };
    let max_ptr = format!("/steps/{idx}/fanout/max");
    if (fanout.max == 0 || fanout.max > 3)
        && !issues
            .iter()
            .any(|i| i.rule == Rule::FanoutMaxExceeded && i.pointer == max_ptr)
    {
        issues.push(ValidationIssue {
            rule: Rule::FanoutMaxExceeded,
            pointer: max_ptr,
            message: format!("fanout.max must be between 1 and 3, got {}", fanout.max),
        });
    }
    if let Some(fstep) = &step.step {
        if let Some(mcp_list) = &fstep.mcp {
            for (j, name) in mcp_list.iter().enumerate() {
                if let Err(err) = ctx.guard.check_mcp(name) {
                    issues.push(ValidationIssue {
                        rule: Rule::McpNotAllowed,
                        pointer: format!("/steps/{idx}/step/mcp/{j}"),
                        message: err.message,
                    });
                }
            }
        }
        validate_context_list(
            &fstep.context,
            &format!("/steps/{idx}/step/context"),
            workflow,
            prior_outputs,
            issues,
        );
    }
}

fn validate_step_on_fail(
    step: &Step,
    idx: usize,
    workflow: &Workflow,
    all_step_ids: &HashSet<&str>,
    prior_outputs: &HashSet<String>,
    issues: &mut Vec<ValidationIssue>,
) {
    let Some(on_fail) = &step.on_fail else {
        return;
    };
    if !all_step_ids.contains(on_fail.retry_with.as_str()) {
        issues.push(ValidationIssue {
            rule: Rule::UnknownStepRef,
            pointer: format!("/steps/{idx}/on_fail/retry_with"),
            message: format!(
                "on_fail.retry_with references unknown step '{}'",
                on_fail.retry_with
            ),
        });
    }
    validate_context_list(
        &on_fail.context,
        &format!("/steps/{idx}/on_fail/context"),
        workflow,
        prior_outputs,
        issues,
    );
}

fn validate_step_on_conflict(
    step: &Step,
    idx: usize,
    workflow: &Workflow,
    prior_outputs: &HashSet<String>,
    issues: &mut Vec<ValidationIssue>,
) {
    let Some(on_conflict) = &step.on_conflict else {
        return;
    };
    validate_context_list(
        &on_conflict.context,
        &format!("/steps/{idx}/on_conflict/context"),
        workflow,
        prior_outputs,
        issues,
    );
}

fn validate_context_list(
    list: &[String],
    base_ptr: &str,
    workflow: &Workflow,
    prior_outputs: &HashSet<String>,
    issues: &mut Vec<ValidationIssue>,
) {
    for (j, raw) in list.iter().enumerate() {
        if resolve_context_ref(raw, prior_outputs, &workflow.inputs).is_none() {
            issues.push(ValidationIssue {
                rule: Rule::ContextRefUnknown,
                pointer: format!("{base_ptr}/{j}"),
                message: format!("unknown context reference '{raw}'"),
            });
        }
    }
}

fn is_yes_no_question(s: &str) -> bool {
    let trimmed = s.trim();
    !trimmed.is_empty() && trimmed.ends_with('?')
}

fn is_origin_allowed(origin: &Path, ctx: &ValidationContext<'_>) -> bool {
    if ctx
        .guard
        .check_workflow(ctx.guard.profile(), origin)
        .is_ok()
    {
        return true;
    }
    if ctx.allowed_dirs.is_empty() {
        return false;
    }
    let cwd = std::env::current_dir().ok();
    ctx.allowed_dirs
        .iter()
        .any(|dir| is_path_within(origin, dir, cwd.as_deref()))
}

fn is_path_within(path: &Path, dir: &Path, base_dir: Option<&Path>) -> bool {
    let (resolved_path, resolved_dir) = match (path.is_absolute(), dir.is_absolute(), base_dir) {
        (true, false, Some(base)) => (path.to_path_buf(), base.join(dir)),
        (false, true, Some(base)) => (base.join(path), dir.to_path_buf()),
        _ => (path.to_path_buf(), dir.to_path_buf()),
    };

    let norm_path = normalize_lexical(&resolved_path);
    let norm_dir = normalize_lexical(&resolved_dir);
    if norm_dir.as_os_str().is_empty() {
        return false;
    }

    if let (Ok(canon_path), Ok(canon_dir)) =
        (fs::canonicalize(&norm_path), fs::canonicalize(&norm_dir))
    {
        return canon_path.starts_with(&canon_dir) && canon_path != canon_dir;
    }

    norm_path.starts_with(&norm_dir) && norm_path != norm_dir
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(comp),
            },
            other => out.push(other),
        }
    }
    out
}
