use std::fs;
use std::io::Read as _;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use maestro_core::{ErrorCode, MaestroError, Profile, Result};
use serde::{Deserialize, Serialize};

use crate::transport::AllowedTarget;

pub const JIRA_CONFIG_FILE: &str = "jira.toml";
pub const JIRA_TOKEN_FILE: &str = "jira.token";
pub const DEFAULT_PROJECTS: &[&str] = &["PROJ", "DEMO", "TASK"];

const MAX_CONFIG_BYTES: u64 = 64 * 1024;
const MAX_TOKEN_BYTES: u64 = 16 * 1024;
const REQUIRED_FILE_MODE: u32 = 0o600;

/// Authentication mode selected in `jira.toml` or during `jira login` (spec 0004 §10 E4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthKind {
    Classic,
    Scoped,
}

impl AuthKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Classic => "classic",
            Self::Scoped => "scoped",
        }
    }
}

/// Validated Jira authentication parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JiraAuth {
    Classic,
    Scoped { cloud_id: String },
}

impl JiraAuth {
    pub fn kind(&self) -> AuthKind {
        match self {
            Self::Classic => AuthKind::Classic,
            Self::Scoped { .. } => AuthKind::Scoped,
        }
    }
}

/// Validated Jira configuration loaded from `~/.config/maestro/work/jira.toml`.
///
/// Never stores the API token in memory (only the validated `token_file` path).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JiraConfig {
    pub site: String,
    pub email: String,
    pub projects: Vec<String>,
    pub token_file: PathBuf,
    pub jql: Option<String>,
    pub acceptance_field: Option<String>,
    pub auth: JiraAuth,
    config_dir: PathBuf,
}

impl JiraConfig {
    /// Constructs a `JiraConfig` directly (useful for tests or programmatic wiring).
    pub fn new(
        site: impl Into<String>,
        email: impl Into<String>,
        projects: Vec<String>,
        token_file: PathBuf,
        auth: JiraAuth,
    ) -> Self {
        let config_dir = token_file
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        Self {
            site: site.into(),
            email: email.into(),
            projects,
            token_file,
            jql: None,
            acceptance_field: None,
            auth,
            config_dir,
        }
    }

    pub fn with_jql(mut self, jql: impl Into<String>) -> Self {
        self.jql = Some(jql.into());
        self
    }

    pub fn with_acceptance_field(mut self, field: impl Into<String>) -> Self {
        self.acceptance_field = Some(field.into());
        self
    }

    /// Loads and validates `jira.toml` from `config_dir` (work profile only).
    pub fn load(config_dir: &Path, profile: Profile) -> Result<Self> {
        let home = dirs::home_dir().or_else(|| std::env::var_os("HOME").map(PathBuf::from));
        Self::load_with_home(config_dir, profile, home.as_deref())
    }

