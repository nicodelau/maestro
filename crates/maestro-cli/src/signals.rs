use std::sync::Arc;

use maestro_core::{Control, ControlOrigin, ControlQueue, ErrorCode, JobId, MaestroError, Result};
use tokio::signal::unix::{signal, SignalKind};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::wiring::ActiveGroups;

/// Spawns a signal watcher for `SIGINT` and `SIGTERM` (§7.5):
/// - First signal enqueues `Cancel(origin=signal)` and triggers graceful cancellation.
/// - Second signal sends `SIGKILL` to owned process groups and exits with `130` (when enabled).
pub fn spawn_signal_watcher(
    controls: Arc<dyn ControlQueue>,
    job: JobId,
    cancel: CancellationToken,
    active_groups: ActiveGroups,
    shutdown: CancellationToken,
    exit_on_second: bool,
) -> Result<JoinHandle<()>> {
    let mut sigint = signal(SignalKind::interrupt()).map_err(|err| {
        MaestroError::new(
            ErrorCode::Unknown,
            format!("failed to register SIGINT handler: {err}"),
        )
    })?;
    let mut sigterm = signal(SignalKind::terminate()).map_err(|err| {
        MaestroError::new(
            ErrorCode::Unknown,
            format!("failed to register SIGTERM handler: {err}"),
        )
    })?;

    let handle = tokio::spawn(async move {
        let mut count: u32 = 0;
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                _ = sigint.recv() => {
                    count = count.saturating_add(1);
                    if handle_signal(
                        count,
                        &*controls,
                        &job,
                        &cancel,
                        &active_groups,
                        exit_on_second,
                    ) {
                        break;
                    }
                }
                _ = sigterm.recv() => {
                    count = count.saturating_add(1);
                    if handle_signal(
                        count,
                        &*controls,
                        &job,
                        &cancel,
                        &active_groups,
                        exit_on_second,
                    ) {
                        break;
                    }
                }
            }
        }
    });

    Ok(handle)
}

fn handle_signal(
    count: u32,
    controls: &dyn ControlQueue,
    job: &JobId,
    cancel: &CancellationToken,
    active_groups: &ActiveGroups,
    exit_on_second: bool,
) -> bool {
    if count == 1 {
        let _ = controls.enqueue(job, Control::Cancel, ControlOrigin::Signal);
        cancel.cancel();
        false
    } else {
        active_groups.force_kill_all();
        if exit_on_second {
            std::process::exit(130);
        }
        true
    }
}
