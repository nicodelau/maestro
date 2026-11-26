use std::path::{Component, Path, PathBuf};

use maestro_core::{
    truncate_stderr_tail, AgentKind, ErrorCode, ExecutionResult, ExitStatusInfo, Outcome,
    QuotaSnapshot, TokenUsage,
};
use serde_json::Value;

use crate::contract::{truncate_activity, AgentEvent, StreamParser};

const UNSAFE_BASH_PREFIX_PROGS: &[&str] = &[
    "sh", "bash", "zsh", "dash", "fish", "ksh", "python", "python3", "perl", "ruby", "node", "env",
    "sudo", "su", "eval", "exec", "tmux", "xargs",
];

#[derive(Debug)]
pub struct ClaudeStreamParser {
    _requested_model: String,
    cwd: Option<PathBuf>,
    model_reported: Option<String>,
    external_session_id: Option<String>,
    permission_mode: Option<String>,
    api_key_source: Option<String>,
    accumulated_text: String,
    result_text: Option<String>,
    usage: TokenUsage,
    emitted_usage: TokenUsage,
    emitted_any_usage: bool,
    current_msg_id: Option<String>,
    current_msg_usage: TokenUsage,
    quota: Option<QuotaSnapshot>,
    permission_denials: Vec<String>,
    denied_tool_rules: Vec<String>,
    list_price_equivalent_usd: Option<f64>,
    saw_result: bool,
    result_is_error: bool,
    api_error_status: Option<u16>,
    invalid_json: bool,
}

impl ClaudeStreamParser {
    pub fn new(requested_model: &str) -> Self {
        Self {
            _requested_model: requested_model.to_string(),
            cwd: None,
            model_reported: None,
            external_session_id: None,
            permission_mode: None,
            api_key_source: None,
            accumulated_text: String::new(),
            result_text: None,
            usage: TokenUsage::default(),
            emitted_usage: TokenUsage::default(),
            emitted_any_usage: false,
            current_msg_id: None,
            current_msg_usage: TokenUsage::default(),
            quota: None,
            permission_denials: Vec::new(),
            denied_tool_rules: Vec::new(),
            list_price_equivalent_usd: None,
            saw_result: false,
            result_is_error: false,
            api_error_status: None,
            invalid_json: false,
        }
    }

    fn capture_session_id(&mut self, value: &Value) {
        if self.external_session_id.is_none() {
            if let Some(id) = value.get("session_id").and_then(Value::as_str) {
                if !id.is_empty() {
                    self.external_session_id = Some(id.to_string());
                }
            }
        }
    }
}

impl StreamParser for ClaudeStreamParser {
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

        self.capture_session_id(&value);

        let mut events = Vec::new();
        let event_type = value.get("type").and_then(Value::as_str).unwrap_or("");

