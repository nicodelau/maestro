use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use maestro_core::{now_ms, ErrorCode, MaestroError, Profile, ProjectId, Result};
use serde::{Deserialize, Serialize};

pub const SESSION_VERSION: u32 = 1;

/// Persisted TUI session per profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub version: u32,
    pub profile: Profile,
    pub tabs: Vec<ProjectId>,
    pub active: Option<ProjectId>,
    pub last: Option<ProjectId>,
    pub zoom: bool,
}

impl Session {
    pub fn default_for(profile: Profile, known: &[ProjectId]) -> Self {
        Self {
            version: SESSION_VERSION,
            profile,
            tabs: known.to_vec(),
            active: known.first().cloned(),
            last: None,
            zoom: false,
        }
    }
}

/// Loads `session.json` for `profile`, backing up corrupt files and dropping unknown tabs.
pub fn load_session(
    path: &Path,
    profile: Profile,
    known: &[ProjectId],
) -> Result<(Session, Vec<String>)> {
    if !path.exists() {
        return Ok((Session::default_for(profile, known), Vec::new()));
    }

    let raw = fs::read_to_string(path).map_err(|err| {
        MaestroError::new(
            ErrorCode::StoreError,
            format!("failed to read session file {}: {err}", path.display()),
        )
    })?;

    let mut session: Session = match serde_json::from_str(&raw) {
        Ok(parsed) => parsed,
        Err(err) => {
            let backup_name = format!("session.json.corrupt-{}", now_ms());
            let backup_path = path
                .parent()
                .map(|dir| dir.join(&backup_name))
                .unwrap_or_else(|| Path::new(&backup_name).to_path_buf());
            let _ = fs::rename(path, &backup_path);
            let warning = format!(
                "corrupt session ({err}); backed up to {}",
                backup_path.display()
            );
            return Ok((Session::default_for(profile, known), vec![warning]));
        }
    };

    if session.profile != profile {
        return Err(MaestroError::new(
            ErrorCode::ProfileMismatch,
            format!(
                "session profile '{}' does not match active profile '{profile}'",
                session.profile
            ),
        ));
    }

    let mut warnings = Vec::new();
    let mut filtered_tabs = Vec::with_capacity(session.tabs.len());
    for tab in session.tabs {
        if known.contains(&tab) {
            filtered_tabs.push(tab);
        } else {
            warnings.push(format!("dropped unknown project tab '{tab}'"));
        }
    }
    session.tabs = filtered_tabs;

    if let Some(active) = &session.active {
        if !session.tabs.contains(active) {
            warnings.push(format!("active project '{active}' is not available"));
            session.active = session.tabs.first().cloned();
        }
    } else {
        session.active = session.tabs.first().cloned();
    }

    if let Some(last) = &session.last {
        if !session.tabs.contains(last) || session.active.as_ref() == Some(last) {
            session.last = None;
        }
    }

    Ok((session, warnings))
}

/// Atomically writes `session.json` via temporary file, fsync, and rename.
pub fn save_session(path: &Path, s: &Session) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|err| {
        MaestroError::new(
            ErrorCode::StoreError,
            format!(
                "failed to create session directory {}: {err}",
                parent.display()
            ),
        )
    })?;

    let payload = serde_json::to_string_pretty(s).map_err(|err| {
        MaestroError::new(
            ErrorCode::StoreError,
            format!("failed to serialize session: {err}"),
        )
    })?;

    let tmp_name = format!(
        ".session.json.tmp-{}-{}",
        std::process::id(),
        now_ms()
    );
    let tmp_path = parent.join(tmp_name);

    let write_res = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        file.write_all(payload.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(MaestroError::new(
            ErrorCode::StoreError,
            format!("failed to write temp session {}: {err}", tmp_path.display()),
        ));
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(MaestroError::new(
            ErrorCode::StoreError,
            format!(
                "failed to rename session {} -> {}: {err}",
                tmp_path.display(),
                path.display()
            ),
        ));
    }

    Ok(())
}
