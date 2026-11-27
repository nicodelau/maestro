use std::time::Duration;

use maestro_core::{
    now_ms, AgentKind, Control, ControlQueue, Event, EventEnvelope, EventSink, JobId, JobStatus,
    Notifier, NotifyEvent, NotifyKind, Profile, ProjectId, Result, StepId,
};
use tokio_util::sync::CancellationToken;

pub const CONTROL_POLL_INTERVAL: Duration = Duration::from_millis(250);
const SUMMARY_MAX_CHARS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalOutcome {
    Approved,
    Rejected,
    Cancelled,
}

pub fn truncate_summary(raw: &str) -> String {
    raw.chars().take(SUMMARY_MAX_CHARS).collect()
}

pub fn is_agy_command_denial(denial: &str) -> bool {
    let trimmed = denial.trim();
    trimmed == "command" || trimmed.starts_with("command (") || trimmed.starts_with("command(")
}

/// Builds the human-readable approval summary (<= 200 chars) for a permission denial.
///
/// - Claude: lists exact derived rules (`Bash(cargo test --workspace)`, `Write(src/x.rs)`), falling
///   back to denied tool names when no exact rule was derived.
/// - agy: lists exact denied `run_command` command lines as `comando: <cmd>` (plus any non-command
///   denials if present), falling back to raw denial labels otherwise.
pub fn format_permission_approval_summary(
    agent: AgentKind,
    denials: &[String],
    denied_tool_rules: &[String],
) -> String {
    let raw = match agent {
        AgentKind::Claude => {
            if !denied_tool_rules.is_empty() {
                format!("permiso: {}", denied_tool_rules.join(", "))
            } else {
                format!("permiso: {}", denials.join(", "))
            }
        }
        AgentKind::Agy => {
            if !denied_tool_rules.is_empty() {
                let cmd_part = format!("comando: {}", denied_tool_rules.join("; "));
                let other: Vec<&str> = denials
                    .iter()
                    .map(String::as_str)
                    .filter(|d| !is_agy_command_denial(d))
                    .collect();
                if other.is_empty() {
                    cmd_part
                } else {
                    format!("{cmd_part}; permiso: {}", other.join(", "))
                }
            } else {
                format!("permiso: {}", denials.join(", "))
            }
        }
        AgentKind::Grok => format!("permiso: {}", denials.join(", ")),
    };
    truncate_summary(&raw)
}

pub struct WaitApprovalParams<'a> {
    pub profile: Profile,
    pub project: &'a ProjectId,
    pub workflow: &'a str,
    pub job: &'a JobId,
    pub step: &'a StepId,
    pub approval_id: &'a str,
    pub summary: &'a str,
    pub send_notify: bool,
    pub sink: &'a dyn EventSink,
    pub controls: &'a dyn ControlQueue,
    pub notifier: &'a dyn Notifier,
}

