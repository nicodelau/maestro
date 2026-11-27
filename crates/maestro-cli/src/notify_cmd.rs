use std::sync::Arc;

use maestro_core::{now_ms, JobId, Notifier, NotifyEvent, NotifyKind, Profile, ProjectId};
use maestro_notify::{load_or_init, subscribe_url, HttpTransport, NtfyNotifier};

use crate::paths::ConfigPaths;

/// Rendered output and exit code for `maestro --profile <p> notify test` (§4.9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotifyTestOutput {
    pub exit_code: u8,
    pub stdout: String,
    pub stderr: String,
}

/// Sends a single `NotifyKind::Test` notification using `paths.config_root/notify.toml`.
///
/// Prints the subscription URL exclusively to `stdout` (never to `stderr` or the event log, §8).
/// Fails with exit code `1` on open permissions (`CONFIG_INVALID`) or transport errors (§6).
pub fn run_notify_test(
    paths: &ConfigPaths,
    profile: Profile,
    transport: Arc<dyn HttpTransport>,
) -> NotifyTestOutput {
    let cfg = match load_or_init(&paths.config_root, profile) {
        Ok(cfg) => cfg,
        Err(err) => {
            return NotifyTestOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: format!("error: {err}\n"),
            };
        }
    };

    let topic = cfg.topic.clone();
    let sub_url = subscribe_url(&cfg);

    if !cfg.enabled {
        return NotifyTestOutput {
            exit_code: 0,
            stdout: format!("ntfy disabled in notify.toml ({profile})\nsubscribe: {sub_url}\n"),
            stderr: String::new(),
        };
    }

    let project = match ProjectId::new("maestro") {
        Ok(id) => id,
        Err(err) => {
            return NotifyTestOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: format!("error: {err}\n"),
            };
        }
    };

    let event = NotifyEvent {
        kind: NotifyKind::Test,
        profile,
        project,
        workflow: "notify-test".to_owned(),
        job: JobId::generate(now_ms()),
        step: None,
        code: None,
        approval_id: None,
        tokens_total: None,
        reason: None,
    };

    let notifier = NtfyNotifier::new(cfg, transport);
    match notifier.notify(&event) {
        Ok(()) => NotifyTestOutput {
            exit_code: 0,
            stdout: format!("ntfy test sent ({profile})\nsubscribe: {sub_url}\n"),
            stderr: String::new(),
        },
        Err(err) => {
            let safe_msg = if topic.is_empty() {
                err.message
            } else {
                err.message.replace(&topic, "***")
            };
            NotifyTestOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: format!("error: [{}] {safe_msg}\n", err.code),
            }
        }
    }
}
