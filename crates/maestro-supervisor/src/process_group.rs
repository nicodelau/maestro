use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use maestro_core::{ErrorCode, MaestroError, Result};
use nix::errno::Errno;
use nix::sys::signal::{killpg, Signal};
use nix::unistd::Pid;

/// Tracks process groups (`pgid`) spawned by this supervisor so signals can only target owned groups.
#[derive(Debug, Default, Clone)]
pub struct ProcessGroupRegistry {
    owned: Arc<Mutex<HashSet<i32>>>,
}

impl ProcessGroupRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a `pgid` spawned by this supervisor.
    pub fn register(&self, pgid: i32) {
        if pgid > 0 {
            if let Ok(mut set) = self.owned.lock() {
                set.insert(pgid);
            }
        }
    }

    /// Unregisters a `pgid` after its process has been waited on or dropped.
    pub fn unregister(&self, pgid: i32) {
        if let Ok(mut set) = self.owned.lock() {
            set.remove(&pgid);
        }
    }

    /// Returns `true` if `pgid` is currently registered as owned by this supervisor.
    pub fn is_owned(&self, pgid: i32) -> bool {
        if pgid <= 0 {
            return false;
        }
        self.owned
            .lock()
            .map(|set| set.contains(&pgid))
            .unwrap_or(false)
    }

    /// Returns `true` if any process in `pgid` is still alive (`killpg(pgid, None)` != `ESRCH`).
    pub fn group_is_alive(&self, pgid: i32) -> bool {
        if !self.is_owned(pgid) {
            return false;
        }
        !matches!(
            killpg(Pid::from_raw(pgid), None::<Signal>),
            Err(Errno::ESRCH)
        )
    }

    /// Sends `sig` to `pgid` if and only if `pgid` is owned by this supervisor; otherwise returns `PolicyDenied`.
    pub fn signal_group(&self, pgid: i32, sig: Signal) -> Result<()> {
        if !self.is_owned(pgid) {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                format!("refusing to signal unowned process group {pgid}"),
            ));
        }

        match killpg(Pid::from_raw(pgid), sig) {
            Ok(()) => Ok(()),
            Err(Errno::ESRCH) => Ok(()),
            Err(err) => Err(MaestroError::new(
                ErrorCode::Unknown,
                format!("failed to signal pgid {pgid} with {sig}: {err}"),
            )),
        }
    }
}
