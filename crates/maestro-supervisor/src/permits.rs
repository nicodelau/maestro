use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use maestro_core::{ErrorCode, MaestroError, ProjectId, Result, MAX_AGY_PROCS_HARD_CAP};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

/// Concurrency limiter for `agy` processes enforcing both profile-wide and per-project caps.
#[derive(Debug)]
pub struct AgyPermits {
    max_procs: usize,
    max_per_project: usize,
    profile_sem: Arc<Semaphore>,
    project_sems: Mutex<HashMap<ProjectId, Arc<Semaphore>>>,
    in_use: Arc<AtomicUsize>,
}

impl AgyPermits {
    /// Creates an `AgyPermits` limiter, rejecting `max_procs > 3` or `max_per_project > max_procs`.
    pub fn new(max_procs: u8, max_per_project: u8) -> Result<Self> {
        if !(1..=MAX_AGY_PROCS_HARD_CAP).contains(&max_procs) {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "agy max_procs must be between 1 and {MAX_AGY_PROCS_HARD_CAP}, got {max_procs}"
                ),
            ));
        }
        if !(1..=max_procs).contains(&max_per_project) {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "agy max_per_project ({max_per_project}) must be between 1 and max_procs ({max_procs})"
                ),
            ));
        }

        Ok(Self {
            max_procs: usize::from(max_procs),
            max_per_project: usize::from(max_per_project),
            profile_sem: Arc::new(Semaphore::new(usize::from(max_procs))),
            project_sems: Mutex::new(HashMap::new()),
            in_use: Arc::new(AtomicUsize::new(0)),
        })
    }

    /// Acquires a per-project permit first and then a profile-wide permit, respecting cancellation.
    pub async fn acquire(
        &self,
        project: &ProjectId,
        cancel: &CancellationToken,
    ) -> Result<AgyPermit> {
        let project_sem = {
            let mut map = self.project_sems.lock().map_err(|_| {
                MaestroError::new(ErrorCode::Unknown, "agy project_sems mutex poisoned")
            })?;
            Arc::clone(
                map.entry(project.clone())
                    .or_insert_with(|| Arc::new(Semaphore::new(self.max_per_project))),
            )
        };

        let project_permit = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                return Err(MaestroError::new(
                    ErrorCode::Cancelled,
                    "cancelled while waiting for project agy permit",
                ));
            }
            res = project_sem.acquire_owned() => {
                res.map_err(|_| MaestroError::new(ErrorCode::Cancelled, "project agy semaphore closed"))?
            }
        };

        let profile_permit = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                drop(project_permit);
                return Err(MaestroError::new(
                    ErrorCode::Cancelled,
                    "cancelled while waiting for profile agy permit",
                ));
            }
            res = Arc::clone(&self.profile_sem).acquire_owned() => {
                res.map_err(|_| MaestroError::new(ErrorCode::Cancelled, "profile agy semaphore closed"))?
            }
        };

        self.in_use.fetch_add(1, Ordering::SeqCst);

        Ok(AgyPermit {
            _project_permit: project_permit,
            _profile_permit: profile_permit,
            in_use: Arc::clone(&self.in_use),
        })
    }

    /// Returns the number of currently active `agy` permits across the profile.
    pub fn in_use(&self) -> usize {
        self.in_use.load(Ordering::SeqCst)
    }

    /// Returns the configured profile-wide cap.
    pub fn max_procs(&self) -> usize {
        self.max_procs
    }

    /// Returns the configured per-project cap.
    pub fn max_per_project(&self) -> usize {
        self.max_per_project
    }
}

/// RAII guard for an acquired `agy` concurrency slot.
#[derive(Debug)]
pub struct AgyPermit {
    _project_permit: OwnedSemaphorePermit,
    _profile_permit: OwnedSemaphorePermit,
    in_use: Arc<AtomicUsize>,
}

impl Drop for AgyPermit {
    fn drop(&mut self) {
        self.in_use.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Concurrency limiter for `claude` processes at the profile level.
#[derive(Debug)]
pub struct ClaudePermits {
    max_procs: usize,
    sem: Arc<Semaphore>,
    in_use: Arc<AtomicUsize>,
}

impl ClaudePermits {
    /// Creates a `ClaudePermits` limiter with `max_procs >= 1`.
    pub fn new(max_procs: u8) -> Result<Self> {
        if max_procs == 0 {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                "claude max_procs must be at least 1",
            ));
        }

        Ok(Self {
            max_procs: usize::from(max_procs),
            sem: Arc::new(Semaphore::new(usize::from(max_procs))),
            in_use: Arc::new(AtomicUsize::new(0)),
        })
    }

    /// Acquires a profile-wide `claude` permit, respecting cancellation.
    pub async fn acquire(&self, cancel: &CancellationToken) -> Result<ClaudePermit> {
        let permit = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                return Err(MaestroError::new(
                    ErrorCode::Cancelled,
                    "cancelled while waiting for claude permit",
                ));
            }
            res = Arc::clone(&self.sem).acquire_owned() => {
                res.map_err(|_| MaestroError::new(ErrorCode::Cancelled, "claude semaphore closed"))?
            }
        };

        self.in_use.fetch_add(1, Ordering::SeqCst);

        Ok(ClaudePermit {
            _permit: permit,
            in_use: Arc::clone(&self.in_use),
        })
    }

    /// Returns the number of currently active `claude` permits.
    pub fn in_use(&self) -> usize {
        self.in_use.load(Ordering::SeqCst)
    }

    /// Returns the configured `claude` concurrency cap.
    pub fn max_procs(&self) -> usize {
        self.max_procs
    }
}

/// RAII guard for an acquired `claude` concurrency slot.
#[derive(Debug)]
pub struct ClaudePermit {
    _permit: OwnedSemaphorePermit,
    in_use: Arc<AtomicUsize>,
}

impl Drop for ClaudePermit {
    fn drop(&mut self) {
        self.in_use.fetch_sub(1, Ordering::SeqCst);
    }
}