        match event_type {
            "system" => {
                let subtype = value.get("subtype").and_then(Value::as_str).unwrap_or("");
                if subtype == "init" {
                    let model = value
                        .get("model")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let external_session_id = value
                        .get("session_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let permission_mode = value
                        .get("permissionMode")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let api_key_source = value
                        .get("apiKeySource")
                        .and_then(Value::as_str)
                        .map(str::to_string);

                    if !model.is_empty() {
                        self.model_reported = Some(model.clone());
                    }
                    if !external_session_id.is_empty() {
                        self.external_session_id = Some(external_session_id.clone());
                    }
                    if let Some(cwd) = value
                        .get("cwd")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        self.cwd = Some(PathBuf::from(cwd));
                    }
                    self.permission_mode = permission_mode.clone();
                    self.api_key_source = api_key_source.clone();

                    events.push(AgentEvent::Init {
                        model,
                        external_session_id,
                        permission_mode,
                        api_key_source,
                    });
                }
            }
            "assistant" => {
                if let Some(status) = value.get("api_error_status").and_then(Value::as_u64) {
                    if let Ok(code) = u16::try_from(status) {
                        self.api_error_status = Some(code);
                    }
                }
                if let Some(usage_obj) = value.pointer("/message/usage") {
                    let msg_usage = parse_claude_usage(usage_obj);
                    let msg_id = value
                        .pointer("/message/id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty());

                    let delta = match msg_id {
                        Some(id) if self.current_msg_id.as_deref() == Some(id) => {
                            let d = usage_delta(&msg_usage, &self.current_msg_usage);
                            self.current_msg_usage =
                                usage_componentwise_max(self.current_msg_usage, msg_usage);
                            d
                        }
                        Some(id) => {
                            self.current_msg_id = Some(id.to_string());
                            self.current_msg_usage = msg_usage;
                            msg_usage
                        }
                        None => {
                            self.current_msg_id = None;
                            self.current_msg_usage = TokenUsage::default();
                            msg_usage
                        }
                    };

                    if !usage_is_zero(&delta) {
                        self.emitted_usage += delta;
                        self.emitted_any_usage = true;
                        self.usage = self.emitted_usage;
                        events.push(AgentEvent::Usage(delta));
                    }
                }
                if let Some(blocks) = value
                    .pointer("/message/content")
                    .or_else(|| value.get("content"))
                    .and_then(Value::as_array)
                {
                    for block in blocks {
                        match block.get("type").and_then(Value::as_str) {
                            Some("text") => {
                                if let Some(text) = block.get("text").and_then(Value::as_str) {
                                    self.accumulated_text.push_str(text);
                                    events.push(AgentEvent::TextDelta(text.to_string()));
                                }
                            }
                            Some("tool_use") => {
                                if let Some(name) = block.get("name").and_then(Value::as_str) {
                                    let trimmed = name.trim();
                                    if !trimmed.is_empty() {
                                        let msg = format!("tool {trimmed}");
                                        let activity = truncate_activity(&msg);
                                        events.push(AgentEvent::Activity(activity));
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            "rate_limit_event" => {
                if let Some(info) = value.get("rate_limit_info") {
                    let snapshot = QuotaSnapshot {
                        status: info
                            .get("status")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown")
                            .to_string(),
                        rate_limit_type: info
                            .get("rateLimitType")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        resets_at: info.get("resetsAt").and_then(Value::as_i64),
                        five_hour: info
                            .pointer("/unifiedWindows/five_hour/utilization")
                            .and_then(Value::as_f64),
                        seven_day: info
                            .pointer("/unifiedWindows/seven_day/utilization")
                            .and_then(Value::as_f64),
                    };
                    self.quota = Some(snapshot.clone());
                    events.push(AgentEvent::Quota(snapshot));
                }
            }
            "result" => {
                self.saw_result = true;
                self.result_is_error = value
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);

                if let Some(status) = value.get("api_error_status").and_then(Value::as_u64) {
                    if let Ok(code) = u16::try_from(status) {
                        self.api_error_status = Some(code);
                    }
                }

                if let Some(text) = value.get("result").and_then(Value::as_str) {
                    self.result_text = Some(text.to_string());
                }

                if let Some(cost) = value.get("total_cost_usd").and_then(Value::as_f64) {
                    self.list_price_equivalent_usd = Some(cost);
                }

                if let Some(usage_obj) = value.get("usage") {
                    let usage = parse_claude_usage(usage_obj);
                    self.usage = usage;
                    let delta = usage_delta(&usage, &self.emitted_usage);
                    if !usage_is_zero(&delta) || !self.emitted_any_usage {
                        self.emitted_usage += delta;
                        self.emitted_any_usage = true;
                        events.push(AgentEvent::Usage(delta));
                    }
                }

                if let Some(turns) = value.get("num_turns").and_then(Value::as_u64) {
                    if let Ok(n) = u32::try_from(turns) {
                        events.push(AgentEvent::Turns(n));
                    }
                }

                if let Some(denials) = value.get("permission_denials").and_then(Value::as_array) {
                    for item in denials {
                        if let Some(tool_name) = extract_denied_tool_name(item) {
                            self.permission_denials.push(tool_name);
                        }
                        if let Some(rule) = derive_denied_tool_rule(item, self.cwd.as_deref()) {
                            if !self.denied_tool_rules.contains(&rule) {
                                self.denied_tool_rules.push(rule);
                            }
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
        let outcome = if exit.timed_out {
            Outcome::Failure(ErrorCode::Timeout)
        } else if exit.cancelled {
            Outcome::Failure(ErrorCode::Cancelled)
        } else if self
            .api_key_source
            .as_deref()
            .is_some_and(|src| src != "none")
        {
            Outcome::Failure(ErrorCode::PaidApiRequired)
        } else if !self.saw_result || self.invalid_json {
            Outcome::Failure(ErrorCode::OutputInvalid)
        } else if !self.permission_denials.is_empty() {
            Outcome::Failure(ErrorCode::PolicyDenied)
        } else if exit.code == Some(0) && !self.result_is_error {
            Outcome::Success
        } else if self.api_error_status == Some(404) {
            Outcome::Failure(ErrorCode::AdapterUnsupported)
        } else if self.api_error_status == Some(429)
            || self.quota.as_ref().is_some_and(|q| q.status != "allowed")
        {
            Outcome::Failure(ErrorCode::QuotaExhausted)
        } else if matches!(self.api_error_status, Some(401 | 403)) {
            Outcome::Failure(ErrorCode::AuthRequired)
        } else {
            Outcome::Failure(ErrorCode::Unknown)
        };

        let response_text = match self.result_text.clone() {
            Some(text) => Some(text),
            None if !self.accumulated_text.is_empty() => Some(self.accumulated_text),
            None => None,
        };

        let error_detail = if outcome.is_success() {
            None
        } else if self.invalid_json {
            Some("invalid JSON line in claude stream".to_string())
        } else if !self.saw_result && matches!(outcome, Outcome::Failure(ErrorCode::OutputInvalid))
        {
            Some("missing result event in claude stream".to_string())
        } else if outcome == Outcome::Failure(ErrorCode::PolicyDenied)
            && !self.permission_denials.is_empty()
        {
            let denied = self.permission_denials.join(", ");
            Some(format!("claude permission denied: {denied}"))
        } else {
            self.result_text.clone().or_else(|| {
                self.api_error_status
                    .map(|code| format!("api_error_status={code}"))
            })
        };

        ExecutionResult {
            agent: AgentKind::Claude,
            outcome,
            exit,
            model_reported: self.model_reported,
            external_session_id: self.external_session_id,
            permission_mode: self.permission_mode,
            response_text,
            usage: self.usage,
            quota: self.quota,
            permission_denials: self.permission_denials,
            denied_tool_rules: self.denied_tool_rules,
            list_price_equivalent_usd: self.list_price_equivalent_usd,
            duration_ms,
            stderr_tail: truncate_stderr_tail(stderr_tail),
            error_detail,
        }
    }
}

fn usage_delta(target: &TokenUsage, prev: &TokenUsage) -> TokenUsage {
    TokenUsage {
        input: target.input.saturating_sub(prev.input),
        output: target.output.saturating_sub(prev.output),
        cache_read: target.cache_read.saturating_sub(prev.cache_read),
        cache_creation: target.cache_creation.saturating_sub(prev.cache_creation),
        thinking: target.thinking.saturating_sub(prev.thinking),
        total: target.total.saturating_sub(prev.total),
    }
}

fn usage_is_zero(usage: &TokenUsage) -> bool {
    usage.input == 0
        && usage.output == 0
        && usage.cache_read == 0
        && usage.cache_creation == 0
        && usage.thinking == 0
        && usage.total == 0
}

fn usage_componentwise_max(a: TokenUsage, b: TokenUsage) -> TokenUsage {
    TokenUsage {
        input: a.input.max(b.input),
        output: a.output.max(b.output),
        cache_read: a.cache_read.max(b.cache_read),
        cache_creation: a.cache_creation.max(b.cache_creation),
        thinking: a.thinking.max(b.thinking),
        total: a.total.max(b.total),
    }
}

fn parse_claude_usage(usage_obj: &Value) -> TokenUsage {
    let input = usage_obj
        .get("input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output = usage_obj
        .get("output_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_read = usage_obj
        .get("cache_read_input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_creation = usage_obj
        .get("cache_creation_input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let thinking = usage_obj
        .pointer("/output_tokens_details/thinking_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let total = usage_obj
        .get("total_tokens")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| {
            input
                .saturating_add(output)
                .saturating_add(cache_read)
                .saturating_add(cache_creation)
        });

    TokenUsage {
        input,
        output,
        cache_read,
        cache_creation,
        thinking,
        total,
    }
}

fn extract_denied_tool_name(item: &Value) -> Option<String> {
    if let Some(name) = item.get("tool_name").and_then(Value::as_str) {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if let Some(text) = item.as_str() {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if item.is_object() {
        return Some("unknown".to_string());
    }
    None
}

fn derive_denied_tool_rule(item: &Value, cwd: Option<&Path>) -> Option<String> {
    let tool_name = item
        .get("tool_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let tool_input = item.get("tool_input");

    if tool_name.eq_ignore_ascii_case("bash") {
        let cmd = tool_input
            .and_then(|v| v.get("command"))
            .and_then(Value::as_str)?
            .trim();
        return derive_bash_rule(cmd);
    }

    if tool_name.eq_ignore_ascii_case("write") || tool_name.eq_ignore_ascii_case("edit") {
        let raw_path = tool_input
            .and_then(|v| v.get("file_path").or_else(|| v.get("path")))
            .and_then(Value::as_str)?
            .trim();
        let rel = resolve_repo_relative_path(raw_path, cwd)?;
        return Some(format!("{tool_name}({rel})"));
    }

    if tool_name.eq_ignore_ascii_case("unknown")
        || tool_name.contains('*')
        || tool_name.contains(',')
        || tool_name.contains('(')
        || tool_name.contains(')')
        || tool_name.chars().any(|c| matches!(c, '\n' | '\r' | '\0'))
        || tool_name.to_ascii_lowercase().contains("bypass")
    {
        return None;
    }

    Some(tool_name.to_string())
}

fn derive_bash_rule(cmd: &str) -> Option<String> {
    if cmd.is_empty()
        || cmd.chars().any(|c| {
            matches!(
                c,
                '\n' | '\r' | '\0' | ';' | '|' | '&' | '`' | '$' | '>' | '<'
            )
        })
        || cmd.to_ascii_lowercase().contains("bypass")
    {
        return None;
    }

    if !cmd.contains(',') && !cmd.contains('(') && !cmd.contains(')') && !cmd.contains('*') {
        return Some(format!("Bash({cmd})"));
    }

    extract_safe_bash_prefix(cmd).map(|prefix| format!("Bash({prefix}:*)"))
}

fn extract_safe_bash_prefix(cmd: &str) -> Option<String> {
    let mut parts = cmd.split_whitespace();
    let prog = parts.next()?;
    if !is_clean_bash_token(prog)
        || UNSAFE_BASH_PREFIX_PROGS
            .iter()
            .any(|u| prog.eq_ignore_ascii_case(u))
    {
        return None;
    }

    if let Some(sub) = parts.next() {
        if !sub.starts_with('-') && is_clean_bash_token(sub) {
            return Some(format!("{prog} {sub}"));
        }
    }

    Some(prog.to_string())
}

fn is_clean_bash_token(token: &str) -> bool {
    !token.is_empty()
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn resolve_repo_relative_path(raw_path: &str, cwd: Option<&Path>) -> Option<String> {
    if raw_path.is_empty()
        || raw_path.starts_with('~')
        || raw_path.contains('*')
        || raw_path.contains(',')
        || raw_path.contains('(')
        || raw_path.contains(')')
        || raw_path.chars().any(|c| matches!(c, '\n' | '\r' | '\0'))
        || raw_path.to_ascii_lowercase().contains("bypass")
    {
        return None;
    }

    let path = Path::new(raw_path);
    let parts = if path.is_absolute() {
        let base = cwd?;
        if !base.is_absolute() {
            return None;
        }
        let norm_base = normalize_lexical(base);
        let norm_path = normalize_lexical(path);
        let rel = norm_path.strip_prefix(&norm_base).ok()?;
        let mut collected = Vec::new();
        for comp in rel.components() {
            match comp {
                Component::Normal(seg) => collected.push(seg.to_str()?.to_string()),
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
            }
        }
        collected
    } else {
        let mut collected = Vec::new();
        for comp in path.components() {
            match comp {
                Component::CurDir => {}
                Component::ParentDir => {
                    collected.pop()?;
                }
                Component::Normal(seg) => collected.push(seg.to_str()?.to_string()),
                Component::RootDir | Component::Prefix(_) => return None,
            }
        }
        collected
    };

    if parts.is_empty() || parts.iter().any(|seg| seg == ".git") {
        return None;
    }

    Some(parts.join("/"))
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