    /// Loads and validates `jira.toml` using an explicit `home` directory for `~` expansion.
    pub fn load_with_home(
        config_dir: &Path,
        profile: Profile,
        home: Option<&Path>,
    ) -> Result<Self> {
        ensure_work_profile(profile)?;

        let config_path = config_dir.join(JIRA_CONFIG_FILE);
        let raw_str = read_private_file(&config_path, MAX_CONFIG_BYTES)?;

        let raw: RawJiraConfig = toml::from_str(&raw_str).map_err(|err| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("invalid TOML in {JIRA_CONFIG_FILE}: {err}"),
            )
        })?;

        let site = validate_site(&raw.site)?;
        let email = validate_email(&raw.email)?;

        if raw.projects.is_empty() {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                "jira.toml debe definir al menos un proyecto en 'projects'",
            ));
        }
        let mut projects = Vec::with_capacity(raw.projects.len());
        for project in &raw.projects {
            projects.push(validate_project_key(project)?);
        }

        let auth = resolve_auth(raw.auth, raw.cloud_id.as_deref())?;

        let jql = raw
            .jql
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let acceptance_field = match raw.acceptance_field.as_deref().map(str::trim) {
            Some(trimmed) if !trimmed.is_empty() => Some(validate_field_id(trimmed)?),
            _ => None,
        };

        let token_file = resolve_token_path(raw.token_file.as_deref(), config_dir, home)?;

        // If token_file already exists (including broken symlinks), verify its mode, owner,
        // and non-symlink status immediately (criterion 27 & E9).
        match fs::symlink_metadata(&token_file) {
            Ok(_) => {
                let _ = open_private_file(&token_file)?;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    format!("failed to inspect {}: {err}", token_file.display()),
                ));
            }
        }

        Ok(Self {
            site,
            email,
            projects,
            token_file,
            jql,
            acceptance_field,
            auth,
            config_dir: config_dir.to_path_buf(),
        })
    }

    /// Opens `token_file` with `O_NOFOLLOW`, validates containment, owner=uid and mode `0600`,
    /// and returns the trimmed token.
    pub fn read_token(&self) -> Result<String> {
        verify_path_within_dir(&self.token_file, &self.config_dir)?;
        let raw = read_private_file(&self.token_file, MAX_TOKEN_BYTES)?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "{} está vacío; ejecutá jira login",
                    self.token_file.display()
                ),
            ));
        }
        if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "{} contiene caracteres de control inválidos",
                    self.token_file.display()
                ),
            ));
        }
        Ok(trimmed.to_string())
    }

    /// Returns the default JQL query from `jira.toml` or derived from `projects` (§4.1).
    pub fn default_jql(&self) -> String {
        if let Some(ref custom) = self.jql {
            return custom.clone();
        }
        format!(
            "assignee = currentUser() AND project in ({}) AND statusCategory != Done ORDER BY updated DESC",
            self.projects.join(", ")
        )
    }

    /// Validates an issue key syntax and checks that its project is in `self.projects` (E14).
    pub fn check_issue_key(&self, key: &str) -> Result<()> {
        let valid = validate_issue_key(key)?;
        let project = issue_project_key(&valid).unwrap_or("");
        if !self.projects.iter().any(|allowed| allowed == project) {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "el ticket '{valid}' pertenece al proyecto '{project}', fuera de projects ({}) en jira.toml",
                    self.projects.join(", ")
                ),
            ));
        }
        Ok(())
    }

    /// Returns the single allowed host + path prefix for API calls under this config (E4).
    pub fn allowed_target(&self) -> AllowedTarget {
        match &self.auth {
            JiraAuth::Classic => AllowedTarget {
                host: self.site.clone(),
                path_prefix: "/rest/api/3/".to_string(),
            },
            JiraAuth::Scoped { cloud_id } => AllowedTarget {
                host: "api.atlassian.com".to_string(),
                path_prefix: format!("/ex/jira/{cloud_id}/"),
            },
        }
    }

    /// Returns the HTTPS base URL for Jira REST v3 endpoints.
    pub fn base_url(&self) -> String {
        match &self.auth {
            JiraAuth::Classic => format!("https://{}", self.site),
            JiraAuth::Scoped { cloud_id } => {
                format!("https://api.atlassian.com/ex/jira/{cloud_id}")
            }
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawJiraConfig {
    site: String,
    email: String,
    projects: Vec<String>,
    token_file: Option<String>,
    jql: Option<String>,
    acceptance_field: Option<String>,
    auth: Option<AuthKind>,
    cloud_id: Option<String>,
}

/// Ensures Jira is only ever accessed under `Profile::Work` (spec 0004 §4.1 & criterion 25).
pub fn ensure_work_profile(profile: Profile) -> Result<()> {
    if profile != Profile::Work {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            "Jira solo en perfil work",
        ));
    }
    Ok(())
}

/// Validates a Jira Cloud host against `^[a-z0-9-]+\.atlassian\.net$` (E14).
pub fn validate_site(site: &str) -> Result<String> {
    let Some(prefix) = site.strip_suffix(".atlassian.net") else {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("site inválido '{site}': debe ser un host '<org>.atlassian.net' sin esquema"),
        ));
    };

    if prefix.is_empty()
        || prefix.starts_with('-')
        || prefix.ends_with('-')
        || !prefix
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("site inválido '{site}': debe cumplir ^[a-z0-9-]+\\.atlassian\\.net$"),
        ));
    }

    Ok(site.to_string())
}

