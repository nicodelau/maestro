use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Write as _};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use maestro_core::{ErrorCode, JobId, MaestroError, Profile, ProjectId, Result};
use serde::{Deserialize, Serialize};

/// Compile-time path to the Maestro workspace root (`crates/maestro-cli/../..`).
pub const COMPILED_MAESTRO_HOME: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// User-facing Spanish error when a blocked job's original request file is missing.
pub const REQUEST_GONE_MSG: &str =
    "el pedido original ya no está; volvé a escribirlo con i en la TUI";

const REQUEST_REF_MAX_BYTES: u64 = 64 * 1024;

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

    pub fn requests_dir(&self) -> PathBuf {
        self.state_root.join("requests")
    }

    pub fn request_ref_file(&self, job: &JobId) -> PathBuf {
        self.requests_dir().join(format!("{}.ref", job.as_str()))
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

/// Private JSON payload stored inside `<state_root>/requests/<job>.ref` (`0600`).
///
/// Never stores raw `request` text: `request_file` is only a relative path inside `requests/`,
/// and `inputs` contains only non-request `key=value` CLI inputs needed to replay the workflow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SavedJobRef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    request_file: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    inputs: Vec<String>,
}

/// Resolved contents of `<state_root>/requests/<job>.ref`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedJobRef {
    pub request_file: Option<PathBuf>,
    pub request_file_missing: bool,
    pub inputs: Vec<String>,
}

/// Returns the current process effective UID on Unix without using `unsafe`.
#[cfg(unix)]
pub fn current_effective_uid() -> Option<u32> {
    if let Ok(status) = fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Uid:") {
                if let Some(euid) = rest.split_whitespace().nth(1).and_then(|s| s.parse().ok()) {
                    return Some(euid);
                }
            }
        }
    }
    fs::metadata("/proc/self").ok().map(|m| m.uid())
}

/// Ensures `dir` exists as a real directory (never a symlink) with mode `0700` on Unix.
pub fn ensure_strict_dir(dir: &Path, label: &str) -> Result<()> {
    reject_symlink_dir(dir, label)?;
    fs::create_dir_all(dir).map_err(|err| {
        MaestroError::new(
            ErrorCode::StoreError,
            format!("failed to create {label} dir '{}': {err}", dir.display()),
        )
    })?;
    reject_symlink_dir(dir, label)?;
    #[cfg(unix)]
    {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|err| {
            MaestroError::new(
                ErrorCode::StoreError,
                format!(
                    "failed to set permissions on {label} dir '{}': {err}",
                    dir.display()
                ),
            )
        })?;
    }
    Ok(())
}

fn reject_symlink_dir(dir: &Path, label: &str) -> Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(MaestroError::new(
                    ErrorCode::PolicyDenied,
                    format!("{label} dir '{}' must not be a symlink", dir.display()),
                ));
            }
            if !meta.file_type().is_dir() {
                return Err(MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    format!("{label} path '{}' must be a directory", dir.display()),
                ));
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(MaestroError::new(
            ErrorCode::StoreError,
            format!("failed to inspect {label} dir '{}': {err}", dir.display()),
        )),
    }
}

fn is_request_kv(kv: &str) -> bool {
    matches!(kv.split_once('='), Some((key, _)) if key.trim() == "request")
}

