use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use maestro_core::{
    is_sensitive_repo_path, now_ms, slugify_repo_name, validate_repo_name, ErrorCode, MaestroError,
    ProjectConfig, ProjectId, RepoConfig, Result, MAX_PROJECT_REPOS,
};
use maestro_store::Store;

use crate::config_loader::{self, LoadedProfile};
use crate::paths::ConfigPaths;

/// Input descriptor for a single repository passed to [`create_project`] / [`update_project_repos`]
/// (contract 0004 §11.6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoInput {
    pub name: Option<String>,
    pub path: String,
    pub primary: bool,
    pub check: Option<Vec<String>>,
}

/// Formatted output for `maestro --profile <p> project list` and `project repo list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListOutput {
    pub stdout: String,
    pub stderr: String,
}

/// Parses a `--repo [name=]path` CLI flag into a [`RepoInput`].
pub fn parse_repo_flag(raw: &str) -> Result<RepoInput> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            "--repo no puede estar vacío",
        ));
    }
    if let Some((name_raw, path_raw)) = trimmed.split_once('=') {
        let name = name_raw.trim();
        let path = path_raw.trim();
        if name.is_empty() || path.is_empty() {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("--repo inválido '{raw}': usar nombre=ruta"),
            ));
        }
        Ok(RepoInput {
            name: Some(name.to_owned()),
            path: path.to_owned(),
            primary: false,
            check: None,
        })
    } else {
        Ok(RepoInput {
            name: None,
            path: trimmed.to_owned(),
            primary: false,
            check: None,
        })
    }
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
            let repos = project.repos();
            let primary = project.primary_repo();
            if repos.len() <= 1 {
                let _ = writeln!(
                    stdout,
                    "{}\t{}\t{}\t(1 repo)",
                    project.id, project.name, primary.path
                );
            } else {
                let _ = writeln!(
                    stdout,
                    "{}\t{}\t{}\t({} repos, primary={})",
                    project.id,
                    project.name,
                    primary.path,
                    repos.len(),
                    primary.name
                );
            }
        }
    }

    let mut stderr = String::new();
    for (path, err) in &errors {
        let _ = writeln!(stderr, "warning: skipped {}: {err}", path.display());
    }

    ListOutput { stdout, stderr }
}

