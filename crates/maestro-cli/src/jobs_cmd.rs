use std::fmt::Write as _;

use maestro_core::{block_reason_es, JobStatus, ProjectId, Result};
use maestro_store::Store;

/// Rendered output for `maestro --profile <p> jobs [--project <id>]` (§4.9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobsOutput {
    pub stdout: String,
    pub stderr: String,
}

/// Formats recent jobs and pending approvals for the active profile (optionally filtered by project).
pub fn run_jobs(store: &Store, project: Option<&ProjectId>, limit: usize) -> Result<JobsOutput> {
    let jobs = store.jobs(project, limit)?;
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
            let reason_suffix = if job.status == JobStatus::Blocked {
                store
                    .last_step_failure(&job.job)
                    .ok()
                    .flatten()
                    .map(|(code, detail)| format!("\t{}", block_reason_es(code, detail.as_deref())))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let _ = writeln!(
                stdout,
                "  {}\t{}\t{}\t{}\ttokens={}{}",
                job.job, job.project, job.workflow, job.status, tokens, reason_suffix
            );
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
