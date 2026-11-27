use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use maestro_adapters::CommandSpec;
use maestro_core::{ErrorCode, MaestroError, ProfileGuard, Result};

use crate::exec::inputs::substitute_vars;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCommandSegment {
    pub program: String,
    pub args: Vec<String>,
    pub literal_args: bool,
}

impl ParsedCommandSegment {
    /// Validates and wraps a pre-split argv list without re-splitting or variable interpolation.
    pub fn from_argv(
        argv: &[String],
        guard: &ProfileGuard,
    ) -> std::result::Result<Self, (ErrorCode, String)> {
        guard
            .check_argv(argv)
            .map_err(|err| (err.code, err.message))?;
        Ok(Self {
            program: argv[0].clone(),
            args: argv[1..].to_vec(),
            literal_args: true,
        })
    }
}

/// Splits a `run:` string on unquoted `&&` while rejecting forbidden shell metacharacters,
/// then parses each segment with `shlex`.
pub fn parse_run_command(
    raw: &str,
    guard: &ProfileGuard,
) -> std::result::Result<Vec<ParsedCommandSegment>, (ErrorCode, String)> {
    if raw.contains('\n') || raw.contains('\r') {
        return Err((
            ErrorCode::PolicyDenied,
            "newlines are not allowed in run commands".to_owned(),
        ));
    }

    let raw_segments = split_and_check_metachars(raw)?;
    let mut parsed = Vec::with_capacity(raw_segments.len());

    for seg in raw_segments {
        let trimmed = seg.trim();
        if trimmed.is_empty() {
            return Err((
                ErrorCode::WorkflowInvalid,
                "empty command segment around '&&'".to_owned(),
            ));
        }

        let Some(tokens) = shlex::split(trimmed) else {
            return Err((
                ErrorCode::WorkflowInvalid,
                format!("unparseable shell quoting in '{trimmed}'"),
            ));
        };

        let Some(first) = tokens.first() else {
            return Err((
                ErrorCode::WorkflowInvalid,
                "empty command segment".to_owned(),
            ));
        };

        if first.contains("${") {
            return Err((
                ErrorCode::PolicyDenied,
                format!("variable interpolation is not allowed in binary token '{first}'"),
            ));
        }

        if first.contains('/') || first.contains('\\') || first == "." || first == ".." {
            return Err((
                ErrorCode::PolicyDenied,
                format!("binary '{first}' must be a simple name without path separators"),
            ));
        }

        if let Err(err) = guard.check_binary(first) {
            return Err((err.code, err.message));
        }

        parsed.push(ParsedCommandSegment {
            program: first.clone(),
            args: tokens[1..].to_vec(),
            literal_args: false,
        });
    }

    if parsed.is_empty() {
        return Err((
            ErrorCode::WorkflowInvalid,
            "run command must not be empty".to_owned(),
        ));
    }

    Ok(parsed)
}

fn split_and_check_metachars(raw: &str) -> std::result::Result<Vec<String>, (ErrorCode, String)> {
    let mut segments = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;

    while i < chars.len() {
        let ch = chars[i];
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            current.push(ch);
            i += 1;
            continue;
        }

        if in_double {
            match ch {
                '\\' if i + 1 < chars.len() => {
                    current.push(ch);
                    current.push(chars[i + 1]);
                    i += 2;
                    continue;
                }
                '"' => {
                    in_double = false;
                    current.push(ch);
                    i += 1;
                }
                '`' => {
                    return Err((
                        ErrorCode::PolicyDenied,
                        "backtick command substitution is not allowed".to_owned(),
                    ));
                }
                '$' if i + 1 < chars.len() && chars[i + 1] == '(' => {
                    return Err((
                        ErrorCode::PolicyDenied,
                        "subshell '$(' is not allowed".to_owned(),
                    ));
                }
                _ => {
                    current.push(ch);
                    i += 1;
                }
            }
            continue;
        }

        match ch {
            '\\' if i + 1 < chars.len() => {
                current.push(ch);
                current.push(chars[i + 1]);
                i += 2;
            }
            '\'' => {
                in_single = true;
                current.push(ch);
                i += 1;
            }
            '"' => {
                in_double = true;
                current.push(ch);
                i += 1;
            }
            '|' | ';' | '>' | '<' | '`' => {
                return Err((
                    ErrorCode::PolicyDenied,
                    format!("forbidden shell metacharacter '{ch}' in run command"),
                ));
            }
            '$' if i + 1 < chars.len() && chars[i + 1] == '(' => {
                return Err((
                    ErrorCode::PolicyDenied,
                    "subshell '$(' is not allowed in run command".to_owned(),
                ));
            }
            '&' => {
                if i + 1 < chars.len() && chars[i + 1] == '&' {
                    if i + 2 < chars.len() && chars[i + 2] == '&' {
                        return Err((
                            ErrorCode::PolicyDenied,
                            "forbidden '&&&' in run command".to_owned(),
                        ));
                    }
                    segments.push(std::mem::take(&mut current));
                    i += 2;
                } else {
                    return Err((
                        ErrorCode::PolicyDenied,
                        "background '&' is not allowed in run command".to_owned(),
                    ));
                }
            }
            _ => {
                current.push(ch);
                i += 1;
            }
        }
    }

    segments.push(current);
    Ok(segments)
}

