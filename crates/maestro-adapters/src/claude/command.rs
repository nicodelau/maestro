use std::ffi::OsString;
use std::fs;
use std::path::{Component, Path, PathBuf};

use maestro_core::{
    normalize_lexical, AgentKind, ErrorCode, MaestroError, Result, SessionRegistry,
};

use crate::contract::{CommandSpec, Invocation};
use crate::forbidden::assert_no_forbidden;

const ALLOWED_PERMISSION_MODES: &[&str] = &["default", "plan"];
const ALLOWED_BARE_TOOLS: &[&str] = &["Read", "Grep", "Glob"];
const DISALLOWED_WRITE_TOOLS: &[&str] = &["Edit", "Write", "MultiEdit", "NotebookEdit"];

/// Canonicalizes `path` if it exists, or canonicalizes its deepest existing ancestor and
/// rejoins the remaining components; falls back to lexical normalization when no ancestor exists.
pub fn resolve_canonical_or_lexical(path: &Path) -> PathBuf {
    let norm = normalize_lexical(path);
    if let Ok(canon) = fs::canonicalize(&norm) {
        return canon;
    }
    let mut tail: Vec<OsString> = Vec::new();
    let mut cursor = norm.as_path();
    while let Some(parent) = cursor.parent() {
        if let Some(name) = cursor.file_name() {
            tail.push(name.to_os_string());
        }
        if let Ok(canon_parent) = fs::canonicalize(parent) {
            let mut out = canon_parent;
            for seg in tail.into_iter().rev() {
                out.push(seg);
            }
            return out;
        }
        cursor = parent;
    }
    norm
}

/// Converts a legacy checkpoint rule `Write(rel)` or `Edit(rel)` into `Edit(//<cwd>/<rel>)`
/// per 0004 §11.5 / F6. Other rules (including already-canonical or invalid rules) are returned
/// unchanged so downstream validation can inspect them.
pub fn convert_legacy_write_rule(rule: &str, cwd: &Path) -> String {
    let trimmed = rule.trim();
    let Some((name_raw, rest)) = trimmed.split_once('(') else {
        return rule.to_owned();
    };
    let Some(spec_raw) = rest.strip_suffix(')') else {
        return rule.to_owned();
    };
    let name = name_raw.trim();
    let spec = spec_raw.trim();
    if !(name.eq_ignore_ascii_case("write") || name.eq_ignore_ascii_case("edit")) {
        return rule.to_owned();
    }
    if spec.is_empty()
        || spec.starts_with('/')
        || spec.starts_with('~')
        || spec.contains('*')
        || spec.contains(',')
        || spec.contains('(')
        || spec.contains(')')
        || spec.chars().any(|c| matches!(c, '\n' | '\r' | '\0'))
        || spec.split('/').any(|seg| seg == "..")
        || !cwd.is_absolute()
    {
        return rule.to_owned();
    }

    let resolved = resolve_canonical_or_lexical(&cwd.join(spec));
    let Some(abs_str) = resolved.to_str() else {
        return rule.to_owned();
    };
    let Some(stripped) = abs_str.strip_prefix('/') else {
        return rule.to_owned();
    };
    if stripped.is_empty() {
        return rule.to_owned();
    }
    format!("Edit(//{stripped})")
}

pub fn validate_allowed_tool(tool: &str) -> Result<()> {
    validate_allowed_tool_for(tool, &[])
}

