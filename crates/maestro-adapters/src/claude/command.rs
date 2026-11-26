use maestro_core::{AgentKind, ErrorCode, MaestroError, Result, SessionRegistry};

use crate::contract::{CommandSpec, Invocation};
use crate::forbidden::assert_no_forbidden;

const ALLOWED_PERMISSION_MODES: &[&str] = &["default", "acceptEdits", "plan"];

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
        args.push("--allowedTools".to_string());
        args.push(inv.allowed_tools.join(","));
    }

    if let Some(mode) = inv.permission_mode {
        if !ALLOWED_PERMISSION_MODES.contains(&mode) {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                format!("unsupported or forbidden claude permission mode '{mode}'"),
            ));
        }
        args.push("--permission-mode".to_string());
        args.push(mode.to_string());
    }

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
