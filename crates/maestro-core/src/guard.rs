use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::config::{Allowlist, ProjectConfig};
use crate::error::{ErrorCode, MaestroError, Result};
use crate::profile::Profile;

#[derive(Debug, Clone)]
pub struct ProfileGuard {
    profile: Profile,
    allowlist: Allowlist,
    home_dir: Option<PathBuf>,
    base_dir: Option<PathBuf>,
}

impl ProfileGuard {
    pub fn new(profile: Profile, allowlist: Allowlist) -> Result<Self> {
        if allowlist.profile != profile {
            return Err(MaestroError::new(
                ErrorCode::ProfileMismatch,
                format!(
                    "allowlist profile '{}' does not match active profile '{profile}'",
                    allowlist.profile
                ),
            ));
        }
        let home_dir = std::env::var_os("HOME").map(PathBuf::from);
        Ok(Self {
            profile,
            allowlist,
            home_dir,
            base_dir: None,
        })
    }

    pub fn with_home(mut self, home: impl Into<PathBuf>) -> Self {
        self.home_dir = Some(home.into());
        self
    }

    pub fn with_base_dir(mut self, base: impl Into<PathBuf>) -> Self {
        self.base_dir = Some(base.into());
        self
    }

    pub fn profile(&self) -> Profile {
        self.profile
    }

    pub fn allowlist(&self) -> &Allowlist {
        &self.allowlist
    }

    pub fn home_dir(&self) -> Option<&Path> {
        self.home_dir.as_deref()
    }

