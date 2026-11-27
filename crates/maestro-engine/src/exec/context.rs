use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use maestro_core::{sha256_hex, ErrorCode, MaestroError, Result};
use tokio::process::Command;

use crate::context_ref::{resolve_context_ref, ContextRef};
use crate::exec::artifacts::CheckpointContextItem;
use crate::model::{InputSpec, Role};

pub const ITEM_MAX_BYTES: usize = 32 * 1024;
pub const TOTAL_CONTEXT_MAX_BYTES: usize = 128 * 1024;

pub fn role_template(role: Role) -> &'static str {
    match role {
        Role::Spec => include_str!("../prompts/spec.md"),
        Role::Review => include_str!("../prompts/review.md"),
        Role::Implement => include_str!("../prompts/implement.md"),
        Role::FanoutWorker => include_str!("../prompts/implement.md"),
        Role::Summarize => include_str!("../prompts/summarize.md"),
        Role::Classify => include_str!("../prompts/classify.md"),
        Role::CommitMsg => include_str!("../prompts/commit-msg.md"),
    }
}

pub fn role_slug(role: Role) -> &'static str {
    match role {
        Role::Spec => "spec",
        Role::Review => "review",
        Role::Implement => "implement",
        Role::FanoutWorker => "fanout-worker",
        Role::Summarize => "summarize",
        Role::Classify => "classify",
        Role::CommitMsg => "commit-msg",
    }
}

pub fn prompt_version(role: Role) -> String {
    format!("sha256:{}", sha256_hex(role_template(role)))
}

pub struct ContextBundle {
    pub prompt: String,
    pub prompt_version: String,
    pub items: Vec<CheckpointContextItem>,
    pub warnings: Vec<String>,
}

pub struct ContextRequest<'a> {
    pub role: Role,
    pub skill: Option<&'a str>,
    pub refs: &'a [String],
    pub extra_refs: &'a [String],
    pub prior_outputs: &'a HashSet<String>,
    pub expanded_outputs: &'a BTreeMap<String, Vec<String>>,
    pub input_specs: &'a BTreeMap<String, InputSpec>,
    pub resolved_inputs: &'a BTreeMap<String, String>,
    pub repo_root: &'a Path,
    pub job_dir: &'a Path,
    pub last_run_failure: Option<&'a str>,
    pub job_repos: &'a [(String, PathBuf)],
}

pub async fn build_context_bundle(req: ContextRequest<'_>) -> Result<ContextBundle> {
    let template = role_template(req.role);
    let version = prompt_version(req.role);

    let mut prompt = String::from(template.trim_end());
    if let Some(skill) = req.skill {
        prompt.push_str("\n\nskill: ");
        prompt.push_str(skill);
    }

    if !req.job_repos.is_empty() {
        prompt.push_str("\n\n--- Repos del job ---\n");
        for (name, path) in req.job_repos {
            let (branch, head) = git_branch_and_head(path).await;
            prompt.push_str(&format!("- {name} | branch: {branch} | head: {head}\n"));
        }
        prompt.push_str("Nombrá archivos como <repo>:<ruta/relativa>.");
        if matches!(req.role, Role::Implement | Role::FanoutWorker) {
            prompt.push_str(" Trabajá solo en los repos del job; no toques otros repos.");
        }
    }

    let mut raw_refs: Vec<&str> = req.refs.iter().map(String::as_str).collect();
    for extra in req.extra_refs {
        if !raw_refs.contains(&extra.as_str()) {
            raw_refs.push(extra.as_str());
        }
    }

    let mut all_refs: Vec<String> = Vec::with_capacity(raw_refs.len());
    for raw_ref in raw_refs {
        if let Some(concrete) = req.expanded_outputs.get(raw_ref) {
            for item_name in concrete {
                if !all_refs.contains(item_name) {
                    all_refs.push(item_name.clone());
                }
            }
        } else if !all_refs.iter().any(|existing| existing == raw_ref) {
            all_refs.push(raw_ref.to_owned());
        }
    }

    let mut items = Vec::with_capacity(all_refs.len());
    let mut warnings = Vec::new();
    let mut total_context_bytes: usize = 0;

    for raw_ref in &all_refs {
        let resolved_ref = resolve_context_ref(raw_ref, req.prior_outputs, req.input_specs)
            .ok_or_else(|| {
                MaestroError::new(
                    ErrorCode::WorkflowInvalid,
                    format!("unknown context reference '{raw_ref}'"),
                )
            })?;

        let raw_content = resolve_item_content(&resolved_ref, &req).await?;
        let (capped, truncated_bytes) = cap_item(&raw_content, ITEM_MAX_BYTES);
        if let Some(n) = truncated_bytes {
            warnings.push(format!(
                "context item '{raw_ref}' truncated by {n} bytes (cap {ITEM_MAX_BYTES} bytes)"
            ));
        }

        total_context_bytes = total_context_bytes.saturating_add(capped.len());
        if total_context_bytes > TOTAL_CONTEXT_MAX_BYTES {
            return Err(MaestroError::new(
                ErrorCode::BudgetExceeded,
                format!(
                    "total context size ({total_context_bytes} bytes) exceeds 128 KiB cap ({TOTAL_CONTEXT_MAX_BYTES} bytes)"
                ),
            ));
        }

        let sha = sha256_hex(&capped);
        let bytes = u64::try_from(capped.len()).unwrap_or(u64::MAX);
        items.push(CheckpointContextItem {
            item_ref: raw_ref.clone(),
            sha256: sha,
            bytes,
        });

        prompt.push_str("\n\n--- context: ");
        prompt.push_str(raw_ref);
        prompt.push_str(" ---\n");
        prompt.push_str(&capped);
    }

    Ok(ContextBundle {
        prompt,
        prompt_version: version,
        items,
        warnings,
    })
}

