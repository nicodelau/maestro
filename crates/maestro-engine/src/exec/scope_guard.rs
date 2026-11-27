use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use maestro_core::{normalize_lexical, sha256_hex, ErrorCode, MaestroError, RepoMount, Result};
use tokio::process::Command;

#[derive(Debug, Clone, Default)]
pub struct ScopeSnapshot {
    entries: Vec<(String, PathBuf, String)>,
}

/// Computes a deterministic fingerprint of a git repository's HEAD and working-tree status
/// (`HEAD` + `git status --porcelain=v1 -z --untracked-files=all`) per 0004 §11.5 / F1.
pub async fn fingerprint_repo(path: &Path) -> Result<String> {
    let head_out = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(path)
        .output()
        .await
        .map_err(|err| {
            MaestroError::new(
                ErrorCode::Unknown,
                format!("scope guard failed to run git rev-parse: {err}"),
            )
        })?;
    let head = if head_out.status.success() {
        String::from_utf8_lossy(&head_out.stdout).trim().to_owned()
    } else {
        "<UNBORN>".to_owned()
    };

    let status_out = Command::new("git")
        .args(["status", "--porcelain=v1", "-z", "--untracked-files=all"])
        .current_dir(path)
        .output()
        .await
        .map_err(|err| {
            MaestroError::new(
                ErrorCode::Unknown,
                format!("scope guard failed to run git status: {err}"),
            )
        })?;
    if !status_out.status.success() {
        let stderr = String::from_utf8_lossy(&status_out.stderr);
        return Err(MaestroError::new(
            ErrorCode::Unknown,
            format!("scope guard git status failed: {}", stderr.trim()),
        ));
    }

    let mut material = format!("HEAD:{head}\nSTATUS:");
    for byte in &status_out.stdout {
        let _ = write!(&mut material, "{byte:02x}");
    }
    Ok(sha256_hex(&material))
}

/// Captures fingerprints for all project repos that are NOT in the job and NOT locked by
/// another live job (0004 F1 — avoids false positives from concurrent jobs).
pub async fn capture_scope_snapshot(
    mounts: &[RepoMount],
    locked_other_repos: &HashSet<PathBuf>,
) -> ScopeSnapshot {
    let mut entries = Vec::new();
    for mount in mounts {
        if mount.in_job {
            continue;
        }
        let canon =
            fs::canonicalize(&mount.path).unwrap_or_else(|_| normalize_lexical(&mount.path));
        if locked_other_repos.contains(&canon) || locked_other_repos.contains(&mount.path) {
            continue;
        }
        if let Ok(fp) = fingerprint_repo(&canon).await {
            entries.push((mount.name.clone(), canon, fp));
        }
    }
    ScopeSnapshot { entries }
}

/// Verifies every repo captured in `before`; returns the first repo name whose fingerprint changed.
pub async fn verify_scope_snapshot(before: &ScopeSnapshot) -> Option<String> {
    for (name, path, fp_before) in &before.entries {
        let fp_after = fingerprint_repo(path).await;
        if fp_after.ok().as_deref() != Some(fp_before.as_str()) {
            return Some(name.clone());
        }
    }
    None
}
