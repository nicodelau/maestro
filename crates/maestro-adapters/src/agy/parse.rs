use maestro_core::{
    truncate_stderr_tail, AgentKind, ErrorCode, ExecutionResult, ExitStatusInfo, Outcome,
    TokenUsage,
};
use serde_json::Value;

use crate::contract::{truncate_activity, AgentEvent, StreamParser};

pub const AGY_QUOTA_EXHAUSTED_DETAIL: &str = "agy quota exhausted (429)";

#[derive(Debug)]
pub struct AgyStreamParser {
    requested_model: String,
    model_reported: Option<String>,
    external_session_id: Option<String>,
    permission_mode: Option<String>,
    accumulated_text: String,
    result_text: Option<String>,
    result_status: Option<String>,
    result_error: Option<String>,
    usage: TokenUsage,
    permission_denials: Vec<String>,
    has_command_denial: bool,
    denied_commands: Vec<String>,
    saw_result: bool,
    invalid_json: bool,
}

impl AgyStreamParser {
    pub fn new(requested_model: &str) -> Self {
        Self {
            requested_model: requested_model.to_string(),
            model_reported: None,
            external_session_id: None,
            permission_mode: None,
            accumulated_text: String::new(),
            result_text: None,
            result_status: None,
            result_error: None,
            usage: TokenUsage::default(),
            permission_denials: Vec::new(),
            has_command_denial: false,
            denied_commands: Vec::new(),
            saw_result: false,
            invalid_json: false,
        }
    }

    fn capture_conversation_id(&mut self, id: Option<&str>) {
        if self.external_session_id.is_none() {
            if let Some(conv_id) = id {
                if !conv_id.is_empty() {
                    self.external_session_id = Some(conv_id.to_string());
                }
            }
        }
    }

    fn record_denied_command(&mut self, value: &Value) {
        if let Some(cmd) = value
            .pointer("/step_update/tool_info/parameters/CommandLine")
            .and_then(Value::as_str)
        {
            let normalized = normalize_single_line(cmd);
            if !normalized.is_empty() && !self.denied_commands.contains(&normalized) {
                self.denied_commands.push(normalized);
            }
        }
    }
}

impl StreamParser for AgyStreamParser {
    fn feed_line(&mut self, line: &str) -> Vec<AgentEvent> {
        if line.trim().is_empty() {
            return Vec::new();
        }

        let value: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => {
                self.invalid_json = true;
                return Vec::new();
            }
        };

        let mut events = Vec::new();
        let event_kind = value.get("event").and_then(Value::as_str).unwrap_or("");

