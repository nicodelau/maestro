use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use maestro_core::{
    is_sensitive_repo_path, ErrorCode, MaestroError, ProjectConfig, ProjectId, Result,
};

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

/// Validates and writes a new project YAML under `<config_root>/projects/<id>.yaml` (mode `0600`).
pub fn create_project(
    loaded: &LoadedProfile,
    paths: &ConfigPaths,
    id: ProjectId,
    repo: &str,
    name: Option<&str>,
    check: Option<Vec<String>>,
) -> Result<PathBuf> {
    let repo_trimmed = repo.trim();
    if repo_trimmed.is_empty() {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            "la ruta del repo no puede estar vacía",
        ));
    }

    let target = paths.project_file(&id);
    let alt_yml = paths.projects_dir().join(format!("{}.yml", id.as_str()));
    if target.exists() || alt_yml.exists() {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("el proyecto '{id}' ya existe"),
        ));
    }

    let home = loaded
        .guard
        .home_dir()
        .map(Path::to_path_buf)
        .or_else(dirs::home_dir)
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from));
    let expanded = expand_repo_tilde(repo_trimmed, home.as_deref())?;

    if is_sensitive_repo_path(&expanded, home.as_deref()) {
        return Err(MaestroError::new(
            ErrorCode::PolicyDenied,
            format!(
                "la ruta '{}' apunta a un directorio sensible y está bloqueada",
                expanded.display()
            ),
        ));
    }

    if !expanded.exists() {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("la ruta '{}' no existe", expanded.display()),
        ));
    }
    if !expanded.is_dir() {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("la ruta '{}' no es un directorio", expanded.display()),
        ));
    }

    let canon_expanded = fs::canonicalize(&expanded).map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "no se pudo resolver la ruta '{}': {err}",
                expanded.display()
            ),
        )
    })?;
    if is_sensitive_repo_path(&canon_expanded, home.as_deref()) {
        return Err(MaestroError::new(
            ErrorCode::PolicyDenied,
            format!(
                "la ruta '{}' resuelve a un directorio sensible y está bloqueada",
                expanded.display()
            ),
        ));
    }

    if !canon_expanded.join(".git").exists() {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "la ruta '{}' no es la raíz de un repositorio git (falta .git)",
                expanded.display()
            ),
        ));
    }

    let stored_repo = if repo_trimmed.starts_with('~') || Path::new(repo_trimmed).is_absolute() {
        repo_trimmed.to_owned()
    } else {
        canon_expanded.to_string_lossy().into_owned()
    };

    let display_name = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| id.as_str())
        .to_owned();

    let normalized_check = check.filter(|argv| !argv.is_empty());

    let project = ProjectConfig {
        id: id.clone(),
        name: display_name,
        profile: loaded.profile.name,
        repo: stored_repo,
        default_branch: "main".to_owned(),
        workflows: Vec::new(),
        router: None,
        mcp: Vec::new(),
        budget: None,
        layout: "default".to_owned(),
        memory: None,
        notify: None,
        check: normalized_check,
    };

    project.validate_against_profile(&loaded.profile)?;
    loaded.guard.check_project(&project)?;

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

    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&target).map_err(|err| {
        if err.kind() == std::io::ErrorKind::AlreadyExists {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("el proyecto '{id}' ya existe"),
            )
        } else {
            MaestroError::new(
                ErrorCode::StoreError,
                format!("failed to create project '{}': {err}", target.display()),
            )
        }
    })?;
    file.write_all(yaml.as_bytes()).map_err(|err| {
        MaestroError::new(
            ErrorCode::StoreError,
            format!("failed to write project '{}': {err}", target.display()),
        )
    })?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).map_err(|err| {
            MaestroError::new(
                ErrorCode::StoreError,
                format!("failed to chmod project '{}': {err}", target.display()),
            )
        })?;
    }

    Ok(target)
}

fn expand_repo_tilde(raw: &str, home: Option<&Path>) -> Result<PathBuf> {
    if raw == "~" {
        return home.map(Path::to_path_buf).ok_or_else(|| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                "no se pudo expandir '~': falta HOME",
            )
        });
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return home.map(|h| h.join(rest)).ok_or_else(|| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                "no se pudo expandir '~': falta HOME",
            )
        });
    }
    if raw.starts_with('~') {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("ruta con '~' inválida '{raw}': usá '~/...'"),
        ));
    }
    Ok(PathBuf::from(raw))
}