    pub fn check_project(&self, p: &ProjectConfig) -> Result<()> {
        if p.profile != self.profile {
            return Err(MaestroError::new(
                ErrorCode::ProfileMismatch,
                format!(
                    "project '{}' has profile '{}', expected '{}'",
                    p.id, p.profile, self.profile
                ),
            ));
        }

        let repos = p.repos();
        if repos.is_empty() {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("project '{}' must define at least one repo", p.id),
            ));
        }

        let canon_home = self
            .home_dir
            .as_deref()
            .map(|h| fs::canonicalize(h).unwrap_or_else(|_| normalize_lexical(h)));

        let mut seen_lex: Vec<(String, PathBuf)> = Vec::with_capacity(repos.len());
        let mut seen_canon: Vec<(String, PathBuf)> = Vec::with_capacity(repos.len());

        for repo in &repos {
            let repo_expanded = expand_tilde(&repo.path, self.home_dir.as_deref());
            let repo_norm = normalize_lexical(&repo_expanded);

            if is_sensitive_repo_path(&repo_norm, self.home_dir.as_deref()) {
                return Err(MaestroError::new(
                    ErrorCode::PolicyDenied,
                    format!(
                        "project '{}' repo '{}' ({}) apunta a un directorio sensible y está bloqueado por política",
                        p.id, repo.name, repo.path
                    ),
                ));
            }

            let repo_canon = fs::canonicalize(&repo_expanded).ok();
            if let Some(ref canon) = repo_canon {
                if is_sensitive_repo_path(canon, canon_home.as_deref().or(self.home_dir.as_deref()))
                {
                    return Err(MaestroError::new(
                        ErrorCode::PolicyDenied,
                        format!(
                            "project '{}' repo '{}' ({}) resuelve a un directorio sensible y está bloqueado por política",
                            p.id, repo.name, repo.path
                        ),
                    ));
                }
            }

            let repo_str = repo_norm.to_string_lossy();
            let repo_allowed = self.allowlist.repos.iter().any(|pattern| {
                if pattern.trim().is_empty() {
                    return false;
                }
                let pat_norm = normalize_lexical(&expand_tilde(pattern, self.home_dir.as_deref()));
                let pat_str = pat_norm.to_string_lossy();
                glob_match(&pat_str, &repo_str)
            });
            if !repo_allowed {
                return Err(MaestroError::new(
                    ErrorCode::PolicyDenied,
                    format!(
                        "project '{}' repo '{}' ({}) is outside allowlist.repos for profile '{}'",
                        p.id, repo.name, repo.path, self.profile
                    ),
                ));
            }

            if let Some(ref canon) = repo_canon {
                let canon_str = canon.to_string_lossy();
                let canon_allowed = self.allowlist.repos.iter().any(|pattern| {
                    if pattern.trim().is_empty() {
                        return false;
                    }
                    let pat_norm = normalize_lexical(&expand_tilde(
                        pattern,
                        canon_home.as_deref().or(self.home_dir.as_deref()),
                    ));
                    let pat_str = pat_norm.to_string_lossy();
                    glob_match(&pat_str, &canon_str)
                });
                if !canon_allowed {
                    return Err(MaestroError::new(
                        ErrorCode::PolicyDenied,
                        format!(
                            "project '{}' repo '{}' ({}) resolves outside allowlist.repos for profile '{}'",
                            p.id, repo.name, repo.path, self.profile
                        ),
                    ));
                }
            }

            for (other_name, other_lex) in &seen_lex {
                if &repo_norm == other_lex {
                    return Err(MaestroError::new(
                        ErrorCode::ConfigInvalid,
                        format!(
                            "project '{}' repo '{}' ({}) duplicates path of repo '{}'",
                            p.id, repo.name, repo.path, other_name
                        ),
                    ));
                }
                if repo_norm.starts_with(other_lex) {
                    return Err(MaestroError::new(
                        ErrorCode::ConfigInvalid,
                        format!(
                            "project '{}' repo '{}' ({}) is nested inside repo '{}'",
                            p.id, repo.name, repo.path, other_name
                        ),
                    ));
                }
                if other_lex.starts_with(&repo_norm) {
                    return Err(MaestroError::new(
                        ErrorCode::ConfigInvalid,
                        format!(
                            "project '{}' repo '{}' is nested inside repo '{}' ({})",
                            p.id, other_name, repo.name, repo.path
                        ),
                    ));
                }
            }
            seen_lex.push((repo.name.clone(), repo_norm));

            if let Some(canon) = repo_canon {
                for (other_name, other_canon) in &seen_canon {
                    if &canon == other_canon {
                        return Err(MaestroError::new(
                            ErrorCode::ConfigInvalid,
                            format!(
                                "project '{}' repo '{}' ({}) resolves to the same canonical path as repo '{}'",
                                p.id, repo.name, repo.path, other_name
                            ),
                        ));
                    }
                    if canon.starts_with(other_canon) {
                        return Err(MaestroError::new(
                            ErrorCode::ConfigInvalid,
                            format!(
                                "project '{}' repo '{}' ({}) resolves inside repo '{}'",
                                p.id, repo.name, repo.path, other_name
                            ),
                        ));
                    }
                    if other_canon.starts_with(&canon) {
                        return Err(MaestroError::new(
                            ErrorCode::ConfigInvalid,
                            format!(
                                "project '{}' repo '{}' resolves inside repo '{}' ({})",
                                p.id, other_name, repo.name, repo.path
                            ),
                        ));
                    }
                }
                seen_canon.push((repo.name.clone(), canon));
            }

            if let Some(check_argv) = &repo.check {
                self.check_argv(check_argv).map_err(|err| {
                    MaestroError::new(
                        err.code,
                        format!(
                            "project '{}' repo '{}' check: {}",
                            p.id, repo.name, err.message
                        ),
                    )
                })?;
            }
        }

        for mcp_name in &p.mcp {
            self.check_mcp(mcp_name)?;
        }

        Ok(())
    }

    /// Validates an argv command list against the same binary allowlist rules as `run:`.
    pub fn check_argv(&self, argv: &[String]) -> Result<()> {
        let Some(first) = argv.first() else {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                "check argv must not be empty",
            ));
        };
        if first.is_empty()
            || first.chars().any(char::is_whitespace)
            || first.contains('\0')
            || first.contains('\n')
            || first.contains('\r')
        {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                format!("binary token '{first}' must be a single non-empty word"),
            ));
        }
        if first.contains("${") {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                format!("variable interpolation is not allowed in binary token '{first}'"),
            ));
        }
        if first.contains('/') || first.contains('\\') || first == "." || first == ".." {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                format!("binary '{first}' must be a simple name without path separators"),
            ));
        }
        if first
            .chars()
            .any(|c| matches!(c, '|' | ';' | '&' | '>' | '<' | '`' | '$'))
        {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                format!("forbidden shell metacharacter in binary token '{first}'"),
            ));
        }
        self.check_binary(first)?;

        for arg in &argv[1..] {
            if arg.contains('\0') || arg.contains('\n') || arg.contains('\r') {
                return Err(MaestroError::new(
                    ErrorCode::PolicyDenied,
                    "newlines and NUL bytes are not allowed in argv",
                ));
            }
        }
        Ok(())
    }

    pub fn check_workflow(&self, declared: Profile, path: &Path) -> Result<()> {
        if declared != self.profile {
            return Err(MaestroError::new(
                ErrorCode::ProfileMismatch,
                format!(
                    "workflow declares profile '{declared}', expected '{}'",
                    self.profile
                ),
            ));
        }

        let path_expanded = expand_tilde_path(path, self.home_dir.as_deref());
        let fallback_base = self
            .base_dir
            .clone()
            .or_else(|| std::env::current_dir().ok());

        let allowed = self.allowlist.workflow_dirs.iter().any(|dir_raw| {
            if dir_raw.trim().is_empty() {
                return false;
            }
            let dir_expanded = expand_tilde(dir_raw, self.home_dir.as_deref());
            is_path_within_dir(&path_expanded, &dir_expanded, fallback_base.as_deref())
        });

        if !allowed {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                format!(
                    "workflow path '{}' is outside allowlist.workflow_dirs for profile '{}'",
                    path.display(),
                    self.profile
                ),
            ));
        }

        Ok(())
    }

    pub fn check_binary(&self, program: &str) -> Result<()> {
        let trimmed = program.trim();
        if trimmed.is_empty() {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                "empty binary name is not allowed",
            ));
        }

        let Some(basename) = Path::new(trimmed).file_name().and_then(|s| s.to_str()) else {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                format!("binary '{program}' has no valid basename"),
            ));
        };

        if basename.eq_ignore_ascii_case("tmux") {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                "binary 'tmux' is unconditionally denied by policy",
            ));
        }

        if self.allowlist.binaries.iter().any(|b| b == basename) {
            Ok(())
        } else {
            Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                format!(
                    "binary '{basename}' is not in allowlist.binaries for profile '{}'",
                    self.profile
                ),
            ))
        }
    }

    pub fn check_mcp(&self, name: &str) -> Result<()> {
        if name.trim().is_empty() {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                "empty MCP server name is not allowed",
            ));
        }

        if self.allowlist.mcp.iter().any(|m| m == name) {
            Ok(())
        } else {
            Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                format!(
                    "MCP server '{name}' is not in allowlist.mcp for profile '{}'",
                    self.profile
                ),
            ))
        }
    }
}

