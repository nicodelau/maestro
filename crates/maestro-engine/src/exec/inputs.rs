use std::collections::{BTreeMap, BTreeSet};

use maestro_core::{ErrorCode, MaestroError, Result};

use crate::exec::preflight::PreflightIssue;
use crate::model::InputSpec;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunInputs(BTreeMap<String, String>);

impl RunInputs {
    pub fn new(map: BTreeMap<String, String>) -> Self {
        Self(map)
    }

    pub fn parse_kv(args: &[String]) -> Result<Self> {
        let mut map = BTreeMap::new();
        for raw in args {
            let Some((key, val)) = raw.split_once('=') else {
                return Err(MaestroError::new(
                    ErrorCode::WorkflowInvalid,
                    format!("invalid input '{raw}': expected 'key=value'"),
                ));
            };
            let key_trimmed = key.trim();
            if key_trimmed.is_empty() || key_trimmed != key {
                return Err(MaestroError::new(
                    ErrorCode::WorkflowInvalid,
                    format!("invalid input key in '{raw}'"),
                ));
            }
            if map.insert(key.to_owned(), val.to_owned()).is_some() {
                return Err(MaestroError::new(
                    ErrorCode::WorkflowInvalid,
                    format!("duplicate input key '{key}'"),
                ));
            }
        }
        Ok(Self(map))
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }

    pub fn insert(&mut self, key: impl Into<String>, val: impl Into<String>) -> Option<String> {
        self.0.insert(key.into(), val.into())
    }

    pub fn as_map(&self) -> &BTreeMap<String, String> {
        &self.0
    }

    pub fn into_map(self) -> BTreeMap<String, String> {
        self.0
    }
}

pub fn resolve_inputs(
    specs: &BTreeMap<String, InputSpec>,
    provided: &RunInputs,
) -> std::result::Result<BTreeMap<String, String>, Vec<PreflightIssue>> {
    let mut issues = Vec::new();
    let mut resolved = BTreeMap::new();

    for (name, spec) in specs {
        if spec.input_type.eq_ignore_ascii_case("secret") {
            issues.push(PreflightIssue {
                code: ErrorCode::WorkflowInvalid,
                pointer: format!("/inputs/{name}/type"),
                message: format!("input '{name}' uses forbidden type 'secret'"),
            });
            continue;
        }
        if let Some(val) = provided.get(name) {
            resolved.insert(name.clone(), val.to_owned());
        } else if let Some(def) = &spec.default {
            resolved.insert(name.clone(), def.clone());
        } else if spec.required {
            issues.push(PreflightIssue {
                code: ErrorCode::WorkflowInvalid,
                pointer: format!("/inputs/{name}"),
                message: format!("missing required input '{name}'"),
            });
        }
    }

    if issues.is_empty() {
        Ok(resolved)
    } else {
        Err(issues)
    }
}

/// Extracts all `${var}` variable names from `s`, returning an error on unclosed `${`.
pub fn find_var_refs(s: &str) -> std::result::Result<Vec<String>, String> {
    let mut vars = Vec::new();
    let mut rest = s;
    while let Some(idx) = rest.find("${") {
        let after_open = &rest[idx + 2..];
        let Some(close) = after_open.find('}') else {
            return Err("unclosed '${' variable reference".to_owned());
        };
        let name = &after_open[..close];
        if name.trim().is_empty() {
            return Err("empty '${}' variable reference".to_owned());
        }
        vars.push(name.to_owned());
        rest = &after_open[close + 1..];
    }
    Ok(vars)
}

/// Checks that all `${var}` references in `s` are in `allowed_vars`.
pub fn validate_var_refs(
    s: &str,
    allowed_vars: &BTreeSet<String>,
) -> std::result::Result<(), String> {
    let refs = find_var_refs(s)?;
    for name in refs {
        if !allowed_vars.contains(&name) {
            return Err(format!("unknown variable '${{{name}}}'"));
        }
    }
    Ok(())
}

/// Substitutes `${var}` placeholders in a single token without re-splitting.
pub fn substitute_vars(token: &str, vars: &BTreeMap<String, String>) -> Result<String> {
    let mut out = String::with_capacity(token.len());
    let mut rest = token;
    while let Some(idx) = rest.find("${") {
        out.push_str(&rest[..idx]);
        let after_open = &rest[idx + 2..];
        let Some(close) = after_open.find('}') else {
            return Err(MaestroError::new(
                ErrorCode::WorkflowInvalid,
                "unclosed '${' in command token",
            ));
        };
        let name = &after_open[..close];
        let value = vars.get(name).ok_or_else(|| {
            MaestroError::new(
                ErrorCode::WorkflowInvalid,
                format!("unknown variable '${{{name}}}'"),
            )
        })?;
        out.push_str(value);
        rest = &after_open[close + 1..];
    }
    out.push_str(rest);
    Ok(out)
}