        match event_kind {
            "init" => {
                let conv_id = value.get("conversation_id").and_then(Value::as_str);
                self.capture_conversation_id(conv_id);

                let model = value
                    .pointer("/init/model")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let permission_mode = value
                    .pointer("/init/permission_mode")
                    .and_then(Value::as_str)
                    .map(str::to_string);

                if !model.is_empty() {
                    self.model_reported = Some(model.clone());
                }
                self.permission_mode = permission_mode.clone();

                events.push(AgentEvent::Init {
                    model,
                    external_session_id: conv_id.unwrap_or("").to_string(),
                    permission_mode,
                    api_key_source: None,
                });
            }
            "step_update" => {
                let conv_id = value
                    .pointer("/step_update/conversation_id")
                    .and_then(Value::as_str);
                self.capture_conversation_id(conv_id);

                if value
                    .pointer("/step_update/step_type")
                    .and_then(Value::as_str)
                    == Some("tool")
                {
                    let tool_name = value
                        .pointer("/step_update/tool_name")
                        .and_then(Value::as_str)
                        .or_else(|| {
                            value
                                .pointer("/step_update/tool_info/name")
                                .and_then(Value::as_str)
                        })
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("tool");
                    let state = value
                        .pointer("/step_update/state")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("UNKNOWN");
                    let activity = truncate_activity(&format!("{tool_name} {state}"));
                    events.push(AgentEvent::Activity(activity));

                    if tool_name == "run_command" && is_denied_run_command_step(&value, state) {
                        self.record_denied_command(&value);
                    }
                }

                if let Some(delta) = value
                    .pointer("/step_update/text_delta")
                    .and_then(Value::as_str)
                {
                    if !delta.is_empty() {
                        self.accumulated_text.push_str(delta);
                        events.push(AgentEvent::TextDelta(delta.to_string()));
                    }
                }
            }
            "result" => {
                self.saw_result = true;
                if let Some(res) = value.get("result") {
                    self.capture_conversation_id(
                        res.get("conversation_id").and_then(Value::as_str),
                    );

                    self.result_status = res
                        .get("status")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    self.result_error =
                        res.get("error").and_then(Value::as_str).map(str::to_string);
                    self.result_text = res
                        .get("response")
                        .and_then(Value::as_str)
                        .map(str::to_string);

                    if let Some(usage_obj) = res.get("usage") {
                        let usage = parse_agy_usage(usage_obj);
                        self.usage = usage;
                        events.push(AgentEvent::Usage(usage));
                    }

                    if let Some(turns) = res.get("num_turns").and_then(Value::as_u64) {
                        if let Ok(n) = u32::try_from(turns) {
                            events.push(AgentEvent::Turns(n));
                        }
                    }

                    if let Some(denied) = res.get("denied_actions").and_then(Value::as_array) {
                        for item in denied {
                            if is_command_denied_action(item) {
                                self.has_command_denial = true;
                            }
                            self.permission_denials.push(format_denied_action(item));
                        }
                    }
                }
                events.push(AgentEvent::Finished);
            }
            _ => {}
        }

        events
    }

    fn finish(
        self: Box<Self>,
        exit: ExitStatusInfo,
        stderr_tail: &str,
        duration_ms: u64,
    ) -> ExecutionResult {
        let model_matches = self.model_reported.as_deref() == Some(self.requested_model.as_str());
        let outcome = if exit.timed_out {
            Outcome::Failure(ErrorCode::Timeout)
        } else if exit.cancelled {
            Outcome::Failure(ErrorCode::Cancelled)
        } else if !self.saw_result || self.invalid_json {
            Outcome::Failure(ErrorCode::OutputInvalid)
        } else if !self.permission_denials.is_empty() {
            if self.result_status.as_deref() == Some("SUCCESS") && !model_matches {
                Outcome::Failure(ErrorCode::AdapterUnsupported)
            } else {
                Outcome::Failure(ErrorCode::PolicyDenied)
            }
        } else if exit.code == Some(0) && self.result_status.as_deref() == Some("SUCCESS") {
            if model_matches {
                Outcome::Success
            } else {
                Outcome::Failure(ErrorCode::AdapterUnsupported)
            }
        } else if self.result_status.as_deref() == Some("ERROR")
            && self
                .result_error
                .as_deref()
                .is_some_and(|err| err.starts_with("invalid model selection"))
        {
            Outcome::Failure(ErrorCode::AdapterUnsupported)
        } else {
            Outcome::Failure(ErrorCode::Unknown)
        };

        let response_text = match self.result_text {
            Some(text) => Some(text),
            None if !self.accumulated_text.is_empty() => Some(self.accumulated_text),
            None => None,
        };

        let error_detail = if outcome.is_success() {
            None
        } else if self.invalid_json {
            Some("invalid JSON line in agy stream".to_string())
        } else if !self.saw_result {
            Some("missing result event in agy stream".to_string())
        } else if outcome == Outcome::Failure(ErrorCode::PolicyDenied) {
            let denied = self.permission_denials.join(", ");
            let status_tag = self.result_status.as_deref().unwrap_or("UNKNOWN");
            Some(format!("agy denied actions ({status_tag}): {denied}"))
        } else if outcome == Outcome::Failure(ErrorCode::Unknown)
            && is_agy_quota_exhausted_stderr(stderr_tail)
        {
            Some(AGY_QUOTA_EXHAUSTED_DETAIL.to_string())
        } else if self.result_error.is_some() {
            self.result_error
        } else if outcome == Outcome::Failure(ErrorCode::AdapterUnsupported) {
            Some(format!(
                "model mismatch: requested '{}', reported '{:?}'",
                self.requested_model, self.model_reported
            ))
        } else {
            Some(format!(
                "agy exited with {:?} and status {:?}",
                exit.code, self.result_status
            ))
        };

        let denied_tool_rules = if self.has_command_denial {
            self.denied_commands
        } else {
            Vec::new()
        };

        ExecutionResult {
            agent: AgentKind::Agy,
            outcome,
            exit,
            model_reported: self.model_reported,
            external_session_id: self.external_session_id,
            permission_mode: self.permission_mode,
            response_text,
            usage: self.usage,
            quota: None,
            permission_denials: self.permission_denials,
            denied_tool_rules,
            list_price_equivalent_usd: None,
            duration_ms,
            stderr_tail: truncate_stderr_tail(stderr_tail),
            error_detail,
        }
    }
}

