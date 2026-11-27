use maestro_core::{AgentKind, ErrorCode, MaestroError, Result, SessionRegistry};

use crate::claude::command::resolve_canonical_or_lexical;
use crate::contract::{CommandSpec, Invocation};
use crate::forbidden::assert_no_forbidden;

pub fn build_agy_command(
    inv: &Invocation<'_>,
    sessions: &dyn SessionRegistry,
) -> Result<CommandSpec> {
    if inv.prompt.trim_start().starts_with("/model") {
        return Err(MaestroError::new(
            ErrorCode::PolicyDenied,
            "agy prompt starting with '/model' is forbidden",
        ));
    }

    let mut args = vec![
        "-p".to_string(),
        inv.prompt.to_string(),
        "--output-format".to_string(),
        "stream-json".to_string(),
        "--model".to_string(),
        inv.model_slug.to_string(),
        "--print-timeout".to_string(),
        format!("{}s", inv.timeout.as_secs().max(1)),
    ];

    if let Some(conversation_id) = inv.resume {
        let recorded = sessions.is_recorded(AgentKind::Agy, conversation_id)?;
        if !recorded {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                format!("agy conversation '{conversation_id}' is not recorded in SessionRegistry"),
            ));
        }
        args.push("--conversation".to_string());
        args.push(conversation_id.to_string());
    }

    let cwd_resolved = resolve_canonical_or_lexical(inv.cwd);
    for repo in inv.repos {
        if repo.in_job {
            let repo_resolved = resolve_canonical_or_lexical(&repo.path);
            if repo_resolved != cwd_resolved {
                args.push("--add-dir".to_string());
                args.push(repo_resolved.to_string_lossy().into_owned());
            }
        }
    }

    let spec = CommandSpec {
        program: "agy".to_string(),
        args,
        stdin: None,
        cwd: inv.cwd.to_path_buf(),
        prompt_arg_index: Some(1),
        hard_timeout: inv.timeout,
    };

    assert_no_forbidden(AgentKind::Agy, &spec)?;
    Ok(spec)
}
