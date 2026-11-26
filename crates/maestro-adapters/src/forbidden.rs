use std::path::Path;

use maestro_core::{AgentKind, ErrorCode, MaestroError, Result};

use crate::contract::CommandSpec;

const ALWAYS_FORBIDDEN_FLAGS: &[&str] = &[
    "-c",
    "--continue",
    "--dangerously-skip-permissions",
    "--yolo",
];

const AGY_FORBIDDEN_FLAGS: &[&str] = &["--effort", "--mode"];

pub fn assert_no_forbidden(agent: AgentKind, spec: &CommandSpec) -> Result<()> {
    let basename = Path::new(&spec.program)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&spec.program);
    if basename == "tmux" {
        return Err(MaestroError::new(
            ErrorCode::PolicyDenied,
            "tmux is strictly forbidden as an adapter program",
        ));
    }

    for (idx, arg) in spec.args.iter().enumerate() {
        if spec.prompt_arg_index == Some(idx) {
            continue;
        }
        if is_forbidden_arg(agent, arg) {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                format!("forbidden flag or token '{arg}' for agent {agent}"),
            ));
        }
    }

    Ok(())
}

fn is_forbidden_arg(agent: AgentKind, arg: &str) -> bool {
    if arg == "bypassPermissions" || arg.ends_with("=bypassPermissions") {
        return true;
    }

    for flag in ALWAYS_FORBIDDEN_FLAGS {
        if matches_flag(arg, flag) {
            return true;
        }
    }

    if agent == AgentKind::Agy {
        for flag in AGY_FORBIDDEN_FLAGS {
            if matches_flag(arg, flag) {
                return true;
            }
        }
    }

    false
}

fn matches_flag(arg: &str, flag: &str) -> bool {
    arg == flag || (flag.starts_with("--") && arg.starts_with(&format!("{flag}=")))
}