/// Resolves a simple binary name using only absolute `PATH` directories outside `repo_root`.
pub fn resolve_binary_in_path(program: &str, path_env: &str, repo_root: &Path) -> Result<PathBuf> {
    if program.is_empty()
        || program.contains('/')
        || program.contains('\\')
        || program.eq_ignore_ascii_case("tmux")
    {
        return Err(MaestroError::new(
            ErrorCode::PolicyDenied,
            format!("binary '{program}' is not allowed"),
        ));
    }

    let canon_repo = fs::canonicalize(repo_root).unwrap_or_else(|_| normalize_lexical(repo_root));

    for entry in path_env.split(':') {
        if entry.is_empty() {
            continue;
        }
        let dir = Path::new(entry);
        if !dir.is_absolute() {
            continue;
        }
        let resolved_dir = fs::canonicalize(dir).unwrap_or_else(|_| normalize_lexical(dir));
        if resolved_dir.starts_with(&canon_repo) {
            continue;
        }
        let candidate = dir.join(program);
        if candidate.is_file() {
            if let Ok(meta) = fs::metadata(&candidate) {
                if meta.permissions().mode() & 0o111 != 0 {
                    return Ok(candidate);
                }
            }
        }
    }

    Err(MaestroError::new(
        ErrorCode::PolicyDenied,
        format!("binary '{program}' not found in safe absolute PATH outside repo"),
    ))
}

/// Checks that any path-like argument (containing `/`, `~`, `.`, or `..`) normalizes inside `repo_root`.
pub fn check_arg_path_in_repo(arg: &str, repo_root: &Path, home: Option<&Path>) -> Result<()> {
    for part in arg.split('=') {
        check_token_path_in_repo(part, repo_root, home)?;
    }
    Ok(())
}

fn check_token_path_in_repo(token: &str, repo_root: &Path, home: Option<&Path>) -> Result<()> {
    if let Some(after_dash) = token.strip_prefix('-') {
        if !after_dash.starts_with('-') {
            let mut chars = after_dash.chars();
            if chars.next().is_some() {
                let rest = chars.as_str();
                if is_path_like(rest) {
                    ensure_within_repo(rest, repo_root, home)?;
                }
            }
        }
    }

    if is_path_like(token) {
        ensure_within_repo(token, repo_root, home)?;
    }

    Ok(())
}

fn is_path_like(s: &str) -> bool {
    s == "." || s == ".." || s == "~" || s.contains('/') || s.contains('~')
}

fn ensure_within_repo(raw: &str, repo_root: &Path, home: Option<&Path>) -> Result<()> {
    let expanded = expand_tilde(raw, home);
    let joined = if expanded.is_absolute() {
        expanded
    } else {
        repo_root.join(expanded)
    };
    let canon_repo = fs::canonicalize(repo_root).unwrap_or_else(|_| normalize_lexical(repo_root));
    let resolved = resolve_with_existing_ancestor(&joined);

    if resolved.starts_with(&canon_repo) {
        Ok(())
    } else {
        Err(MaestroError::new(
            ErrorCode::PolicyDenied,
            format!("argument path '{raw}' resolves outside repo root"),
        ))
    }
}

fn expand_tilde(raw: &str, home: Option<&Path>) -> PathBuf {
    if raw == "~" {
        return home.map_or_else(|| PathBuf::from("/nonexistent-home"), Path::to_path_buf);
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return home.map_or_else(
            || PathBuf::from("/nonexistent-home").join(rest),
            |h| h.join(rest),
        );
    }
    if let Some(rest) = raw.strip_prefix('~') {
        return PathBuf::from("/nonexistent-home").join(rest);
    }
    PathBuf::from(raw)
}

pub(crate) fn resolve_with_existing_ancestor(path: &Path) -> PathBuf {
    let norm = normalize_lexical(path);
    let mut cur = norm.as_path();
    let mut tail = Vec::new();
    while !cur.exists() {
        let Some(name) = cur.file_name() else {
            return norm;
        };
        tail.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            return norm;
        };
        cur = parent;
    }
    let mut base = fs::canonicalize(cur).unwrap_or_else(|_| cur.to_path_buf());
    for part in tail.into_iter().rev() {
        base.push(part);
    }
    base
}

pub(crate) fn normalize_lexical(path: &Path) -> PathBuf {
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

pub fn build_segment_spec(
    segment: &ParsedCommandSegment,
    vars: &BTreeMap<String, String>,
    repo_root: &Path,
    path_env: &str,
    home: Option<&Path>,
    timeout: Duration,
) -> Result<CommandSpec> {
    let resolved_bin = resolve_binary_in_path(&segment.program, path_env, repo_root)?;
    let mut args = Vec::with_capacity(segment.args.len());
    for raw_arg in &segment.args {
        let arg = if segment.literal_args {
            raw_arg.clone()
        } else {
            substitute_vars(raw_arg, vars)?
        };
        check_arg_path_in_repo(&arg, repo_root, home)?;
        args.push(arg);
    }

    Ok(CommandSpec {
        program: resolved_bin.to_string_lossy().into_owned(),
        args,
        stdin: None,
        cwd: repo_root.to_path_buf(),
        prompt_arg_index: None,
        hard_timeout: timeout,
    })
}
