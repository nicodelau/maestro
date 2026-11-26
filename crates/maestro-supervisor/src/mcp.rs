use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use maestro_core::{ErrorCode, JobId, MaestroError, ProfileGuard, Result, StepId};
use serde_json::{Map, Value};

/// In-memory representation of a profile's `mcp.json` server catalog.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpCatalog {
    servers: BTreeMap<String, Value>,
}

impl McpCatalog {
    /// Creates an empty MCP server catalog.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Creates a catalog from an explicit map of server definitions.
    pub fn from_servers(servers: BTreeMap<String, Value>) -> Self {
        Self { servers }
    }

    /// Parses a Claude-format `mcp.json` string (`{"mcpServers": {...}}`).
    pub fn from_json_str(raw: &str) -> Result<Self> {
        let root: Value = serde_json::from_str(raw).map_err(|err| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("failed to parse mcp.json: {err}"),
            )
        })?;

        let servers_obj = root
            .get("mcpServers")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    "mcp.json must contain a 'mcpServers' object",
                )
            })?;

        let mut servers = BTreeMap::new();
        for (k, v) in servers_obj {
            servers.insert(k.clone(), v.clone());
        }
        Ok(Self { servers })
    }

    /// Loads a `mcp.json` file from disk, returning `ConfigInvalid` if missing or malformed.
    pub fn from_file(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path).map_err(|err| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("failed to read mcp.json '{}': {err}", path.display()),
            )
        })?;
        Self::from_json_str(&raw)
    }

    /// Loads `mcp.json` if present, or returns an empty catalog if the file does not exist.
    pub fn load_or_empty(path: &Path) -> Result<Self> {
        match fs::read_to_string(path) {
            Ok(raw) => Self::from_json_str(&raw),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::empty()),
            Err(err) => Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("failed to read mcp.json '{}': {err}", path.display()),
            )),
        }
    }
}

/// Writes `<state_dir>/mcp/<job>-<step>.json` with only the allowlisted & declared servers and mode `0600`.
pub fn write_step_mcp_config(
    state_dir: &Path,
    job: &JobId,
    step: &StepId,
    catalog: &McpCatalog,
    declared: &[String],
    guard: &ProfileGuard,
) -> Result<PathBuf> {
    let mut selected = Map::new();
    for name in declared {
        guard.check_mcp(name)?;
        let def = catalog.servers.get(name).ok_or_else(|| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("declared MCP server '{name}' not found in profile mcp.json catalog"),
            )
        })?;
        selected.insert(name.clone(), def.clone());
    }

    let mut root = Map::new();
    root.insert("mcpServers".to_string(), Value::Object(selected));
    let payload = serde_json::to_string_pretty(&Value::Object(root)).map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("failed to serialize step mcp config: {err}"),
        )
    })?;

    let mcp_dir = state_dir.join("mcp");
    fs::create_dir_all(&mcp_dir).map_err(|err| {
        MaestroError::new(
            ErrorCode::StoreError,
            format!("failed to create mcp dir '{}': {err}", mcp_dir.display()),
        )
    })?;

    let file_path = mcp_dir.join(format!("{}-{}.json", job.as_str(), step.as_str()));
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&file_path)
        .map_err(|err| {
            MaestroError::new(
                ErrorCode::StoreError,
                format!(
                    "failed to open step mcp config '{}': {err}",
                    file_path.display()
                ),
            )
        })?;

    file.write_all(payload.as_bytes()).map_err(|err| {
        MaestroError::new(
            ErrorCode::StoreError,
            format!(
                "failed to write step mcp config '{}': {err}",
                file_path.display()
            ),
        )
    })?;

    fs::set_permissions(&file_path, fs::Permissions::from_mode(0o600)).map_err(|err| {
        MaestroError::new(
            ErrorCode::StoreError,
            format!(
                "failed to set 0600 permissions on '{}': {err}",
                file_path.display()
            ),
        )
    })?;

    Ok(file_path)
}