/// Validates the Atlassian account email used for Basic auth.
pub fn validate_email(email: &str) -> Result<String> {
    let trimmed = email.trim();
    if trimmed.is_empty()
        || trimmed.contains(':')
        || trimmed.chars().any(char::is_whitespace)
        || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            "email inválido en configuración de Jira",
        ));
    }
    let Some((local, domain)) = trimmed.split_once('@') else {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            "email inválido en configuración de Jira (falta '@')",
        ));
    };
    if local.is_empty() || domain.is_empty() || domain.contains('@') {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            "email inválido en configuración de Jira",
        ));
    }
    Ok(trimmed.to_string())
}

/// Validates a Jira Cloud `cloud_id` path segment (UUID / alphanumeric + hyphens).
pub fn validate_cloud_id(cloud_id: &str) -> Result<String> {
    let trimmed = cloud_id.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || !trimmed
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("cloud_id inválido '{trimmed}'"),
        ));
    }
    Ok(trimmed.to_string())
}

/// Validates a Jira project key against `^[A-Z][A-Z0-9]+$`.
pub fn validate_project_key(key: &str) -> Result<String> {
    let bytes = key.as_bytes();
    if bytes.len() < 2
        || !bytes[0].is_ascii_uppercase()
        || !bytes[1..]
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("proyecto Jira inválido '{key}': debe cumplir ^[A-Z][A-Z0-9]+$"),
        ));
    }
    Ok(key.to_string())
}

/// Validates a Jira issue key against `^[A-Z][A-Z0-9]+-[0-9]+$` (§4.3 & E14).
pub fn validate_issue_key(key: &str) -> Result<String> {
    let Some((project, number)) = key.split_once('-') else {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("clave de ticket inválida '{key}': debe cumplir ^[A-Z][A-Z0-9]+-[0-9]+$"),
        ));
    };
    validate_project_key(project).map_err(|_| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("clave de ticket inválida '{key}': debe cumplir ^[A-Z][A-Z0-9]+-[0-9]+$"),
        )
    })?;
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("clave de ticket inválida '{key}': debe cumplir ^[A-Z][A-Z0-9]+-[0-9]+$"),
        ));
    }
    Ok(key.to_string())
}

/// Returns the project prefix of a valid Jira issue key (e.g. `"PROJ"` from `"PROJ-123"`).
pub fn issue_project_key(key: &str) -> Option<&str> {
    if validate_issue_key(key).is_err() {
        return None;
    }
    key.split_once('-').map(|(project, _)| project)
}

/// Validates a Jira field id (e.g. `customfield_10042`).
pub fn validate_field_id(field_id: &str) -> Result<String> {
    if field_id.is_empty()
        || field_id.len() > 128
        || !field_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("acceptance_field inválido '{field_id}'"),
        ));
    }
    Ok(field_id.to_string())
}

fn resolve_auth(auth: Option<AuthKind>, cloud_id: Option<&str>) -> Result<JiraAuth> {
    let cleaned_cloud_id = cloud_id.map(str::trim).filter(|s| !s.is_empty());
    match (auth, cleaned_cloud_id) {
        (Some(AuthKind::Scoped), Some(cid)) => Ok(JiraAuth::Scoped {
            cloud_id: validate_cloud_id(cid)?,
        }),
        (Some(AuthKind::Scoped), None) => Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            "auth = 'scoped' requiere 'cloud_id' en jira.toml",
        )),
        (Some(AuthKind::Classic), Some(_)) => Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            "'cloud_id' solo aplica cuando auth = 'scoped'",
        )),
        (Some(AuthKind::Classic), None) => Ok(JiraAuth::Classic),
        (None, Some(cid)) => Ok(JiraAuth::Scoped {
            cloud_id: validate_cloud_id(cid)?,
        }),
        (None, None) => Ok(JiraAuth::Classic),
    }
}