/// Records private retry metadata for `job` in `<state_root>/requests/<job>.ref`
/// (`0600`, inside `0700` non-symlink `requests/`).
///
/// Stores only the relative path to `request_file` (never request contents) and non-request
/// `key=value` inputs, and is never emitted to the event log.
pub fn write_job_ref(
    paths: &ConfigPaths,
    job: &JobId,
    request_file: Option<&Path>,
    non_request_inputs: &[String],
) -> Result<PathBuf> {
    let req_dir = paths.requests_dir();
    ensure_strict_dir(&req_dir, "requests")?;

    let rel_request_file = if let Some(rf) = request_file {
        let rf_meta = fs::symlink_metadata(rf).map_err(|err| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("failed to inspect request file '{}': {err}", rf.display()),
            )
        })?;
        if rf_meta.file_type().is_symlink() {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                format!("request file '{}' must not be a symlink", rf.display()),
            ));
        }

        let canon_dir = fs::canonicalize(&req_dir).map_err(|err| {
            MaestroError::new(
                ErrorCode::StoreError,
                format!(
                    "failed to resolve requests dir '{}': {err}",
                    req_dir.display()
                ),
            )
        })?;
        let canon_file = fs::canonicalize(rf).map_err(|err| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("failed to resolve request file '{}': {err}", rf.display()),
            )
        })?;
        let rel = canon_file.strip_prefix(&canon_dir).map_err(|_| {
            MaestroError::new(
                ErrorCode::PolicyDenied,
                format!(
                    "request file '{}' is outside '{}'",
                    rf.display(),
                    req_dir.display()
                ),
            )
        })?;
        let rel_str = rel.to_str().ok_or_else(|| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                "request file path is not valid UTF-8",
            )
        })?;
        if rel_str.is_empty() {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                "request file path must not point to requests directory",
            ));
        }
        Some(rel_str.to_owned())
    } else {
        None
    };

    let filtered_inputs: Vec<String> = non_request_inputs
        .iter()
        .filter(|kv| !is_request_kv(kv))
        .cloned()
        .collect();

    let payload = SavedJobRef {
        request_file: rel_request_file,
        inputs: filtered_inputs,
    };
    let mut encoded = serde_json::to_string(&payload).map_err(|err| {
        MaestroError::new(
            ErrorCode::StoreError,
            format!("failed to serialize request ref for '{job}': {err}"),
        )
    })?;
    encoded.push('\n');
    if encoded.len() as u64 > REQUEST_REF_MAX_BYTES {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("request ref for '{job}' exceeds maximum allowed size"),
        ));
    }

    let ref_path = paths.request_ref_file(job);
    if let Ok(meta) = fs::symlink_metadata(&ref_path) {
        if meta.file_type().is_symlink() {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                format!("request ref '{}' must not be a symlink", ref_path.display()),
            ));
        }
        let _ = fs::remove_file(&ref_path);
    }

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        opts.mode(0o600);
    }
    let mut file = opts.open(&ref_path).map_err(|err| {
        MaestroError::new(
            ErrorCode::StoreError,
            format!(
                "failed to create request ref '{}': {err}",
                ref_path.display()
            ),
        )
    })?;
    #[cfg(unix)]
    {
        if let Err(err) = file.set_permissions(fs::Permissions::from_mode(0o600)) {
            let _ = fs::remove_file(&ref_path);
            return Err(MaestroError::new(
                ErrorCode::StoreError,
                format!(
                    "failed to set permissions on request ref '{}': {err}",
                    ref_path.display()
                ),
            ));
        }
    }
    if let Err(err) = file.write_all(encoded.as_bytes()) {
        let _ = fs::remove_file(&ref_path);
        return Err(MaestroError::new(
            ErrorCode::StoreError,
            format!(
                "failed to write request ref '{}': {err}",
                ref_path.display()
            ),
        ));
    }
    if let Err(err) = file.sync_all() {
        let _ = fs::remove_file(&ref_path);
        return Err(MaestroError::new(
            ErrorCode::StoreError,
            format!("failed to sync request ref '{}': {err}", ref_path.display()),
        ));
    }

    Ok(ref_path)
}

/// Best-effort deletion of `<state_root>/requests/<job>.ref`.
pub fn remove_request_ref(paths: &ConfigPaths, job: &JobId) {
    let req_dir = paths.requests_dir();
    if matches!(fs::symlink_metadata(&req_dir), Ok(meta) if meta.file_type().is_symlink()) {
        return;
    }
    let _ = fs::remove_file(paths.request_ref_file(job));
}

