use maestro_core::{AgentKind, ErrorCode, MaestroError, Result, SessionRegistry};

use crate::contract::{CommandSpec, Invocation};
use crate::forbidden::assert_no_forbidden;

const ALLOWED_PERMISSION_MODES: &[&str] = &["default", "plan"];

fn validate_allowed_tool(tool: &str) -> Result<()> {
    let trimmed = tool.trim();
    let is_forbidden = trimmed.is_empty()
        || trimmed == "*"
        || trimmed.eq_ignore_ascii_case("bash")
        || trimmed.to_ascii_lowercase().contains("bypass")
        || trimmed
            .strip_prefix("Bash(")
            .and_then(|s| s.strip_suffix(')'))
            .is_some_and(|inner| {
                let inner = inner.trim();
                inner.is_empty() || inner == "*" || inner == ":*"
            });

    if is_forbidden {
        return Err(MaestroError::new(
            ErrorCode::PolicyDenied,
            format!("forbidden claude allowed tool '{tool}'"),
        ));
    }
    Ok(())
}

pub fn build_claude_command(
    inv: &Invocation<'_>,
    sessions: &dyn SessionRegistry,
) -> Result<CommandSpec> {
    let mcp_path = inv.mcp_config.ok_or_else(|| {
        MaestroError::new(
            ErrorCode::PolicyDenied,
            "claude invocation requires an explicit mcp_config path",
        )
    })?;

    let mut args = vec![
        "-p".to_string(),
        "--output-format".to_string(),
        "stream-json".to_string(),
        "--verbose".to_string(),
        "--model".to_string(),
        inv.model_slug.to_string(),
    ];

    if let Some(max_turns) = inv.max_turns {
        if max_turns == 0 {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                "claude max_turns must be at least 1",
            ));
        }
        args.push("--max-turns".to_string());
        args.push(max_turns.to_string());
    }

    args.push("--strict-mcp-config".to_string());
    args.push("--mcp-config".to_string());
    args.push(mcp_path.to_string_lossy().into_owned());

    if let Some(resume_id) = inv.resume {
        let recorded = sessions.is_recorded(AgentKind::Claude, resume_id)?;
        if !recorded {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                format!("claude session '{resume_id}' is not recorded in SessionRegistry"),
            ));
        }
        args.push("--resume".to_string());
        args.push(resume_id.to_string());
    }

    if !inv.allowed_tools.is_empty() {
        for tool in inv.allowed_tools {
            validate_allowed_tool(tool)?;
        }
        args.push("--allowedTools".to_string());
        args.push(inv.allowed_tools.join(","));
    }

    let mode = inv.permission_mode.unwrap_or("default");
    if !ALLOWED_PERMISSION_MODES.contains(&mode) {
        return Err(MaestroError::new(
            ErrorCode::PolicyDenied,
            format!("unsupported or forbidden claude permission mode '{mode}'"),
        ));
    }
    args.push("--permission-mode".to_string());
    args.push(mode.to_string());

    let spec = CommandSpec {
        program: "claude".to_string(),
        args,
        stdin: Some(inv.prompt.to_string()),
        cwd: inv.cwd.to_path_buf(),
        prompt_arg_index: None,
        hard_timeout: inv.timeout,
    };

    assert_no_forbidden(AgentKind::Claude, &spec)?;
    Ok(spec)
}