async fn git_branch_and_head(repo_root: &Path) -> (String, String) {
    let branch = match Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(repo_root)
        .output()
        .await
    {
        Ok(out) if out.status.success() => {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if s.is_empty() {
                "-".to_owned()
            } else {
                s
            }
        }
        _ => "-".to_owned(),
    };
    let head = match Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .current_dir(repo_root)
        .output()
        .await
    {
        Ok(out) if out.status.success() => {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if s.is_empty() {
                "-".to_owned()
            } else {
                s
            }
        }
        _ => "-".to_owned(),
    };
    (branch, head)
}

async fn resolve_item_content(cref: &ContextRef, req: &ContextRequest<'_>) -> Result<String> {
    match cref {
        ContextRef::Artifact(name) => {
            let path = req.job_dir.join(name);
            fs::read_to_string(&path).map_err(|err| {
                MaestroError::new(
                    ErrorCode::OutputInvalid,
                    format!("failed to read artifact '{name}': {err}"),
                )
            })
        }
        ContextRef::Input(key) => Ok(req.resolved_inputs.get(key).cloned().unwrap_or_default()),
        ContextRef::Repo(rel_path) => read_repo_file(req.repo_root, rel_path),
        ContextRef::Diff => run_git_diff(req.repo_root).await,
        ContextRef::TestFailuresTrim(n) => {
            let text = req.last_run_failure.unwrap_or("");
            let trimmed: Vec<&str> = text.lines().take(*n as usize).collect();
            Ok(trimmed.join("\n"))
        }
        ContextRef::ConflictDiff
        | ContextRef::Contracts
        | ContextRef::Subtask(_)
        | ContextRef::Files(_) => Err(MaestroError::new(
            ErrorCode::AdapterUnsupported,
            "fanout context builtins are not supported in Phase 2",
        )),
    }
}

pub fn read_repo_file(repo_root: &Path, rel_path: &str) -> Result<String> {
    let rel = Path::new(rel_path);
    if rel.is_absolute() {
        return Err(MaestroError::new(
            ErrorCode::PolicyDenied,
            format!("repo: path '{rel_path}' must be relative"),
        ));
    }

    for comp in rel.components() {
        match comp {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(MaestroError::new(
                    ErrorCode::PolicyDenied,
                    format!("repo: path '{rel_path}' traverses outside repo"),
                ));
            }
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s == ".git" || is_sensitive_filename(&s) {
                    return Err(MaestroError::new(
                        ErrorCode::PolicyDenied,
                        format!("repo: path '{rel_path}' is blocked by security policy"),
                    ));
                }
            }
            Component::CurDir => {}
        }
    }

    let canon_repo = fs::canonicalize(repo_root).map_err(|err| {
        MaestroError::new(
            ErrorCode::PolicyDenied,
            format!("failed to canonicalize repo root: {err}"),
        )
    })?;

    let target = canon_repo.join(rel);
    let canon_target = fs::canonicalize(&target).map_err(|err| {
        MaestroError::new(
            ErrorCode::OutputInvalid,
            format!("failed to resolve repo:{rel_path}: {err}"),
        )
    })?;

    if !canon_target.starts_with(&canon_repo) {
        return Err(MaestroError::new(
            ErrorCode::PolicyDenied,
            format!("repo: path '{rel_path}' resolves outside repo root"),
        ));
    }

    for comp in canon_target
        .strip_prefix(&canon_repo)
        .unwrap_or(&canon_target)
        .components()
    {
        if let Component::Normal(seg) = comp {
            let s = seg.to_string_lossy();
            if s == ".git" || is_sensitive_filename(&s) {
                return Err(MaestroError::new(
                    ErrorCode::PolicyDenied,
                    format!("repo: path '{rel_path}' resolves to a sensitive file"),
                ));
            }
        }
    }

    fs::read_to_string(&canon_target).map_err(|err| {
        MaestroError::new(
            ErrorCode::OutputInvalid,
            format!("failed to read repo:{rel_path}: {err}"),
        )
    })
}

fn is_sensitive_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with(".env")
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
        || lower.starts_with("id_")
        || lower.contains("secret")
}

async fn run_git_diff(repo_root: &Path) -> Result<String> {
    let output = Command::new("git")
        .args(["diff", "--no-color", "HEAD"])
        .current_dir(repo_root)
        .output()
        .await
        .map_err(|err| {
            MaestroError::new(ErrorCode::Unknown, format!("failed to run git diff: {err}"))
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(MaestroError::new(
            ErrorCode::Unknown,
            format!("git diff failed: {}", stderr.trim()),
        ));
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn cap_item(raw: &str, max_bytes: usize) -> (String, Option<usize>) {
    if raw.len() <= max_bytes {
        return (raw.to_owned(), None);
    }
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    let truncated = raw.len() - end;
    let mut out = raw[..end].to_owned();
    out.push_str(&format!("\n[truncado {truncated} bytes]"));
    (out, Some(truncated))
}