fn is_denied_run_command_step(value: &Value, state: &str) -> bool {
    if state.eq_ignore_ascii_case("DONE") {
        let has_output = value
            .pointer("/step_update/tool_info/output")
            .or_else(|| value.pointer("/step_update/output"))
            .is_some_and(|v| !v.is_null());
        return !has_output;
    }
    if state.eq_ignore_ascii_case("ERROR") {
        let error_msg = value
            .pointer("/step_update/tool_info/error/message")
            .and_then(Value::as_str);
        return match error_msg {
            Some(msg) => {
                let lower = msg.to_ascii_lowercase();
                lower.contains("denied") || lower.contains("permission")
            }
            None => true,
        };
    }
    false
}

fn is_command_denied_action(item: &Value) -> bool {
    if let Some(text) = item.as_str() {
        let s = text.trim().to_ascii_lowercase();
        return s == "command" || s.starts_with("command (") || s.starts_with("command(");
    }
    let Some(action) = item.get("action").and_then(Value::as_str) else {
        return false;
    };
    action.trim().eq_ignore_ascii_case("command")
}

fn normalize_single_line(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_agy_quota_exhausted_stderr(stderr_tail: &str) -> bool {
    for line in stderr_tail.lines() {
        let trimmed = line.trim();
        let Some(json_part) = trimmed.strip_prefix("AGY_ERROR:") else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(json_part.trim()) else {
            continue;
        };
        let status_match = val
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|s| s == "RESOURCE_EXHAUSTED");
        let code_match = val.get("error_code").and_then(Value::as_u64) == Some(429);
        if status_match || code_match {
            return true;
        }
    }
    false
}

fn parse_agy_usage(usage_obj: &Value) -> TokenUsage {
    let input = usage_obj
        .get("input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output = usage_obj
        .get("output_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_read = usage_obj
        .get("cache_read_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let thinking = usage_obj
        .get("thinking_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let total = usage_obj
        .get("total_tokens")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| input.saturating_add(output).saturating_add(cache_read));

    TokenUsage {
        input,
        output,
        cache_read,
        cache_creation: 0,
        thinking,
        total,
    }
}

fn format_denied_action(item: &Value) -> String {
    if let Some(text) = item.as_str() {
        return text.to_string();
    }
    match (
        item.get("action").and_then(Value::as_str),
        item.get("display_name").and_then(Value::as_str),
    ) {
        (Some(action), Some(display)) if !action.is_empty() && !display.is_empty() => {
            format!("{action} ({display})")
        }
        (Some(action), _) if !action.is_empty() => action.to_string(),
        (_, Some(display)) if !display.is_empty() => display.to_string(),
        _ => "unknown".to_string(),
    }
}