/// Validates and writes a new project YAML under `<config_root>/projects/<id>.yaml` (mode `0600`, `O_EXCL`).
pub fn create_project(
    loaded: &LoadedProfile,
    paths: &ConfigPaths,
    id: ProjectId,
    name: Option<&str>,
    repos: Vec<RepoInput>,
) -> Result<PathBuf> {
    let target = paths.project_file(&id);
    let alt_yml = paths.projects_dir().join(format!("{}.yml", id.as_str()));
    if target.exists() || alt_yml.exists() {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("el proyecto '{id}' ya existe"),
        ));
    }

    let validated_repos = validate_and_resolve_repos(loaded, &id, repos)?;

    let display_name = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| id.as_str())
        .to_owned();

    let (legacy_repo, multi_repos, legacy_check) = pack_repos_for_save(validated_repos);

    let project = ProjectConfig {
        id: id.clone(),
        name: display_name,
        profile: loaded.profile.name,
        repo: legacy_repo,
        repos: multi_repos,
        default_branch: "main".to_owned(),
        workflows: Vec::new(),
        router: None,
        mcp: Vec::new(),
        budget: None,
        layout: "default".to_owned(),
        memory: None,
        notify: None,
        check: legacy_check,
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

/// Replaces the repo list of an existing project atomically (`0600` temp file + `rename`),
/// rejecting removing or renaming any repo with a live lock in the store (0004 F5 / §11.6).
pub fn update_project_repos(
    loaded: &LoadedProfile,
    paths: &ConfigPaths,
    id: &ProjectId,
    repos: Vec<RepoInput>,
) -> Result<PathBuf> {
    let (target, existing) = load_existing_project(loaded, paths, id)?;
    let validated_repos = validate_and_resolve_repos(loaded, id, repos)?;

    let home = effective_home(loaded);
    let new_canon_by_name: Vec<(String, PathBuf)> = validated_repos
        .iter()
        .map(|r| {
            let expanded = expand_repo_tilde(&r.path, home.as_deref())?;
            let canon = fs::canonicalize(&expanded).map_err(|err| {
                MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    format!(
                        "project '{id}' repo '{}': no se pudo resolver '{}': {err}",
                        r.name, r.path
                    ),
                )
            })?;
            Ok((r.name.clone(), canon))
        })
        .collect::<Result<Vec<_>>>()?;

    // F5: reject removing or renaming any repo with a live lock in the profile store.
    if paths.sqlite_db().exists() {
        let store = Store::open(&paths.sqlite_db(), loaded.profile.name)?;
        for old_repo in existing.repos() {
            if let Ok(expanded) = expand_repo_tilde(&old_repo.path, home.as_deref()) {
                if let Ok(old_canon) = fs::canonicalize(&expanded) {
                    if let Some(lock) = store.is_repo_locked(&old_canon)? {
                        let kept_same_name_and_path = new_canon_by_name
                            .iter()
                            .any(|(n, p)| n == &old_repo.name && p == &old_canon);
                        if !kept_same_name_and_path {
                            let ticket_suffix = lock
                                .ticket_key
                                .as_deref()
                                .map(|t| format!(" ({t})"))
                                .unwrap_or_default();
                            return Err(MaestroError::new(
                                ErrorCode::RepoLocked,
                                format!(
                                    "repo {} en uso por {}{ticket_suffix}: no se puede quitar ni renombrar",
                                    old_repo.name, lock.job_id
                                ),
                            ));
                        }
                    }
                }
            }
        }
    }

    let (legacy_repo, multi_repos, legacy_check) = pack_repos_for_save(validated_repos);
    let updated = ProjectConfig {
        repo: legacy_repo,
        repos: multi_repos,
        check: legacy_check,
        ..existing
    };

    updated.validate_against_profile(&loaded.profile)?;
    loaded.guard.check_project(&updated)?;

    let yaml = serde_yaml::to_string(&updated).map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("failed to serialize project '{id}': {err}"),
        )
    })?;

    atomic_write_0600(&target, yaml.as_bytes())?;
    Ok(target)
}

/// Appends a single repo to an existing project (`project repo add`).
pub fn project_repo_add(
    loaded: &LoadedProfile,
    paths: &ConfigPaths,
    id: &ProjectId,
    input: RepoInput,
) -> Result<PathBuf> {
    let (_target, existing) = load_existing_project(loaded, paths, id)?;
    let mut next: Vec<RepoInput> = existing
        .repos()
        .into_iter()
        .map(|r| RepoInput {
            name: Some(r.name),
            path: r.path,
            primary: if input.primary { false } else { r.primary },
            check: r.check,
        })
        .collect();
    next.push(input);
    update_project_repos(loaded, paths, id, next)
}

/// Removes a repo from an existing project (`project repo rm`).
/// Rejects removing the last repo, removing the primary repo without designating a replacement,
/// or removing a repo with a live lock (F5).
pub fn project_repo_rm(
    loaded: &LoadedProfile,
    paths: &ConfigPaths,
    id: &ProjectId,
    repo_name: &str,
) -> Result<PathBuf> {
    let (_target, existing) = load_existing_project(loaded, paths, id)?;
    let current = existing.repos();
    let Some(target_repo) = current.iter().find(|r| r.name == repo_name) else {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("repo '{repo_name}' no existe en el proyecto '{id}'"),
        ));
    };
    if current.len() <= 1 {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("no se puede quitar el último repo '{repo_name}' del proyecto '{id}'"),
        ));
    }
    if target_repo.primary {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "no se puede quitar el repo primary '{repo_name}' del proyecto '{id}' sin designar otro primero"
            ),
        ));
    }

    let next: Vec<RepoInput> = current
        .into_iter()
        .filter(|r| r.name != repo_name)
        .map(|r| RepoInput {
            name: Some(r.name),
            path: r.path,
            primary: r.primary,
            check: r.check,
        })
        .collect();
    update_project_repos(loaded, paths, id, next)
}

