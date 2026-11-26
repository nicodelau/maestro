use std::fs::{self, File, OpenOptions};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

use maestro_core::{
    AgentKind, ErrorCode, MaestroError, ProjectId, Result, MAX_AGY_PROCS_HARD_CAP,
};
use tokio_util::sync::CancellationToken;

const SLOT_POLL_INTERVAL: Duration = Duration::from_millis(15);

/// Cross-process concurrency caps enforced via `flock` lockfiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotLimits {
    pub agy_profile: u8,
    pub agy_project: u8,
    pub claude_profile: u8,
}

impl Default for SlotLimits {
    fn default() -> Self {
        Self {
            agy_profile: MAX_AGY_PROCS_HARD_CAP,
            agy_project: 2,
            claude_profile: 1,
        }
    }
}

impl SlotLimits {
    /// Validates that configured limits respect the hard caps.
    pub fn validate(&self) -> Result<()> {
        if !(1..=MAX_AGY_PROCS_HARD_CAP).contains(&self.agy_profile) {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "slot agy_profile must be between 1 and {MAX_AGY_PROCS_HARD_CAP}, got {}",
                    self.agy_profile
                ),
            ));
        }
        if !(1..=self.agy_profile).contains(&self.agy_project) {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "slot agy_project ({}) must be between 1 and agy_profile ({})",
                    self.agy_project, self.agy_profile
                ),
            ));
        }
        if self.claude_profile == 0 {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                "slot claude_profile must be at least 1",
            ));
        }
        Ok(())
    }
}

/// Cross-process slot limiter backed by non-blocking `flock(LOCK_EX | LOCK_NB)` lockfiles.
#[derive(Debug, Clone)]
pub struct ProcessSlots {
    lock_dir: PathBuf,
    limits: SlotLimits,
}

impl ProcessSlots {
    /// Opens or creates `lock_dir` and validates `limits`.
    pub fn open(lock_dir: &Path, limits: SlotLimits) -> Result<Self> {
        limits.validate()?;
        fs::create_dir_all(lock_dir).map_err(|err| {
            MaestroError::new(
                ErrorCode::StoreError,
                format!(
                    "failed to create slot lock dir '{}': {err}",
                    lock_dir.display()
                ),
            )
        })?;
        Ok(Self {
            lock_dir: lock_dir.to_path_buf(),
            limits,
        })
    }

    /// Returns the configured [`SlotLimits`].
    pub fn limits(&self) -> SlotLimits {
        self.limits
    }

    /// Returns the directory holding lockfiles.
    pub fn lock_dir(&self) -> &Path {
        &self.lock_dir
    }

    /// Acquires cross-process slot lock(s) in deterministic order (project -> profile) until cancelled.
    pub async fn acquire(
        &self,
        agent: AgentKind,
        project: &ProjectId,
        cancel: &CancellationToken,
    ) -> Result<SlotGuard> {
        match agent {
            AgentKind::Agy => {
                let project_paths: Vec<PathBuf> = (0..self.limits.agy_project)
                    .map(|idx| {
                        self.lock_dir
                            .join(format!("agy-{}-{idx}.lock", project.as_str()))
                    })
                    .collect();
                let project_lock =
                    acquire_one_of(&project_paths, cancel, "project agy slot").await?;

                let profile_paths: Vec<PathBuf> = (0..self.limits.agy_profile)
                    .map(|idx| self.lock_dir.join(format!("agy-{idx}.lock")))
                    .collect();
                let profile_lock =
                    match acquire_one_of(&profile_paths, cancel, "profile agy slot").await {
                        Ok(lock) => lock,
                        Err(err) => {
                            drop(project_lock);
                            return Err(err);
                        }
                    };

                Ok(SlotGuard {
                    _locks: vec![profile_lock, project_lock],
                })
            }
            AgentKind::Claude => {
                let claude_paths: Vec<PathBuf> = (0..self.limits.claude_profile)
                    .map(|idx| self.lock_dir.join(format!("claude-{idx}.lock")))
                    .collect();
                let lock = acquire_one_of(&claude_paths, cancel, "claude slot").await?;
                Ok(SlotGuard { _locks: vec![lock] })
            }
            AgentKind::Grok => Err(MaestroError::new(
                ErrorCode::AdapterUnsupported,
                "grok adapter is not supported",
            )),
        }
    }
}

/// RAII guard holding acquired `flock` descriptors; releasing on drop or process exit.
#[derive(Debug)]
pub struct SlotGuard {
    _locks: Vec<FlockFile>,
}

#[derive(Debug)]
struct FlockFile {
    file: File,
}

impl Drop for FlockFile {
    fn drop(&mut self) {
        // SAFETY: `self.file` owns a valid open file descriptor until `File::drop` runs after this.
        let _ = unsafe { nix::libc::flock(self.file.as_raw_fd(), nix::libc::LOCK_UN) };
    }
}

async fn acquire_one_of(
    paths: &[PathBuf],
    cancel: &CancellationToken,
    label: &str,
) -> Result<FlockFile> {
    loop {
        if cancel.is_cancelled() {
            return Err(MaestroError::new(
                ErrorCode::Cancelled,
                format!("cancelled while waiting for {label}"),
            ));
        }

        for path in paths {
            if let Some(lock) = try_lock_path(path)? {
                return Ok(lock);
            }
        }

        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                return Err(MaestroError::new(
                    ErrorCode::Cancelled,
                    format!("cancelled while waiting for {label}"),
                ));
            }
            _ = tokio::time::sleep(SLOT_POLL_INTERVAL) => {}
        }
    }
}

fn try_lock_path(path: &Path) -> Result<Option<FlockFile>> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|err| {
            MaestroError::new(
                ErrorCode::StoreError,
                format!("failed to open slot lock '{}': {err}", path.display()),
            )
        })?;

    loop {
        // SAFETY: `file` holds a valid open descriptor and `flock` takes an integer fd + flags.
        let rc = unsafe {
            nix::libc::flock(file.as_raw_fd(), nix::libc::LOCK_EX | nix::libc::LOCK_NB)
        };
        if rc == 0 {
            return Ok(Some(FlockFile { file }));
        }

        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(code) if code == nix::libc::EINTR => continue,
            Some(code) if code == nix::libc::EWOULDBLOCK || code == nix::libc::EAGAIN => {
                return Ok(None);
            }
            _ => {
                return Err(MaestroError::new(
                    ErrorCode::StoreError,
                    format!("failed to acquire flock '{}': {err}", path.display()),
                ));
            }
        }
    }
}
