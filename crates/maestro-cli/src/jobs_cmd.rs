use std::fmt::Write as _;

use maestro_core::{ProjectId, Result};
use maestro_store::Store;

/// Rendered output for `maestro --profile <p> jobs [--project <id>] [--ticket <KEY>]` (§4.9 / 0004 §11.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobsOutput {
    pub stdout: String,
    pub stderr: String,
}

/// Formats recent jobs and pending approvals for the active profile (optionally filtered by project).
pub fn run_jobs(store: &Store, project: Option<&ProjectId>, limit: usize) -> Result<JobsOutput> {
    run_jobs_filtered(store, project, None, limit)
}

/// Formats recent jobs and pending approvals optionally filtered by project and/or Jira ticket key.
pub fn run_jobs_filtered(
    store: &Store,
    project: Option<&ProjectId>,
    ticket: Option<&str>,
    limit: usize,
) -> Result<JobsOutput> {
    let jobs = match ticket {
        Some(tk) => store.jobs_for_ticket(tk, project, limit)?,
        None => store.jobs(project, limit)?,
    };
    let approvals = store.pending_approvals(project)?;

    let mut stdout = String::new();
    let _ = writeln!(stdout, "JOBS ({})", jobs.len());
    if jobs.is_empty() {
        let _ = writeln!(stdout, "  (no jobs)");
    } else {
        for job in &jobs {
            let tokens: u64 = store
                .step_rows(&job.job)
                .unwrap_or_default()
                .iter()
                .map(|s| s.tokens_total)
                .sum();
            if let Some(tk) = &job.ticket_key {
                let _ = writeln!(
                    stdout,
                    "  {}\t{}\t{}\t{}\t{}\ttokens={}",
                    tk, job.job, job.project, job.workflow, job.status, tokens
                );
            } else {
                let _ = writeln!(
                    stdout,
                    "  {}\t{}\t{}\t{}\ttokens={}",
                    job.job, job.project, job.workflow, job.status, tokens
                );
            }
        }
    }

    let _ = writeln!(stdout, "PENDING APPROVALS ({})", approvals.len());
    if approvals.is_empty() {
        let _ = writeln!(stdout, "  (no pending approvals)");
    } else {
        for apr in &approvals {
            let _ = writeln!(
                stdout,
                "  {}\t{}\t{}\t{}",
                apr.id, apr.job, apr.step, apr.summary
            );
        }
    }

    Ok(JobsOutput {
        stdout,
        stderr: String::new(),
    })
}
