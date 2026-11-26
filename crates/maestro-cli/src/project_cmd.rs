use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;

use maestro_core::{ErrorCode, MaestroError, ProjectConfig, ProjectId, Result};

use crate::config_loader::{self, LoadedProfile};
use crate::paths::ConfigPaths;

/// Formatted output for `maestro --profile <p> project list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListOutput {
    pub stdout: String,
    pub stderr: String,
}

/// Lists configured projects for the active profile, emitting warnings for rejected project files.
pub fn list_projects(loaded: &LoadedProfile, paths: &ConfigPaths) -> ListOutput {
    let (projects, errors) = config_loader::load_projects(paths, loaded);

    let mut stdout = String::new();
    if projects.is_empty() {
        let _ = writeln!(
            stdout,
            "(no projects configured for profile '{}')",
            loaded.profile.name
        );
    } else {
        for project in &projects {
            let _ = writeln!(stdout, "{}\t{}\t{}", project.id, project.name, project.repo);
        }
    }

    let mut stderr = String::new();
    for (path, err) in &errors {
        let _ = writeln!(stderr, "warning: skipped {}: {err}", path.display());
    }

    ListOutput { stdout, stderr }
}

/// Validates and writes a new project YAML under `<config_root>/projects/<id>.yaml`.
pub fn create_project(
    loaded: &LoadedProfile,
    paths: &ConfigPaths,
    id: ProjectId,
    repo: &str,
    name: Option<&str>,
) -> Result<PathBuf> {
    let display_name = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| id.as_str())
        .to_owned();

    let project = ProjectConfig {
        id: id.clone(),
        name: display_name,
        profile: loaded.profile.name,
        repo: repo.to_owned(),
        default_branch: "main".to_owned(),
        workflows: Vec::new(),
        router: None,
        mcp: Vec::new(),
        budget: None,
        layout: "default".to_owned(),
        memory: None,
        notify: None,
    };

    project.validate_against_profile(&loaded.profile)?;
    loaded.guard.check_project(&project)?;

    let target = paths.project_file(&id);
    if target.exists() {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("project '{id}' already exists at '{}'", target.display()),
        ));
    }

    let dir = paths.projects_dir();
    fs::create_dir_all(&dir).map_err(|err| {
        MaestroError::new(
            ErrorCode::StoreError,
            format!("failed to create projects dir '{}': {err}", dir.display()),
        )
    })?;

    let yaml = serde_yaml::to_string(&project).map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("failed to serialize project '{id}': {err}"),
        )
    })?;

    fs::write(&target, yaml).map_err(|err| {
        MaestroError::new(
            ErrorCode::StoreError,
            format!("failed to write project '{}': {err}", target.display()),
        )
    })?;

    Ok(target)
}