/// Lists repositories of a single project (`project repo list`).
pub fn project_repo_list(
    loaded: &LoadedProfile,
    paths: &ConfigPaths,
    id: &ProjectId,
) -> Result<ListOutput> {
    let (_target, existing) = load_existing_project(loaded, paths, id)?;
    let mut stdout = String::new();
    for repo in existing.repos() {
        let primary_tag = if repo.primary { "primary" } else { "-" };
        let check_tag = match &repo.check {
            Some(argv) if !argv.is_empty() => format!("check={}", argv.join(" ")),
            _ => "check=-".to_owned(),
        };
        let _ = writeln!(
            stdout,
            "{}\t{}\t{}\t{}",
            repo.name, repo.path, primary_tag, check_tag
        );
    }
    Ok(ListOutput {
        stdout,
        stderr: String::new(),
    })
}

fn load_existing_project(
    loaded: &LoadedProfile,
    paths: &ConfigPaths,
    id: &ProjectId,
) -> Result<(PathBuf, ProjectConfig)> {
    let yaml_path = paths.project_file(id);
    let yml_path = paths.projects_dir().join(format!("{}.yml", id.as_str()));
    let target = if yaml_path.is_file() {
        yaml_path
    } else if yml_path.is_file() {
        yml_path
    } else {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "el proyecto '{id}' no existe en el perfil '{}'",
                loaded.profile.name
            ),
        ));
    };
    let project = config_loader::load_project_file(&target, &loaded.profile, &loaded.guard)?;
    Ok((target, project))
}

fn effective_home(loaded: &LoadedProfile) -> Option<PathBuf> {
    loaded
        .guard
        .home_dir()
        .map(Path::to_path_buf)
        .or_else(dirs::home_dir)
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
}

fn validate_and_resolve_repos(
    loaded: &LoadedProfile,
    project_id: &ProjectId,
    repos: Vec<RepoInput>,
) -> Result<Vec<RepoConfig>> {
    if repos.is_empty() {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("el proyecto '{project_id}' debe tener al menos un repo"),
        ));
    }
    if repos.len() > MAX_PROJECT_REPOS {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "el proyecto '{project_id}' tiene {} repos (máximo {MAX_PROJECT_REPOS})",
                repos.len()
            ),
        ));
    }

    let home = effective_home(loaded);
    let mut seen_names: HashSet<String> = HashSet::with_capacity(repos.len());
    let mut seen_canon: Vec<(String, PathBuf)> = Vec::with_capacity(repos.len());
    let mut out = Vec::with_capacity(repos.len());
    let mut primary_count = 0usize;

    for input in repos {
        let path_trimmed = input.path.trim();
        if path_trimmed.is_empty() {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                "la ruta del repo no puede estar vacía",
            ));
        }

        let name = match input
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(explicit) => explicit.to_owned(),
            None => slugify_repo_name(path_trimmed),
        };
        validate_repo_name(&name).map_err(|err| {
            MaestroError::new(
                err.code,
                format!("project '{project_id}' repo '{name}': {}", err.message),
            )
        })?;
        if !seen_names.insert(name.clone()) {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("project '{project_id}' tiene nombre de repo duplicado '{name}'"),
            ));
        }

        if input.primary {
            primary_count += 1;
            if primary_count > 1 {
                return Err(MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    format!("project '{project_id}' tiene más de un repo primary (conflicto en '{name}')"),
                ));
            }
        }

        let expanded = expand_repo_tilde(path_trimmed, home.as_deref())?;
        if is_sensitive_repo_path(&expanded, home.as_deref()) {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                format!(
                    "project '{project_id}' repo '{name}': la ruta '{}' apunta a un directorio sensible y está bloqueada",
                    expanded.display()
                ),
            ));
        }

        if !expanded.exists() {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "project '{project_id}' repo '{name}': la ruta '{}' no existe",
                    expanded.display()
                ),
            ));
        }
        if !expanded.is_dir() {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "project '{project_id}' repo '{name}': la ruta '{}' no es un directorio",
                    expanded.display()
                ),
            ));
        }

        let canon_expanded = fs::canonicalize(&expanded).map_err(|err| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "project '{project_id}' repo '{name}': no se pudo resolver la ruta '{}': {err}",
                    expanded.display()
                ),
            )
        })?;
        if is_sensitive_repo_path(&canon_expanded, home.as_deref()) {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                format!(
                    "project '{project_id}' repo '{name}': la ruta '{}' resuelve a un directorio sensible y está bloqueada",
                    expanded.display()
                ),
            ));
        }
        if !canon_expanded.join(".git").exists() {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "project '{project_id}' repo '{name}': la ruta '{}' no es la raíz de un repositorio git (falta .git)",
                    expanded.display()
                ),
            ));
        }

        for (other_name, other_canon) in &seen_canon {
            if &canon_expanded == other_canon {
                return Err(MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    format!(
                        "project '{project_id}' repo '{name}' duplica la ruta canónica de '{other_name}'"
                    ),
                ));
            }
            if canon_expanded.starts_with(other_canon) {
                return Err(MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    format!(
                        "project '{project_id}' repo '{name}' está anidado dentro de '{other_name}'"
                    ),
                ));
            }
            if other_canon.starts_with(&canon_expanded) {
                return Err(MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    format!(
                        "project '{project_id}' repo '{other_name}' está anidado dentro de '{name}'"
                    ),
                ));
            }
        }
        seen_canon.push((name.clone(), canon_expanded.clone()));

        let stored_path = if path_trimmed.starts_with('~') || Path::new(path_trimmed).is_absolute()
        {
            path_trimmed.to_owned()
        } else {
            canon_expanded.to_string_lossy().into_owned()
        };

        let normalized_check = input.check.filter(|argv| !argv.is_empty());

        out.push(RepoConfig {
            name,
            path: stored_path,
            primary: input.primary,
            check: normalized_check,
        });
    }

    if primary_count == 0 {
        if let Some(first) = out.first_mut() {
            first.primary = true;
        }
    }

    Ok(out)
}