pub async fn wait_for_approval(
    params: WaitApprovalParams<'_>,
    cancel: &CancellationToken,
) -> Result<ApprovalOutcome> {
    emit_step_status(
        params.sink,
        params.profile,
        params.project,
        params.job,
        params.step,
        JobStatus::Running,
        JobStatus::WaitingApproval,
    )?;
    emit_job_status(
        params.sink,
        params.profile,
        params.project,
        params.job,
        JobStatus::Running,
        JobStatus::WaitingApproval,
    )?;

    params.sink.append(EventEnvelope {
        seq: None,
        ts_ms: now_ms(),
        profile: params.profile,
        project: params.project.clone(),
        job: Some(params.job.clone()),
        step: Some(params.step.clone()),
        event: Event::ApprovalRequested {
            id: params.approval_id.to_owned(),
            summary: truncate_summary(params.summary),
        },
    })?;

    if params.send_notify {
        let ev = NotifyEvent {
            kind: NotifyKind::WaitingApproval,
            profile: params.profile,
            project: params.project.clone(),
            workflow: params.workflow.to_owned(),
            job: params.job.clone(),
            step: Some(params.step.clone()),
            code: None,
            approval_id: Some(params.approval_id.to_owned()),
            tokens_total: None,
            reason: None,
        };
        send_notification(params.notifier, params.sink, &ev)?;
    }

    loop {
        if cancel.is_cancelled() {
            return Ok(ApprovalOutcome::Cancelled);
        }

        let pending = params.controls.pending(params.job)?;
        for row in pending {
            match &row.control {
                Control::Cancel => {
                    params.controls.consume(row.id)?;
                    return Ok(ApprovalOutcome::Cancelled);
                }
                Control::Approve { approval_id } if approval_id == params.approval_id => {
                    params.controls.consume(row.id)?;
                    params.sink.append(EventEnvelope {
                        seq: None,
                        ts_ms: now_ms(),
                        profile: params.profile,
                        project: params.project.clone(),
                        job: Some(params.job.clone()),
                        step: Some(params.step.clone()),
                        event: Event::ApprovalResolved {
                            id: params.approval_id.to_owned(),
                            approved: true,
                        },
                    })?;
                    emit_step_status(
                        params.sink,
                        params.profile,
                        params.project,
                        params.job,
                        params.step,
                        JobStatus::WaitingApproval,
                        JobStatus::Running,
                    )?;
                    emit_job_status(
                        params.sink,
                        params.profile,
                        params.project,
                        params.job,
                        JobStatus::WaitingApproval,
                        JobStatus::Running,
                    )?;
                    return Ok(ApprovalOutcome::Approved);
                }
                Control::Reject { approval_id } if approval_id == params.approval_id => {
                    params.controls.consume(row.id)?;
                    params.sink.append(EventEnvelope {
                        seq: None,
                        ts_ms: now_ms(),
                        profile: params.profile,
                        project: params.project.clone(),
                        job: Some(params.job.clone()),
                        step: Some(params.step.clone()),
                        event: Event::ApprovalResolved {
                            id: params.approval_id.to_owned(),
                            approved: false,
                        },
                    })?;
                    return Ok(ApprovalOutcome::Rejected);
                }
                _ => {}
            }
        }

        tokio::select! {
            () = cancel.cancelled() => return Ok(ApprovalOutcome::Cancelled),
            () = tokio::time::sleep(CONTROL_POLL_INTERVAL) => {}
        }
    }
}

pub fn send_notification(
    notifier: &dyn Notifier,
    sink: &dyn EventSink,
    ev: &NotifyEvent,
) -> Result<()> {
    match notifier.notify(ev) {
        Ok(()) => {
            sink.append(EventEnvelope {
                seq: None,
                ts_ms: now_ms(),
                profile: ev.profile,
                project: ev.project.clone(),
                job: Some(ev.job.clone()),
                step: ev.step.clone(),
                event: Event::NotificationSent {
                    kind: ev.kind,
                    delivered: true,
                },
            })?;
        }
        Err(err) => {
            sink.append(EventEnvelope {
                seq: None,
                ts_ms: now_ms(),
                profile: ev.profile,
                project: ev.project.clone(),
                job: Some(ev.job.clone()),
                step: ev.step.clone(),
                event: Event::NotificationSent {
                    kind: ev.kind,
                    delivered: false,
                },
            })?;
            sink.append(EventEnvelope {
                seq: None,
                ts_ms: now_ms(),
                profile: ev.profile,
                project: ev.project.clone(),
                job: Some(ev.job.clone()),
                step: ev.step.clone(),
                event: Event::Warning {
                    code: err.code,
                    message: err.message,
                },
            })?;
        }
    }
    Ok(())
}

pub fn emit_job_status(
    sink: &dyn EventSink,
    profile: Profile,
    project: &ProjectId,
    job: &JobId,
    from: JobStatus,
    to: JobStatus,
) -> Result<()> {
    sink.append(EventEnvelope {
        seq: None,
        ts_ms: now_ms(),
        profile,
        project: project.clone(),
        job: Some(job.clone()),
        step: None,
        event: Event::JobStatusChanged { from, to },
    })?;
    Ok(())
}

pub fn emit_step_status(
    sink: &dyn EventSink,
    profile: Profile,
    project: &ProjectId,
    job: &JobId,
    step: &StepId,
    from: JobStatus,
    to: JobStatus,
) -> Result<()> {
    sink.append(EventEnvelope {
        seq: None,
        ts_ms: now_ms(),
        profile,
        project: project.clone(),
        job: Some(job.clone()),
        step: Some(step.clone()),
        event: Event::StepStatusChanged { from, to },
    })?;
    Ok(())
}

pub fn check_cancel_control(controls: &dyn ControlQueue, job: &JobId) -> Result<bool> {
    let pending = controls.pending(job)?;
    for row in pending {
        if matches!(row.control, Control::Cancel) {
            controls.consume(row.id)?;
            return Ok(true);
        }
    }
    Ok(false)
}