/// Returns `true` if `path` is or lies under a sensitive system/credential directory
/// (`/`, `/etc`, `~/.ssh`, `~/.gnupg`, `~/.aws`).
pub fn is_sensitive_repo_path(path: &Path, home: Option<&Path>) -> bool {
    let norm = normalize_lexical(path);
    if norm == Path::new("/") {
        return true;
    }
    if norm == Path::new("/etc") || norm.starts_with("/etc") {
        return true;
    }
    if let Ok(canon_etc) = fs::canonicalize("/etc") {
        if norm == canon_etc || norm.starts_with(&canon_etc) {
            return true;
        }
    }
    if let Some(h) = home {
        let h_norm = normalize_lexical(h);
        for sub in [".ssh", ".gnupg", ".aws"] {
            let sens = h_norm.join(sub);
            if norm == sens || norm.starts_with(&sens) {
                return true;
            }
        }
        if let Ok(h_canon) = fs::canonicalize(h) {
            for sub in [".ssh", ".gnupg", ".aws"] {
                let sens = h_canon.join(sub);
                if norm == sens || norm.starts_with(&sens) {
                    return true;
                }
            }
        }
    }
    false
}

pub fn expand_tilde(raw: &str, home: Option<&Path>) -> PathBuf {
    if raw == "~" {
        return home.map_or_else(|| PathBuf::from("~"), Path::to_path_buf);
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return home.map_or_else(|| PathBuf::from(raw), |h| h.join(rest));
    }
    PathBuf::from(raw)
}

fn expand_tilde_path(path: &Path, home: Option<&Path>) -> PathBuf {
    match path.to_str() {
        Some(raw) => expand_tilde(raw, home),
        None => path.to_path_buf(),
    }
}

pub fn normalize_lexical(path: &Path) -> PathBuf {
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

fn is_path_within_dir(path: &Path, dir: &Path, base_dir: Option<&Path>) -> bool {
    let (resolved_path, resolved_dir) = match (path.is_absolute(), dir.is_absolute(), base_dir) {
        (true, false, Some(base)) => (path.to_path_buf(), base.join(dir)),
        (false, true, Some(base)) => (base.join(path), dir.to_path_buf()),
        _ => (path.to_path_buf(), dir.to_path_buf()),
    };

    let norm_path = normalize_lexical(&resolved_path);
    let norm_dir = normalize_lexical(&resolved_dir);

    if norm_dir.as_os_str().is_empty() {
        return false;
    }

    let canon = (fs::canonicalize(&norm_path), fs::canonicalize(&norm_dir));
    if let (Ok(canon_path), Ok(canon_dir)) = canon {
        return canon_path.starts_with(&canon_dir) && canon_path != canon_dir;
    }

    norm_path.starts_with(&norm_dir) && norm_path != norm_dir
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let pn = p.len();
    let tn = t.len();

    let mut dp = vec![vec![false; tn + 1]; pn + 1];
    dp[pn][tn] = true;

    for i in (0..pn).rev() {
        let is_double_star = p[i] == '*' && i + 1 < pn && p[i + 1] == '*';
        for j in (0..=tn).rev() {
            dp[i][j] = if is_double_star {
                dp[i + 2][j] || (j < tn && dp[i][j + 1])
            } else if p[i] == '*' {
                dp[i + 1][j] || (j < tn && t[j] != '/' && dp[i][j + 1])
            } else if p[i] == '?' {
                j < tn && t[j] != '/' && dp[i + 1][j + 1]
            } else {
                j < tn && p[i] == t[j] && dp[i + 1][j + 1]
            };
        }
    }

    dp[0][0]
}