fn resolve_token_path(
    raw: Option<&str>,
    config_dir: &Path,
    home: Option<&Path>,
) -> Result<PathBuf> {
    let candidate = match raw {
        None => config_dir.join(JIRA_TOKEN_FILE),
        Some(spec) => {
            let trimmed = spec.trim();
            if trimmed.is_empty() {
                return Err(MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    "token_file no puede estar vacío",
                ));
            }
            expand_tilde(trimmed, config_dir, home)?
        }
    };
    verify_path_within_dir(&candidate, config_dir)?;
    Ok(candidate)
}

fn expand_tilde(raw: &str, config_dir: &Path, home: Option<&Path>) -> Result<PathBuf> {
    if let Some(rest) = raw.strip_prefix("~/") {
        let home_dir = home.ok_or_else(|| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                "no se pudo expandir '~' en token_file: falta HOME",
            )
        })?;
        return Ok(home_dir.join(rest));
    }
    if raw.starts_with('~') {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("token_file con '~' inválido '{raw}': usá '~/...'"),
        ));
    }
    let path = PathBuf::from(raw);
    if path.is_relative() {
        Ok(config_dir.join(path))
    } else {
        Ok(path)
    }
}

fn verify_path_within_dir(path: &Path, config_dir: &Path) -> Result<()> {
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "token_file '{}' no puede contener '..' ni salir de {}",
                path.display(),
                config_dir.display()
            ),
        ));
    }

    let Some(parent) = path.parent() else {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("token_file '{}' no tiene directorio padre", path.display()),
        ));
    };
    if path.file_name().is_none() {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "token_file '{}' no es una ruta de archivo válida",
                path.display()
            ),
        ));
    }

    let canon_cfg = fs::canonicalize(config_dir).map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "no se pudo resolver el directorio de config '{}': {err}",
                config_dir.display()
            ),
        )
    })?;
    let canon_parent = fs::canonicalize(parent).map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "token_file '{}' debe vivir dentro de {}: {err}",
                path.display(),
                config_dir.display()
            ),
        )
    })?;

    if !canon_parent.starts_with(&canon_cfg) {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "token_file '{}' debe vivir dentro de {}",
                path.display(),
                config_dir.display()
            ),
        ));
    }

    Ok(())
}

fn open_private_file(path: &Path) -> Result<fs::File> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    opts.custom_flags(libc::O_NOFOLLOW);

    let file = opts.open(path).map_err(|err| {
        #[cfg(unix)]
        if err.raw_os_error() == Some(libc::ELOOP) {
            return MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("{} no puede ser un symlink", path.display()),
            );
        }
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("no se pudo abrir {}: {err}", path.display()),
        )
    })?;

    let meta = file.metadata().map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("no se pudo inspeccionar {}: {err}", path.display()),
        )
    })?;

    if !meta.is_file() {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("{} debe ser un archivo regular", path.display()),
        ));
    }

    #[cfg(unix)]
    {
        let mode = meta.permissions().mode() & 0o777;
        if mode != REQUIRED_FILE_MODE {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "{} tiene permisos {:04o}, se requiere 0600 (chmod 600 {})",
                    path.display(),
                    mode,
                    path.display()
                ),
            ));
        }

        let owner = meta.uid();
        let expected_uid = current_euid();
        if owner != expected_uid {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "{} pertenece a uid {owner}, se esperaba uid {expected_uid}",
                    path.display()
                ),
            ));
        }
    }

    Ok(file)
}

fn read_private_file(path: &Path, max_bytes: u64) -> Result<String> {
    let file = open_private_file(path)?;
    let mut buf = Vec::new();
    let mut reader = file.take(max_bytes + 1);
    reader.read_to_end(&mut buf).map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("no se pudo leer {}: {err}", path.display()),
        )
    })?;
    if buf.len() as u64 > max_bytes {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("{} excede el tamaño máximo permitido", path.display()),
        ));
    }
    String::from_utf8(buf).map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("{} no es UTF-8 válido: {err}", path.display()),
        )
    })
}

#[cfg(unix)]
fn current_euid() -> u32 {
    // SAFETY: `geteuid` has no preconditions and always succeeds.
    unsafe { libc::geteuid() }
}
