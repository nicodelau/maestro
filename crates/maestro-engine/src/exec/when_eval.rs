use std::collections::BTreeMap;

use maestro_core::{ErrorCode, MaestroError, Result, StepId, StepStatus};

use crate::when::{CmpOp, Literal, WhenExpr};

#[derive(Debug, Clone, Default)]
pub struct StepEvalRecord {
    pub skipped: bool,
    pub exit_code: Option<i32>,
    pub ok: Option<bool>,
    pub status: Option<StepStatus>,
    pub json_out: Option<serde_json::Value>,
}

pub fn eval_when(expr: &WhenExpr, records: &BTreeMap<StepId, StepEvalRecord>) -> Result<bool> {
    eval_when_with_inputs(expr, records, &BTreeMap::new())
}

pub fn eval_when_with_inputs(
    expr: &WhenExpr,
    records: &BTreeMap<StepId, StepEvalRecord>,
    inputs: &BTreeMap<String, String>,
) -> Result<bool> {
    let WhenExpr::Cmp { path, op, literal } = expr;
    if path.len() == 2 && path[0] == "job" && path[1] == "has_check" {
        let has_check = inputs.get("job.has_check").is_some_and(|v| v == "true");
        return compare_value(&EvalValue::Bool(has_check), *op, literal);
    }
    if path.len() == 2 && path[0] == "inputs" {
        let input_name = &path[1];
        let raw = inputs
            .get(input_name)
            .map(String::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        return compare_value(&EvalValue::Str(raw), *op, literal);
    }

    let Some(step_name) = path.first() else {
        return Err(MaestroError::new(
            ErrorCode::WorkflowInvalid,
            "empty path in when expression",
        ));
    };

    let step_id = StepId::new(step_name).map_err(|_| {
        MaestroError::new(
            ErrorCode::WorkflowInvalid,
            format!("invalid step id '{step_name}' in when expression"),
        )
    })?;

    let record = records.get(&step_id).ok_or_else(|| {
        MaestroError::new(
            ErrorCode::WorkflowInvalid,
            format!("when references step '{step_name}' which has no recorded state"),
        )
    })?;

    let field_path = &path[1..];
    if field_path.is_empty() {
        return Err(MaestroError::new(
            ErrorCode::WorkflowInvalid,
            format!("when references step '{step_name}' without a field"),
        ));
    }

    let val = resolve_field(record, field_path).ok_or_else(|| {
        MaestroError::new(
            ErrorCode::WorkflowInvalid,
            format!("when references missing field '{}'", path.join(".")),
        )
    })?;

    compare_value(&val, *op, literal)
}

#[derive(Debug, Clone)]
enum EvalValue {
    Bool(bool),
    Int(i64),
    Str(String),
}

fn resolve_field(record: &StepEvalRecord, field_path: &[String]) -> Option<EvalValue> {
    if let Some(json) = &record.json_out {
        if let Some(found) = lookup_json(json, field_path) {
            return json_to_eval_value(found);
        }
    }

    if field_path.len() == 1 {
        match field_path[0].as_str() {
            "skipped" => return Some(EvalValue::Bool(record.skipped)),
            "ok" | "success" => return record.ok.map(EvalValue::Bool),
            "exit_code" => return record.exit_code.map(|c| EvalValue::Int(i64::from(c))),
            "status" => return record.status.map(|s| EvalValue::Str(s.as_str().to_owned())),
            _ => {}
        }
    }

    None
}

fn lookup_json<'a>(root: &'a serde_json::Value, path: &[String]) -> Option<&'a serde_json::Value> {
    let mut cur = root;
    for key in path {
        cur = cur.get(key.as_str())?;
    }
    Some(cur)
}

fn json_to_eval_value(val: &serde_json::Value) -> Option<EvalValue> {
    match val {
        serde_json::Value::Bool(b) => Some(EvalValue::Bool(*b)),
        serde_json::Value::Number(n) => n.as_i64().map(EvalValue::Int),
        serde_json::Value::String(s) => Some(EvalValue::Str(s.clone())),
        _ => None,
    }
}

fn compare_value(actual: &EvalValue, op: CmpOp, expected: &Literal) -> Result<bool> {
    let eq = match (actual, expected) {
        (EvalValue::Bool(a), Literal::Bool(b)) => a == b,
        (EvalValue::Int(a), Literal::Int(b)) => a == b,
        (EvalValue::Str(a), Literal::Str(b)) => a == b,
        _ => {
            return Err(MaestroError::new(
                ErrorCode::WorkflowInvalid,
                "type mismatch in when comparison",
            ));
        }
    };

    Ok(match op {
        CmpOp::Eq => eq,
        CmpOp::Ne => !eq,
    })
}
