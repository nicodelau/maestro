use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::model::InputSpec;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContextRef {
    Artifact(String),
    Input(String),
    Diff,
    ConflictDiff,
    Contracts,
    Repo(String),
    Subtask(String),
    Files(String),
    TestFailuresTrim(u32),
}

/// Parses a built-in context reference defined by spec §5.4.
pub fn parse_builtin_context_ref(raw: &str) -> Option<ContextRef> {
    match raw {
        "diff" => Some(ContextRef::Diff),
        "conflict_diff" => Some(ContextRef::ConflictDiff),
        "contracts" => Some(ContextRef::Contracts),
        _ => {
            if let Some(path) = raw.strip_prefix("repo:") {
                if !path.trim().is_empty() {
                    return Some(ContextRef::Repo(path.to_owned()));
                }
                return None;
            }
            if let Some(inner) = raw
                .strip_prefix("subtask:${")
                .and_then(|s| s.strip_suffix('}'))
            {
                if !inner.trim().is_empty() {
                    return Some(ContextRef::Subtask(inner.to_owned()));
                }
                return None;
            }
            if let Some(inner) = raw
                .strip_prefix("files:${")
                .and_then(|s| s.strip_suffix('}'))
            {
                if !inner.trim().is_empty() {
                    return Some(ContextRef::Files(inner.to_owned()));
                }
                return None;
            }
            if let Some(inner) = raw
                .strip_prefix("test_failures:trim(")
                .and_then(|s| s.strip_suffix(')'))
            {
                if let Ok(n) = inner.parse::<u32>() {
                    if n >= 1 {
                        return Some(ContextRef::TestFailuresTrim(n));
                    }
                }
                return None;
            }
            None
        }
    }
}

/// Resolves a context reference against prior step outputs, workflow inputs, and builtins.
pub fn resolve_context_ref(
    raw: &str,
    prior_outputs: &HashSet<String>,
    inputs: &BTreeMap<String, InputSpec>,
) -> Option<ContextRef> {
    if let Some(builtin) = parse_builtin_context_ref(raw) {
        return Some(builtin);
    }
    if prior_outputs.contains(raw) {
        return Some(ContextRef::Artifact(raw.to_owned()));
    }
    if inputs.contains_key(raw) {
        return Some(ContextRef::Input(raw.to_owned()));
    }
    if let Some(key) = raw.strip_prefix("${").and_then(|s| s.strip_suffix('}')) {
        if inputs.contains_key(key) {
            return Some(ContextRef::Input(key.to_owned()));
        }
    }
    None
}
