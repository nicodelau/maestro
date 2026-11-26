use std::borrow::Cow;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use maestro_core::{
    Allowlist, ErrorCode, MaestroError, Profile, ProfileConfig, ProfileGuard, ProjectConfig,
    Result, Theme,
};
use maestro_router::RouterConfig;
use maestro_supervisor::McpCatalog;

use crate::paths::ConfigPaths;

const WORK_PROFILE_TOML: &str = include_str!("../../../profiles/work/profile.toml");
const WORK_ALLOWLIST_TOML: &str = include_str!("../../../profiles/work/allowlist.toml");
const WORK_THEME_TOML: &str = include_str!("../../../profiles/work/theme.toml");
const WORK_ROUTER_YAML: &str = include_str!("../../../profiles/work/router.yaml");

const PERSONAL_PROFILE_TOML: &str = include_str!("../../../profiles/personal/profile.toml");
const PERSONAL_ALLOWLIST_TOML: &str = include_str!("../../../profiles/personal/allowlist.toml");
const PERSONAL_THEME_TOML: &str = include_str!("../../../profiles/personal/theme.toml");
const PERSONAL_ROUTER_YAML: &str = include_str!("../../../profiles/personal/router.yaml");

struct EmbeddedDefaults {
    profile_toml: &'static str,
    allowlist_toml: &'static str,
    theme_toml: &'static str,
    router_yaml: &'static str,
}

fn embedded_defaults(profile: Profile) -> EmbeddedDefaults {
    match profile {
        Profile::Work => EmbeddedDefaults {
            profile_toml: WORK_PROFILE_TOML,
            allowlist_toml: WORK_ALLOWLIST_TOML,
            theme_toml: WORK_THEME_TOML,
            router_yaml: WORK_ROUTER_YAML,
        },
        Profile::Personal => EmbeddedDefaults {
            profile_toml: PERSONAL_PROFILE_TOML,
            allowlist_toml: PERSONAL_ALLOWLIST_TOML,
            theme_toml: PERSONAL_THEME_TOML,
            router_yaml: PERSONAL_ROUTER_YAML,
        },
    }
}

/// Fully validated configuration bundle for an active profile.
#[derive(Debug, Clone)]
pub struct LoadedProfile {
    pub profile: ProfileConfig,
    pub theme: Theme,
    pub router: RouterConfig,
    pub guard: ProfileGuard,
}

/// Loads profile defaults (from `paths.maestro_home/profiles/<profile>/` when present, otherwise
/// embedded defaults) and deep-merges optional user overlays from `paths.config_root`.
///
/// Overlays may never alter the active profile identity (`PROFILE_MISMATCH`), and this loader
/// never reads outside the active profile's directories.
pub fn load_profile(profile: Profile, paths: &ConfigPaths) -> Result<LoadedProfile> {
    let defaults = embedded_defaults(profile);
    let home = paths.maestro_home.as_deref();

    let profile_base = base_asset(home, profile, "profile.toml", defaults.profile_toml)?;
    let profile_merged = load_and_merge_toml(
        &profile_base,
        &paths.profile_toml(),
        Some(("name", profile)),
        "profile.toml",
    )?;
    let profile_cfg = ProfileConfig::from_toml(&profile_merged)?;
    if profile_cfg.name != profile {
        return Err(MaestroError::new(
            ErrorCode::ProfileMismatch,
            format!(
                "profile.toml declares name '{}', expected '{profile}'",
                profile_cfg.name
            ),
        ));
    }

    let allowlist_base = base_asset(home, profile, "allowlist.toml", defaults.allowlist_toml)?;
    let allowlist_merged = load_and_merge_toml(
        &allowlist_base,
        &paths.allowlist_toml(),
        Some(("profile", profile)),
        "allowlist.toml",
    )?;
    let allowlist = Allowlist::from_toml(&allowlist_merged)?;
    let mut guard = ProfileGuard::new(profile, allowlist)?;
    if let Some(base) = home {
        guard = guard.with_base_dir(base);
    }

    let theme_base = base_asset(home, profile, "theme.toml", defaults.theme_toml)?;
    let theme_merged = load_and_merge_toml(&theme_base, &paths.theme_toml(), None, "theme.toml")?;
    let theme = Theme::from_toml(&theme_merged)?;

    let router_base = base_asset(home, profile, "router.yaml", defaults.router_yaml)?;
    let router_merged = load_and_merge_yaml(&router_base, &paths.router_yaml())?;
    let router = RouterConfig::from_yaml(&router_merged)?;

    let _ = McpCatalog::load_or_empty(&paths.mcp_json())?;

    Ok(LoadedProfile {
        profile: profile_cfg,
        theme,
        router,
        guard,
    })
}

/// Loads and validates a single project YAML file against the active profile and allowlist guard.
pub fn load_project_file(
    path: &Path,
    profile_cfg: &ProfileConfig,
    guard: &ProfileGuard,
) -> Result<ProjectConfig> {
    let raw = fs::read_to_string(path).map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("failed to read project '{}': {err}", path.display()),
        )
    })?;
    let project = ProjectConfig::from_yaml(&raw)?;
    project.validate_against_profile(profile_cfg)?;
    guard.check_project(&project)?;
    Ok(project)
}

