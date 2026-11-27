use std::path::{Path, PathBuf};

use maestro_core::{ErrorCode, JobId, JobStatus, MaestroError, ProjectId, Result};
use maestro_store::{JobRow, Store};
use tokio_util::sync::CancellationToken;

use crate::config_loader::LoadedProfile;
use crate::paths::{lookup_request_ref, ConfigPaths, RequestRefLookup, REQUEST_GONE_MSG};
use crate::run_cmd::{execute_run_for_retry, resolve_workflow_spec, RunOptions, RunOutcome};
use crate::validate_cmd::validate_workflow;
use crate::wiring::JobBackends;

/// Options controlling a `maestro retry <job>` execution.
pub struct RetryOptions<'a> {
    pub job_id: &'a JobId,
    pub cwd: &'a Path,
    pub home: Option<&'a Path>,
    pub install_signals: bool,
    pub exit_on_second_signal: bool,
}

/// Runs `maestro --profile <p> retry <job>` in the foreground (same runtime semantics as `run`).
pub async fn run_retry_foreground(
    job_id: &JobId,
    loaded: &LoadedProfile,
    paths: &ConfigPaths,
) -> Result<RunOutcome> {
    let cwd = std::env::current_dir().map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("failed to determine current directory: {err}"),
        )
    })?;
    let home = dirs::home_dir().or_else(|| std::env::var_os("HOME").map(PathBuf::from));

    let opts = RetryOptions {
        job_id,
        cwd: &cwd,
        home: home.as_deref(),
        install_signals: true,
        exit_on_second_signal: true,
    };

    let mut outcome = execute_retry_with(
        opts,
        loaded,
        paths,
        CancellationToken::new(),
        JobBackends::real,
    )
    .await?;
    if outcome.stdout.is_empty() {
        outcome.stdout = outcome.format_summary();
    }
    Ok(outcome)
}

/// Relaunches a blocked job with the same workflow, project, and saved request (new job ID).
///
/// Exits with code `2` if the job does not exist, is not `blocked`, violates the one-live-ask
/// rule, or its saved request file is missing (`REQUEST_GONE_MSG`) or fails the request guard.
pub async fn execute_retry_with<F>(
    opts: RetryOptions<'_>,
    loaded: &LoadedProfile,
    paths: &ConfigPaths,
    cancel: CancellationToken,
    make_backends: F,
) -> Result<RunOutcome>
where
    F: FnOnce(&JobId, &Path) -> JobBackends,
{
    if !paths.sqlite_db().exists() {
        return Ok(retry_error_outcome(format!(
            "error: el job '{}' no existe en el perfil '{}'\n",
            opts.job_id, loaded.profile.name
        )));
    }

    let store = Store::open(&paths.sqlite_db(), loaded.profile.name)?;
    let Some(job_row) = store.job(opts.job_id)? else {
        return Ok(retry_error_outcome(format!(
            "error: el job '{}' no existe en el perfil '{}'\n",
            opts.job_id, loaded.profile.name
        )));
    };

    if job_row.status != JobStatus::Blocked {
        return Ok(retry_error_outcome(format!(
            "error: el job '{}' no está bloqueado (estado: {})\n",
            opts.job_id, job_row.status
        )));
    }

    if job_row.workflow == "ask" && has_live_ask_in_store(&store, &job_row.project)? {
        return Ok(retry_error_outcome(format!(
            "error: ya hay un pedido corriendo en {}\n",
            job_row.project
        )));
    }

    let request_file = match lookup_request_ref(paths, opts.job_id) {
        Ok(RequestRefLookup::Found(path)) => Some(path),
        Ok(RequestRefLookup::Missing) => {
            if workflow_requires_request(&job_row, loaded, paths, opts.cwd, opts.home) {
                return Ok(retry_error_outcome(format!("error: {REQUEST_GONE_MSG}\n")));
            }
            None
        }
        Err(err) => {
            return Ok(retry_error_outcome(format!("error: {err}\n")));
        }
    };

    drop(store);

    let run_opts = RunOptions {
        workflow: &job_row.workflow,
        project: Some(&job_row.project),
        inputs: &[],
        cwd: opts.cwd,
        home: opts.home,
        install_signals: opts.install_signals,
        exit_on_second_signal: opts.exit_on_second_signal,
    };

    execute_run_for_retry(
        run_opts,
        request_file.as_deref(),
        opts.job_id,
        loaded,
        paths,
        cancel,
        make_backends,
    )
    .await
}

/// Returns `true` when `project` already has a live `ask` job in `store`.
pub fn has_live_ask_in_store(store: &Store, project: &ProjectId) -> Result<bool> {
    let jobs = store.jobs(Some(project), 50)?;
    Ok(jobs
        .iter()
        .any(|row| row.workflow == "ask" && row.status.is_live()))
}

fn workflow_requires_request(
    job_row: &JobRow,
    loaded: &LoadedProfile,
    paths: &ConfigPaths,
    cwd: &Path,
    home: Option<&Path>,
) -> bool {
    if job_row.workflow == "ask" {
        return true;
    }
    let mut effective = loaded.clone();
    if let Some(base) = paths.maestro_home.as_deref() {
        effective.guard = effective.guard.with_base_dir(base);
    }
    if let Some(h) = home {
        effective.guard = effective.guard.with_home(h);
    }
    let Ok(wf_path) = resolve_workflow_spec(&job_row.workflow, &effective, paths, cwd, home) else {
        return true;
    };
    let Ok((validated, _)) =
        validate_workflow(&wf_path, &effective, paths, paths.maestro_home.as_deref())
    else {
        return false;
    };
    validated.workflow().inputs.contains_key("request")
}

fn retry_error_outcome(stderr: String) -> RunOutcome {
    RunOutcome {
        exit_code: 2,
        job_id: None,
        report: None,
        stdout: String::new(),
        stderr,
    }
}
