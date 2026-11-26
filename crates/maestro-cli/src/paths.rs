use std::fs;
use std::path::{Path, PathBuf};

use maestro_core::{ErrorCode, MaestroError, Profile, ProjectId, Result};

/// Compile-time path to the Maestro workspace root (`crates/maestro-cli/../..`).
pub const COMPILED_MAESTRO_HOME: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// Profile-scoped configuration and state roots.
///
/// Production code constructs this via [`ConfigPaths::from_env`]; tests inject
/// temporary roots via [`ConfigPaths::new`] or [`ConfigPaths::from_xdg`] so real
/// `$HOME` and XDG directories are never touched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigPaths {
    pub config_root: PathBuf,
    pub state_root: PathBuf,
    pub maestro_home: Option<PathBuf>,
}

impl ConfigPaths {
    pub fn new(config_root: PathBuf, state_root: PathBuf) -> Self {
        Self {
            config_root,
            state_root,
            maestro_home: None,
        }
    }

    pub fn with_maestro_home(mut self, maestro_home: PathBuf) -> Self {
        self.maestro_home = Some(maestro_home);
        self
    }

    pub fn from_xdg(
        xdg_config_home: Option<&Path>,
        xdg_state_home: Option<&Path>,
        home: Option<&Path>,
        profile: Profile,
    ) -> Result<Self> {
        let config_base = match xdg_config_home.filter(|p| !p.as_os_str().is_empty()) {
            Some(dir) => dir.to_path_buf(),
            None => home
                .filter(|p| !p.as_os_str().is_empty())
                .map(|h| h.join(".config"))
                .ok_or_else(|| {
                    MaestroError::new(
                        ErrorCode::ConfigInvalid,
                        "could not resolve XDG_CONFIG_HOME or HOME",
                    )
                })?,
        };

        let state_base = match xdg_state_home.filter(|p| !p.as_os_str().is_empty()) {
            Some(dir) => dir.to_path_buf(),
            None => home
                .filter(|p| !p.as_os_str().is_empty())
                .map(|h| h.join(".local").join("state"))
                .ok_or_else(|| {
                    MaestroError::new(
                        ErrorCode::ConfigInvalid,
                        "could not resolve XDG_STATE_HOME or HOME",
                    )
                })?,
        };

        let segment = profile.as_str();
        Ok(Self::new(
            config_base.join("maestro").join(segment),
            state_base.join("maestro").join(segment),
        ))
    }

    pub fn from_env(profile: Profile) -> Result<Self> {
        let xdg_config = env_path("XDG_CONFIG_HOME");
        let xdg_state = env_path("XDG_STATE_HOME");
        let home = dirs::home_dir().or_else(|| env_path("HOME"));

        Self::from_xdg(
            xdg_config.as_deref(),
            xdg_state.as_deref(),
            home.as_deref(),
            profile,
        )
    }

    pub fn profile_toml(&self) -> PathBuf {
        self.config_root.join("profile.toml")
    }

    pub fn allowlist_toml(&self) -> PathBuf {
        self.config_root.join("allowlist.toml")
    }

    pub fn theme_toml(&self) -> PathBuf {
        self.config_root.join("theme.toml")
    }

    pub fn router_yaml(&self) -> PathBuf {
        self.config_root.join("router.yaml")
    }

    pub fn mcp_json(&self) -> PathBuf {
        self.config_root.join("mcp.json")
    }

    pub fn workflows_dir(&self) -> PathBuf {
        self.config_root.join("workflows")
    }

    pub fn projects_dir(&self) -> PathBuf {
        self.config_root.join("projects")
    }

    pub fn project_file(&self, id: &ProjectId) -> PathBuf {
        self.projects_dir().join(format!("{}.yaml", id.as_str()))
    }

    pub fn sqlite_db(&self) -> PathBuf {
        self.state_root.join("maestro.sqlite")
    }