/// Loads all valid projects from `<config_root>/projects/*.yaml`, returning rejected files as errors.
pub fn load_projects(
    paths: &ConfigPaths,
    loaded: &LoadedProfile,
) -> (Vec<ProjectConfig>, Vec<(PathBuf, MaestroError)>) {
    let dir = paths.projects_dir();
    let entries = match fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return (Vec::new(), Vec::new());
        }
        Err(err) => {
            return (
                Vec::new(),
                vec![(
                    dir.clone(),
                    MaestroError::new(
                        ErrorCode::ConfigInvalid,
                        format!("failed to read projects dir '{}': {err}", dir.display()),
                    ),
                )],
            );
        }
    };

    let mut yaml_paths = Vec::new();
    let mut errors = Vec::new();

    for entry in entries {
        match entry {
            Ok(ent) => {
                let path = ent.path();
                let is_yaml = path
                    .extension()
                    .and_then(OsStr::to_str)
                    .is_some_and(|ext| ext == "yaml" || ext == "yml");
                if is_yaml && path.is_file() {
                    yaml_paths.push(path);
                }
            }
            Err(err) => {
                errors.push((
                    dir.clone(),
                    MaestroError::new(
                        ErrorCode::ConfigInvalid,
                        format!("failed to inspect entry in '{}': {err}", dir.display()),
                    ),
                ));
            }
        }
    }

    yaml_paths.sort();

    let mut projects = Vec::with_capacity(yaml_paths.len());
    for path in yaml_paths {
        match load_project_file(&path, &loaded.profile, &loaded.guard) {
            Ok(project) => projects.push(project),
            Err(err) => errors.push((path, err)),
        }
    }

    (projects, errors)
}

fn base_asset<'a>(
    maestro_home: Option<&Path>,
    profile: Profile,
    filename: &str,
    embedded: &'a str,
) -> Result<Cow<'a, str>> {
    if let Some(home) = maestro_home {
        let repo_path = home.join("profiles").join(profile.as_str()).join(filename);
        if let Some(raw) = read_optional_file(&repo_path)? {
            return Ok(Cow::Owned(raw));
        }
    }
    Ok(Cow::Borrowed(embedded))
}

fn read_optional_file(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(raw) => Ok(Some(raw)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("failed to read '{}': {err}", path.display()),
        )),
    }
}

fn load_and_merge_toml(
    embedded: &str,
    overlay_path: &Path,
    identity_key: Option<(&str, Profile)>,
    label: &str,
) -> Result<String> {
    let mut base: toml::Value = toml::from_str(embedded).map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("invalid embedded {label}: {err}"),
        )
    })?;

    if let Some(overlay_raw) = read_optional_file(overlay_path)? {
        let overlay: toml::Value = toml::from_str(&overlay_raw).map_err(|err| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "failed to parse overlay '{}': {err}",
                    overlay_path.display()
                ),
            )
        })?;

        if let Some((key, expected_profile)) = identity_key {
            check_toml_overlay_identity(&overlay, key, expected_profile, overlay_path)?;
        }

        deep_merge_toml(&mut base, overlay);
    }

    toml::to_string(&base).map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("failed to serialize merged {label}: {err}"),
        )
    })
}

fn check_toml_overlay_identity(
    overlay: &toml::Value,
    key: &str,
    expected: Profile,
    path: &Path,
) -> Result<()> {
    let Some(table) = overlay.as_table() else {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("overlay '{}' must be a TOML table", path.display()),
        ));
    };

    let Some(val) = table.get(key) else {
        return Ok(());
    };

    let Some(raw) = val.as_str() else {
        return Err(MaestroError::new(
            ErrorCode::ProfileMismatch,
            format!(
                "overlay '{}' cannot change '{key}' from '{expected}'",
                path.display()
            ),
        ));
    };

    if raw != expected.as_str() {
        return Err(MaestroError::new(
            ErrorCode::ProfileMismatch,
            format!(
                "overlay '{}' sets {key}='{raw}', expected '{expected}'",
                path.display()
            ),
        ));
    }

    Ok(())
}

fn load_and_merge_yaml(embedded: &str, overlay_path: &Path) -> Result<String> {
    let mut base: serde_yaml::Value = serde_yaml::from_str(embedded).map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("invalid embedded router.yaml: {err}"),
        )
    })?;

    if let Some(overlay_raw) = read_optional_file(overlay_path)? {
        let overlay: serde_yaml::Value = serde_yaml::from_str(&overlay_raw).map_err(|err| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "failed to parse overlay '{}': {err}",
                    overlay_path.display()
                ),
            )
        })?;

        if !overlay.is_null() {
            if !overlay.is_mapping() {
                return Err(MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    format!(
                        "overlay '{}' must be a YAML mapping",
                        overlay_path.display()
                    ),
                ));
            }
            deep_merge_yaml(&mut base, overlay);
        }
    }

    serde_yaml::to_string(&base).map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("failed to serialize merged router.yaml: {err}"),
        )
    })
}

fn deep_merge_toml(base: &mut toml::Value, overlay: toml::Value) {
    match (base, overlay) {
        (toml::Value::Table(base_map), toml::Value::Table(overlay_map)) => {
            for (k, v) in overlay_map {
                match base_map.get_mut(&k) {
                    Some(existing) => deep_merge_toml(existing, v),
                    None => {
                        base_map.insert(k, v);
                    }
                }
            }
        }
        (slot, replacement) => {
            *slot = replacement;
        }
    }
}

fn deep_merge_yaml(base: &mut serde_yaml::Value, overlay: serde_yaml::Value) {
    match (base, overlay) {
        (serde_yaml::Value::Mapping(base_map), serde_yaml::Value::Mapping(overlay_map)) => {
            for (k, v) in overlay_map {
                match base_map.get_mut(&k) {
                    Some(existing) => deep_merge_yaml(existing, v),
                    None => {
                        base_map.insert(k, v);
                    }
                }
            }
        }
        (slot, replacement) => {
            *slot = replacement;
        }
    }
}
