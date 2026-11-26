use std::fmt;
use std::fs;
use std::io::Write as _;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use maestro_core::{ErrorCode, MaestroError, Profile, Result};
use serde::{Deserialize, Serialize};

use crate::topic::{generate_topic, is_valid_topic};

pub const DEFAULT_SERVER: &str = "https://ntfy.sh";
const NOTIFY_FILE_NAME: &str = "notify.toml";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Detail {
    Minimal,
    Names,
}

impl Detail {
    pub fn default_for(profile: Profile) -> Self {
        match profile {
            Profile::Work => Self::Minimal,
            Profile::Personal => Self::Names,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Names => "names",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct NotifyConfig {
    pub enabled: bool,
    pub server: String,
    pub topic: String,
    pub detail: Detail,
    token: Option<String>,
}

impl NotifyConfig {
    pub fn new(
        enabled: bool,
        server: impl Into<String>,
        topic: impl Into<String>,
        detail: Detail,
        token: Option<String>,
    ) -> Self {
        Self {
            enabled,
            server: server.into(),
            topic: topic.into(),
            detail,
            token,
        }
    }

    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }

    pub(crate) fn token(&self) -> Option<&str> {
        self.token.as_deref()
    }
}

impl fmt::Debug for NotifyConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let token_redacted = self.token.as_ref().map(|_| "***");
        f.debug_struct("NotifyConfig")
            .field("enabled", &self.enabled)
            .field("server", &self.server)
            .field("topic", &"***")
            .field("detail", &self.detail)
            .field("token", &token_redacted)
            .finish()
    }
}

#[derive(Debug, Deserialize)]
struct RawNotifyConfig {
    #[serde(default = "default_enabled")]
    enabled: bool,
    #[serde(default = "default_server")]
    server: String,
    topic: String,
    detail: Option<Detail>,
    token: Option<String>,
}

fn default_enabled() -> bool {
    true
}

fn default_server() -> String {
    DEFAULT_SERVER.to_string()
}

pub fn validate_server_url(server: &str) -> Result<String> {
    let trimmed = server.trim().trim_end_matches('/');
    if let Some(rest) = trimmed.strip_prefix("https://") {
        let host_port = rest.split('/').next().unwrap_or("");
        let host = strip_port(host_port);
        if host.is_empty() {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                "ntfy server URL must include a host",
            ));
        }
        return Ok(trimmed.to_string());
    }

    if let Some(rest) = trimmed.strip_prefix("http://") {
        let host_port = rest.split('/').next().unwrap_or("");
        let host = strip_port(host_port);
        if host == "127.0.0.1" || host == "localhost" {
            return Ok(trimmed.to_string());
        }
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("ntfy server '{trimmed}' must use https:// (http:// is only allowed for 127.0.0.1 or localhost)"),
        ));
    }

    Err(MaestroError::new(
        ErrorCode::ConfigInvalid,
        format!("invalid ntfy server URL '{trimmed}': expected https://..."),
    ))
}

fn strip_port(host_port: &str) -> &str {
    match host_port.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => host,
        _ => host_port,
    }
}

pub fn load_or_init(profile_config_dir: &Path, profile: Profile) -> Result<NotifyConfig> {
    ensure_private_dir(profile_config_dir)?;
    let path = profile_config_dir.join(NOTIFY_FILE_NAME);

    if path.exists() {
        return read_existing(&path, profile);
    }

    let topic = generate_topic()?;
    let detail = Detail::default_for(profile);
    let server = DEFAULT_SERVER.to_string();
    let content = format!(
        "# generado por maestro; NO commitear\nenabled = true\nserver = \"{server}\"\ntopic = \"{topic}\"\ndetail = \"{}\"\n# token = \"…\"                     # opcional (servidor propio); nunca se loguea\n",
        detail.as_str()
    );

    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    opts.mode(0o600);

    match opts.open(&path) {
        Ok(mut file) => {
            file.write_all(content.as_bytes()).map_err(|err| {
                MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    format!("failed to write {}: {err}", path.display()),
                )
            })?;
            file.sync_all().map_err(|err| {
                MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    format!("failed to sync {}: {err}", path.display()),
                )
            })?;
            Ok(NotifyConfig::new(true, server, topic, detail, None))
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            read_existing(&path, profile)
        }
        Err(err) => Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("failed to create {}: {err}", path.display()),
        )),
    }
}

fn ensure_private_dir(dir: &Path) -> Result<()> {
    if !dir.exists() {
        fs::create_dir_all(dir).map_err(|err| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("failed to create directory {}: {err}", dir.display()),
            )
        })?;
        #[cfg(unix)]
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|err| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("failed to set permissions 0700 on {}: {err}", dir.display()),
            )
        })?;
    }
    Ok(())
}

fn read_existing(path: &Path, profile: Profile) -> Result<NotifyConfig> {
    check_private_file_mode(path)?;

    let raw_str = fs::read_to_string(path).map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("failed to read {}: {err}", path.display()),
        )
    })?;
    let raw: RawNotifyConfig = toml::from_str(&raw_str).map_err(|err| {
        let message = match err.span() {
            Some(span) => {
                let line = line_number_for_offset(&raw_str, span.start);
                format!("invalid TOML in {NOTIFY_FILE_NAME} (line {line})")
            }
            None => format!("invalid TOML in {NOTIFY_FILE_NAME}"),
        };
        MaestroError::new(ErrorCode::ConfigInvalid, message)
    })?;

    if !is_valid_topic(&raw.topic) {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("invalid ntfy topic in {}", path.display()),
        ));
    }

    let server = validate_server_url(&raw.server)?;
    let detail = raw.detail.unwrap_or_else(|| Detail::default_for(profile));
    let token = raw.token.filter(|t| !t.trim().is_empty());

    Ok(NotifyConfig::new(
        raw.enabled,
        server,
        raw.topic,
        detail,
        token,
    ))
}

fn check_private_file_mode(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        let meta = fs::metadata(path).map_err(|err| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("failed to stat {}: {err}", path.display()),
            )
        })?;
        let mode = meta.permissions().mode() & 0o777;
        if (mode & 0o077) != 0 {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "{} has overly open permissions ({:04o}); run: chmod 600 {}",
                    path.display(),
                    mode,
                    path.display()
                ),
            ));
        }
    }
    Ok(())
}

fn line_number_for_offset(src: &str, offset: usize) -> usize {
    let clamped = offset.min(src.len());
    let mut line = 1usize;
    for &b in &src.as_bytes()[..clamped] {
        if b == b'\n' {
            line += 1;
        }
    }
    line
}
