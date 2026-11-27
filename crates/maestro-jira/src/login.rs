use std::fs;
use std::io::Write as _;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use maestro_core::{ErrorCode, MaestroError, Profile, Result};
use serde::Serialize;
use serde_json::Value;

use crate::config::{
    validate_cloud_id, validate_email, validate_project_key, validate_site, AuthKind, JiraConfig,
    DEFAULT_PROJECTS, JIRA_CONFIG_FILE, JIRA_TOKEN_FILE,
};
use crate::transport::{validate_request_url, AllowedTarget, HttpTransport, UreqTransport};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Parameters for [`login_with`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginOptions {
    pub email: String,
    pub site: String,
    pub auth: AuthKind,
    pub projects: Option<Vec<String>>,
    pub force: bool,
}

/// Non-secret summary returned by [`login`] / [`login_with`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginResult {
    pub config_path: PathBuf,
    pub token_path: PathBuf,
    pub auth: AuthKind,
    pub cloud_id: Option<String>,
}

#[derive(Debug, Serialize)]
struct StoredJiraConfig {
    site: String,
    email: String,
    projects: Vec<String>,
    token_file: String,
    auth: AuthKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    cloud_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    jql: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    acceptance_field: Option<String>,
}

/// Performs Jira login against the real HTTPS transport (`force = false`, `O_EXCL` on token file).
pub fn login<F>(
    cfg_dir: &Path,
    email: &str,
    site: &str,
    auth: AuthKind,
    token_reader: F,
) -> Result<LoginResult>
where
    F: FnOnce() -> Result<String>,
{
    let transport = UreqTransport::for_site(site)?;
    let opts = LoginOptions {
        email: email.to_string(),
        site: site.to_string(),
        auth,
        projects: None,
        force: false,
    };
    login_with(cfg_dir, &opts, &transport, token_reader)
}

/// Writes `jira.token` (`0600`, `O_EXCL` unless `opts.force`) and `jira.toml` (`0600`).
///
/// For `AuthKind::Scoped`, resolves `cloud_id` via `GET https://<site>/_edge/tenant_info`
/// through `transport` without sending the token.
pub fn login_with<F>(
    cfg_dir: &Path,
    opts: &LoginOptions,
    transport: &dyn HttpTransport,
    token_reader: F,
) -> Result<LoginResult>
where
    F: FnOnce() -> Result<String>,
{
    let site = validate_site(&opts.site)?;
    let email = validate_email(&opts.email)?;

    ensure_private_dir(cfg_dir)?;

    let token_path = cfg_dir.join(JIRA_TOKEN_FILE);
    let config_path = cfg_dir.join(JIRA_CONFIG_FILE);

    reject_if_symlink(&token_path)?;
    reject_if_symlink(&config_path)?;

    if !opts.force && fs::symlink_metadata(&token_path).is_ok() {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "{} ya existe; usá --force para reemplazarlo",
                token_path.display()
            ),
        ));
    }

    // Preserve existing projects / jql / acceptance_field when re-authenticating.
    let existing = JiraConfig::load(cfg_dir, Profile::Work).ok();

    let projects = match &opts.projects {
        Some(list) if !list.is_empty() => {
            let mut valid = Vec::with_capacity(list.len());
            for p in list {
                valid.push(validate_project_key(p)?);
            }
            valid
        }
        Some(_) => {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                "la lista de proyectos no puede estar vacía",
            ));
        }
        None => existing
            .as_ref()
            .map(|c| c.projects.clone())
            .unwrap_or_else(|| DEFAULT_PROJECTS.iter().map(|s| (*s).to_string()).collect()),
    };

    let raw_token = token_reader()?;
    let token = raw_token.trim().to_string();
    if token.is_empty() {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            "el token de Jira no puede estar vacío",
        ));
    }
    if token.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            "el token de Jira contiene caracteres de control inválidos",
        ));
    }

    let cloud_id = match opts.auth {
        AuthKind::Classic => None,
        AuthKind::Scoped => Some(resolve_cloud_id(&site, transport)?),
    };

    let stored = StoredJiraConfig {
        site,
        email,
        projects,
        token_file: token_path.to_string_lossy().into_owned(),
        auth: opts.auth,
        cloud_id: cloud_id.clone(),
        jql: existing.as_ref().and_then(|c| c.jql.clone()),
        acceptance_field: existing.as_ref().and_then(|c| c.acceptance_field.clone()),
    };

    let toml_body = toml::to_string_pretty(&stored).map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("no se pudo serializar {JIRA_CONFIG_FILE}: {err}"),
        )
    })?;

    let token_payload = format!("{token}\n");
    if opts.force {
        write_private_atomic(cfg_dir, &token_path, token_payload.as_bytes())?;
    } else {
        write_private_exclusive(&token_path, token_payload.as_bytes())?;
    }

    write_private_atomic(cfg_dir, &config_path, toml_body.as_bytes())?;

    Ok(LoginResult {
        config_path,
        token_path,
        auth: opts.auth,
        cloud_id,
    })
}