/// D14: single-repo projects whose name matches the folder slug serialize using legacy `repo:`+`check:`.
fn pack_repos_for_save(
    repos: Vec<RepoConfig>,
) -> (Option<String>, Option<Vec<RepoConfig>>, Option<Vec<String>>) {
    if repos.len() == 1 && repos[0].name == slugify_repo_name(&repos[0].path) {
        let only = repos.into_iter().next();
        match only {
            Some(r) => (Some(r.path), None, r.check),
            None => (None, None, None),
        }
    } else {
        (None, Some(repos), None)
    }
}

fn atomic_write_0600(target: &Path, bytes: &[u8]) -> Result<()> {
    let parent = target.parent().ok_or_else(|| {
        MaestroError::new(
            ErrorCode::StoreError,
            format!("invalid project target path '{}'", target.display()),
        )
    })?;
    fs::create_dir_all(parent).map_err(|err| {
        MaestroError::new(
            ErrorCode::StoreError,
            format!(
                "failed to create projects dir '{}': {err}",
                parent.display()
            ),
        )
    })?;

    let tmp_name = format!(
        ".tmp-{}-{}-{}.yaml",
        target
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("project"),
        std::process::id(),
        now_ms()
    );
    let tmp_path = parent.join(tmp_name);

    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }

    let mut file = opts.open(&tmp_path).map_err(|err| {
        MaestroError::new(
            ErrorCode::StoreError,
            format!("failed to create temp project file: {err}"),
        )
    })?;

    if let Err(err) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        let _ = fs::remove_file(&tmp_path);
        return Err(MaestroError::new(
            ErrorCode::StoreError,
            format!("failed to write temp project file: {err}"),
        ));
    }
    drop(file);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(err) = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600)) {
            let _ = fs::remove_file(&tmp_path);
            return Err(MaestroError::new(
                ErrorCode::StoreError,
                format!("failed to chmod temp project file: {err}"),
            ));
        }
    }

    if let Err(err) = fs::rename(&tmp_path, target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(MaestroError::new(
            ErrorCode::StoreError,
            format!(
                "failed to replace project file '{}': {err}",
                target.display()
            ),
        ));
    }

    Ok(())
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
