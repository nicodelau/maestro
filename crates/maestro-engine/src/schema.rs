use crate::validate::{Rule, ValidationIssue};

/// Embedded JSON Schema Draft 2020-12 for Maestro workflows.
pub const WORKFLOW_SCHEMA_JSON: &str = include_str!("../../../schemas/workflow.schema.json");

/// Parses the embedded workflow JSON Schema.
pub fn schema_value() -> std::result::Result<serde_json::Value, String> {
    serde_json::from_str(WORKFLOW_SCHEMA_JSON)
        .map_err(|err| format!("embedded workflow schema is invalid JSON: {err}"))
}

/// Checks that the embedded schema is valid under JSON Schema Draft 2020-12.
pub fn is_schema_valid_draft_2020_12() -> bool {
    let Ok(schema) = schema_value() else {
        return false;
    };
    jsonschema::meta::is_valid(&schema) && jsonschema::draft202012::new(&schema).is_ok()
}

/// Validates a JSON representation of a workflow against the embedded Draft 2020-12 schema.
pub fn validate_schema(instance: &serde_json::Value) -> Vec<ValidationIssue> {
    let schema = match schema_value() {
        Ok(s) => s,
        Err(msg) => {
            return vec![ValidationIssue {
                rule: Rule::Schema,
                pointer: "/".to_owned(),
                message: msg,
            }];
        }
    };

    let validator = match jsonschema::draft202012::new(&schema) {
        Ok(v) => v,
        Err(err) => {
            return vec![ValidationIssue {
                rule: Rule::Schema,
                pointer: "/".to_owned(),
                message: format!("failed to compile workflow JSON schema: {err}"),
            }];
        }
    };

    validator
        .iter_errors(instance)
        .map(|err| {
            let raw_ptr = err.instance_path.to_string();
            let pointer = if raw_ptr.is_empty() {
                "/".to_owned()
            } else {
                raw_ptr
            };
            let rule = if pointer.ends_with("/fanout/max") {
                Rule::FanoutMaxExceeded
            } else {
                Rule::Schema
            };
            ValidationIssue {
                rule,
                pointer,
                message: err.to_string(),
            }
        })
        .collect()
}