pub fn validate_allowed_tool_for(tool: &str, job_roots: &[PathBuf]) -> Result<()> {
    let trimmed = tool.trim();
    let deny = || {
        MaestroError::new(
            ErrorCode::PolicyDenied,
            format!("forbidden claude allowed tool '{tool}'"),
        )
    };

    if trimmed.is_empty()
        || trimmed.contains(',')
        || trimmed.contains('\n')
        || trimmed.contains('\r')
        || trimmed.contains('\0')
        || trimmed.to_ascii_lowercase().contains("bypass")
    {
        return Err(deny());
    }

    if !trimmed.contains('(') && !trimmed.contains(')') {
        if ALLOWED_BARE_TOOLS.contains(&trimmed) {
            return Ok(());
        }
        return Err(deny());
    }

    let Some((name_raw, rest)) = trimmed.split_once('(') else {
        return Err(deny());
    };
    let Some(spec_raw) = rest.strip_suffix(')') else {
        return Err(deny());
    };

    let name = name_raw.trim();
    let spec = spec_raw.trim();
    if name.is_empty()
        || name.contains('*')
        || name.chars().any(char::is_whitespace)
        || spec.is_empty()
        || spec.contains('(')
        || spec.contains(')')
    {
        return Err(deny());
    }

    let is_write_tool = name.eq_ignore_ascii_case("write")
        || name.eq_ignore_ascii_case("edit")
        || name.eq_ignore_ascii_case("multiedit")
        || name.eq_ignore_ascii_case("notebookedit");

    if is_write_tool {
        if spec.contains('*')
            || spec.starts_with('~')
            || spec.split('/').any(|seg| seg == ".." || seg == ".git")
        {
            return Err(deny());
        }

        if let Some(after_double) = spec.strip_prefix("//") {
            // Per 0004 §11.5 / F6: only `Edit(//<canonical-path-inside-job-root>)` is allowed.
            if !name.eq_ignore_ascii_case("edit")
                || after_double.is_empty()
                || after_double.starts_with('/')
                || job_roots.is_empty()
            {
                return Err(deny());
            }
            let candidate = PathBuf::from(format!("/{after_double}"));
            let resolved_candidate = resolve_canonical_or_lexical(&candidate);
            if resolved_candidate
                .components()
                .any(|c| matches!(c, Component::Normal(s) if s == ".git"))
            {
                return Err(deny());
            }
            let within_job = job_roots.iter().any(|root| {
                let resolved_root = resolve_canonical_or_lexical(root);
                resolved_candidate.starts_with(&resolved_root)
                    && resolved_candidate != resolved_root
            });
            if !within_job {
                return Err(deny());
            }
            return Ok(());
        }

        if spec.starts_with('/') {
            return Err(deny());
        }
        return Ok(());
    }

    if let Some(prefix) = spec.strip_suffix(":*") {
        let prefix_trimmed = prefix.trim();
        if prefix_trimmed.is_empty() || prefix_trimmed.contains('*') {
            return Err(deny());
        }
    } else if spec.contains('*') {
        return Err(deny());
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

    let cwd_resolved = resolve_canonical_or_lexical(inv.cwd);

    let mut job_roots: Vec<PathBuf> = inv
        .repos
        .iter()
        .filter(|r| r.in_job)
        .map(|r| resolve_canonical_or_lexical(&r.path))
        .collect();
    if job_roots.is_empty() {
        job_roots.push(cwd_resolved.clone());
    } else if !job_roots.iter().any(|r| r == &cwd_resolved) {
        job_roots.insert(0, cwd_resolved.clone());
    }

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

    let mut disallowed: Vec<String> = Vec::new();
    for repo in inv.repos {
        let repo_resolved = resolve_canonical_or_lexical(&repo.path);
        if repo.in_job {
            if repo_resolved != cwd_resolved {
                args.push("--add-dir".to_string());
                args.push(repo_resolved.to_string_lossy().into_owned());
            }
        } else {
            let raw = repo_resolved.to_string_lossy();
            let stripped = raw.trim_start_matches('/').trim_end_matches('/');
            if !stripped.is_empty() {
                for tool in DISALLOWED_WRITE_TOOLS {
                    disallowed.push(format!("{tool}(//{stripped}/**)"));
                }
            }
        }
    }

    if !inv.allowed_tools.is_empty() {
        for tool in inv.allowed_tools {
            validate_allowed_tool_for(tool, &job_roots)?;
        }
        args.push("--allowedTools".to_string());
        args.push(inv.allowed_tools.join(","));
    }

    if !disallowed.is_empty() {
        args.push("--disallowedTools".to_string());
        args.extend(disallowed);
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