/// Resolves the Atlassian Cloud tenant `cloudId` via `GET https://<site>/_edge/tenant_info` (E4).
pub fn resolve_cloud_id(site: &str, transport: &dyn HttpTransport) -> Result<String> {
    let valid_site = validate_site(site)?;
    let url = format!("https://{valid_site}/_edge/tenant_info");
    let allowed = AllowedTarget {
        host: valid_site,
        path_prefix: "/_edge/tenant_info".to_string(),
    };
    validate_request_url(&url, &allowed)?;

    let headers = vec![("Accept".to_string(), "application/json".to_string())];
    let resp = transport.get(&url, &headers)?;
    if (300..400).contains(&resp.status) {
        return Err(MaestroError::new(
            ErrorCode::Network,
            format!(
                "redirect HTTP {} bloqueado al resolver tenant_info",
                resp.status
            ),
        ));
    }
    if !(200..300).contains(&resp.status) {
        return Err(MaestroError::new(
            ErrorCode::Network,
            format!("tenant_info devolvió HTTP {}", resp.status),
        ));
    }

    let json: Value = serde_json::from_str(&resp.body).map_err(|err| {
        MaestroError::new(
            ErrorCode::OutputInvalid,
            format!("tenant_info devolvió JSON inválido: {err}"),
        )
    })?;
    let raw_id = json.get("cloudId").and_then(Value::as_str).ok_or_else(|| {
        MaestroError::new(ErrorCode::OutputInvalid, "tenant_info no incluyó 'cloudId'")
    })?;
    validate_cloud_id(raw_id)
}

fn ensure_private_dir(dir: &Path) -> Result<()> {
    if !dir.exists() {
        fs::create_dir_all(dir).map_err(|err| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("no se pudo crear el directorio {}: {err}", dir.display()),
            )
        })?;
        #[cfg(unix)]
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|err| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("no se pudo aplicar 0700 a {}: {err}", dir.display()),
            )
        })?;
    }
    Ok(())
}

fn reject_if_symlink(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("{} es un symlink; rechazado", path.display()),
        )),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("no se pudo inspeccionar {}: {err}", path.display()),
        )),
    }
}

fn write_private_exclusive(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        opts.mode(0o600);
        opts.custom_flags(libc::O_NOFOLLOW);
    }

    let mut file = opts.open(path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::AlreadyExists {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "{} ya existe; usá --force para reemplazarlo",
                    path.display()
                ),
            )
        } else {
            MaestroError::new(
                ErrorCode::StoreError,
                format!("no se pudo crear {}: {err}", path.display()),
            )
        }
    })?;

    write_and_sync_0600(&mut file, path, bytes)
}

fn write_private_atomic(dir: &Path, target: &Path, bytes: &[u8]) -> Result<()> {
    reject_if_symlink(target)?;

    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let base_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("jira");
    let tmp_path = dir.join(format!(".{base_name}.tmp.{pid}.{seq}"));

    if let Err(err) = write_private_exclusive(&tmp_path, bytes) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = reject_if_symlink(target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    fs::rename(&tmp_path, target).map_err(|err| {
        let _ = fs::remove_file(&tmp_path);
        MaestroError::new(
            ErrorCode::StoreError,
            format!("no se pudo reemplazar {}: {err}", target.display()),
        )
    })
}

fn write_and_sync_0600(file: &mut fs::File, path: &Path, bytes: &[u8]) -> Result<()> {
    #[cfg(unix)]
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|err| {
            MaestroError::new(
                ErrorCode::StoreError,
                format!("no se pudo fijar 0600 en {}: {err}", path.display()),
            )
        })?;
    file.write_all(bytes).map_err(|err| {
        MaestroError::new(
            ErrorCode::StoreError,
            format!("no se pudo escribir {}: {err}", path.display()),
        )
    })?;
    file.sync_all().map_err(|err| {
        MaestroError::new(
            ErrorCode::StoreError,
            format!("no se pudo sincronizar {}: {err}", path.display()),
        )
    })?;
    Ok(())
}
