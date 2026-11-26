use std::path::{Path, PathBuf};

use maestro_core::{ErrorCode, MaestroError, Profile, ProjectId, Result};

/// Profile-scoped configuration and state roots.
///
/// Production code constructs this via [`ConfigPaths::from_env`]; tests inject
/// temporary roots via [`ConfigPaths::new`] or [`ConfigPaths::from_xdg`] so real
/// `$HOME` and XDG directories are never touched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigPaths {
    pub config_root: PathBuf,
    pub state_root: PathBuf,
}

impl ConfigPaths {
    pub fn new(config_root: PathBuf, state_root: PathBuf) -> Self {
        Self {
            config_root,
            state_root,
        }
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