    pub fn session_json(&self) -> PathBuf {
        self.state_root.join("session.json")
    }
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Returns `true` when `dir` looks like a Maestro repository root.
pub fn is_maestro_home(dir: &Path) -> bool {
    dir.join("profiles").is_dir() && dir.join("schemas").join("workflow.schema.json").is_file()
}

/// Resolves the Maestro repository root ("maestro home") in priority order:
/// 1. `--repo <PATH>` flag,
/// 2. `MAESTRO_HOME` environment variable,
/// 3. `cwd` or any ancestor containing both `profiles/` and `schemas/workflow.schema.json`,
/// 4. compile-time source repo path (`compiled_root`), canonicalized if it exists.
pub fn resolve_maestro_home_from(
    flag: Option<&Path>,
    env_home: Option<&Path>,
    cwd: Option<&Path>,
    compiled_root: Option<&Path>,
) -> Result<PathBuf> {
    if let Some(path) = flag.filter(|p| !p.as_os_str().is_empty()) {
        return canonicalize_maestro_dir(path, "--repo");
    }

    if let Some(path) = env_home.filter(|p| !p.as_os_str().is_empty()) {
        return canonicalize_maestro_dir(path, "MAESTRO_HOME");
    }

    if let Some(start) = cwd.filter(|p| !p.as_os_str().is_empty()) {
        let start_abs = fs::canonicalize(start).unwrap_or_else(|_| start.to_path_buf());
        for ancestor in start_abs.ancestors() {
            if is_maestro_home(ancestor) {
                return Ok(fs::canonicalize(ancestor).unwrap_or_else(|_| ancestor.to_path_buf()));
            }
        }
    }

    if let Some(canon) = compiled_root
        .filter(|p| !p.as_os_str().is_empty())
        .and_then(|p| fs::canonicalize(p).ok())
        .filter(|p| p.is_dir() && is_maestro_home(p))
    {
        return Ok(canon);
    }

    Err(MaestroError::new(
        ErrorCode::ConfigInvalid,
        "could not resolve maestro home (expected directory containing 'profiles/' and 'schemas/workflow.schema.json'); pass --repo <PATH> or set MAESTRO_HOME",
    ))
}

/// Resolves the Maestro repository root using the process environment and compile-time fallback.
pub fn resolve_maestro_home(flag: Option<&Path>) -> Result<PathBuf> {
    let env_home = env_path("MAESTRO_HOME");
    let cwd = std::env::current_dir().ok();
    resolve_maestro_home_from(
        flag,
        env_home.as_deref(),
        cwd.as_deref(),
        Some(Path::new(COMPILED_MAESTRO_HOME)),
    )
}

/// Resolves a workflow file path against `cwd` first, falling back to `maestro_home`.
pub fn resolve_workflow_path_from(
    workflow: &Path,
    cwd: Option<&Path>,
    maestro_home: &Path,
) -> PathBuf {
    if workflow.is_absolute() {
        return workflow.to_path_buf();
    }

    if let Some(dir) = cwd {
        let candidate = dir.join(workflow);
        if candidate.exists() {
            return candidate;
        }
    } else if workflow.exists() {
        return workflow.to_path_buf();
    }

    let home_candidate = maestro_home.join(workflow);
    if home_candidate.exists() {
        return home_candidate;
    }

    workflow.to_path_buf()
}

/// Resolves a workflow file path against the current working directory first, then `maestro_home`.
pub fn resolve_workflow_path(workflow: &Path, maestro_home: &Path) -> PathBuf {
    let cwd = std::env::current_dir().ok();
    resolve_workflow_path_from(workflow, cwd.as_deref(), maestro_home)
}

fn canonicalize_maestro_dir(path: &Path, source: &str) -> Result<PathBuf> {
    if !path.is_dir() {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "{source} path '{}' does not exist or is not a directory; pass --repo <PATH> or set MAESTRO_HOME",
                path.display()
            ),
        ));
    }
    fs::canonicalize(path).map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "failed to resolve {source} path '{}': {err}; pass --repo <PATH> or set MAESTRO_HOME",
                path.display()
            ),
        )
    })
}