/// Resolves `<state_root>/requests/<job>.ref`, enforcing non-symlink `requests/` and `.ref`,
/// owner euid, mode `0600`, and containment inside `<state_root>/requests/`.
///
/// Accepts both the current JSON format (`request_file` + non-request `inputs`) and legacy
/// plain-text single-path `.ref` files.
pub fn lookup_job_ref(paths: &ConfigPaths, job: &JobId) -> Result<Option<ResolvedJobRef>> {
    let req_dir = paths.requests_dir();
    reject_symlink_dir(&req_dir, "requests")?;

    let ref_path = paths.request_ref_file(job);
    let lmeta = match fs::symlink_metadata(&ref_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(err) => {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "no se pudo inspeccionar referencia de pedido '{}': {err}",
                    ref_path.display()
                ),
            ));
        }
    };

    if lmeta.file_type().is_symlink() {
        return Err(MaestroError::new(
            ErrorCode::PolicyDenied,
            format!(
                "referencia de pedido '{}' no puede ser un symlink",
                ref_path.display()
            ),
        ));
    }
    if !lmeta.file_type().is_file() {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "referencia de pedido '{}' debe ser un archivo regular",
                ref_path.display()
            ),
        ));
    }

    let file = File::open(&ref_path).map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "no se pudo abrir referencia de pedido '{}': {err}",
                ref_path.display()
            ),
        )
    })?;
    let fmeta = file.metadata().map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "no se pudo leer metadatos de referencia '{}': {err}",
                ref_path.display()
            ),
        )
    })?;
    if !fmeta.is_file() {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "referencia de pedido '{}' debe ser un archivo regular",
                ref_path.display()
            ),
        ));
    }

    #[cfg(unix)]
    {
        if fmeta.dev() != lmeta.dev() || fmeta.ino() != lmeta.ino() {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                "referencia de pedido cambió durante la validación",
            ));
        }
        let Some(euid) = current_effective_uid() else {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                "no se pudo verificar el propietario de la referencia de pedido",
            ));
        };
        if fmeta.uid() != euid {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                format!(
                    "referencia de pedido '{}' no pertenece al usuario actual",
                    ref_path.display()
                ),
            ));
        }
        let mode = fmeta.mode() & 0o777;
        if mode != 0o600 {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                format!(
                    "referencia de pedido '{}' debe tener modo 0600 (actual: {mode:04o})",
                    ref_path.display()
                ),
            ));
        }
    }

    if fmeta.len() > REQUEST_REF_MAX_BYTES {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "referencia de pedido '{}' excede el tamaño máximo",
                ref_path.display()
            ),
        ));
    }

    let mut bytes = Vec::new();
    file.take(REQUEST_REF_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "no se pudo leer referencia de pedido '{}': {err}",
                    ref_path.display()
                ),
            )
        })?;
    if bytes.len() as u64 > REQUEST_REF_MAX_BYTES {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "referencia de pedido '{}' excede el tamaño máximo",
                ref_path.display()
            ),
        ));
    }

    let raw = String::from_utf8(bytes).map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "referencia de pedido '{}' no es UTF-8 válido: {err}",
                ref_path.display()
            ),
        )
    })?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    let saved: SavedJobRef = if trimmed.starts_with('{') {
        serde_json::from_str(trimmed).map_err(|err| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "referencia de pedido '{}' tiene formato inválido: {err}",
                    ref_path.display()
                ),
            )
        })?
    } else {
        SavedJobRef {
            request_file: Some(trimmed.to_owned()),
            inputs: Vec::new(),
        }
    };

    let (request_file, request_file_missing) = if let Some(rel_str) = saved.request_file {
        let rel_trimmed = rel_str.trim();
        let rel = Path::new(rel_trimmed);
        if rel_trimmed.is_empty()
            || rel.is_absolute()
            || rel.components().any(|c| {
                matches!(
                    c,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            })
        {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                "referencia de pedido inválida (ruta fuera de requests/)",
            ));
        }

        let target = req_dir.join(rel);
        match fs::symlink_metadata(&target) {
            Ok(_) => (Some(target), false),
            Err(err) if err.kind() == io::ErrorKind::NotFound => (None, true),
            Err(err) => {
                return Err(MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    format!(
                        "no se pudo inspeccionar --request-file '{}': {err}",
                        target.display()
                    ),
                ));
            }
        }
    } else {
        (None, false)
    };

    let inputs = saved
        .inputs
        .into_iter()
        .filter(|kv| !is_request_kv(kv))
        .collect();

    Ok(Some(ResolvedJobRef {
        request_file,
        request_file_missing,
        inputs,
    }))
}
