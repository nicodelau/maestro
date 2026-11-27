use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use maestro_core::{ErrorCode, JobId, JobStatus, MaestroError, Result};
use maestro_store::{JobRow, Store};
use tokio_util::sync::CancellationToken;

use crate::config_loader::{self, LoadedProfile};
use crate::paths::{lookup_job_ref, ConfigPaths, REQUEST_GONE_MSG};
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

/// Relaunches a blocked job with the same workflow, project, saved inputs, and saved request
/// (allocating a new job ID and atomically marking the original blocked job `cancelled`).
///
/// Exits with code `2` if the job does not exist, is not `blocked`, violates the one-live-ask
/// rule, is missing required saved inputs, or its saved request file is missing
/// (`REQUEST_GONE_MSG`) or fails the request guard.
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

    if job_row.workflow == "ask" && store.has_live_workflow(&job_row.project, "ask")? {
        return Ok(retry_error_outcome(format!(
            "error: ya hay un pedido corriendo en {}\n",
            job_row.project
        )));
    }

    let (request_file, saved_inputs) = match lookup_job_ref(paths, opts.job_id) {
        Ok(Some(resolved)) => {
            if resolved.request_file_missing {
                return Ok(retry_error_outcome(format!("error: {REQUEST_GONE_MSG}\n")));
            }
            (resolved.request_file, resolved.inputs)
        }
        Ok(None) => (None, Vec::new()),
        Err(err) => {
            return Ok(retry_error_outcome(format!("error: {err}\n")));
        }
    };

    if let Some(err_msg) = check_retry_inputs(
        &job_row,
        request_file.as_deref(),
        &saved_inputs,
        loaded,
        paths,
        opts.cwd,
        opts.home,
    ) {
        return Ok(retry_error_outcome(err_msg));
    }

    drop(store);

    let run_opts = RunOptions {
        workflow: &job_row.workflow,
        project: Some(&job_row.project),
        inputs: &saved_inputs,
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

fn check_retry_inputs(
    job_row: &JobRow,
    request_file: Option<&Path>,
    saved_inputs: &[String],
    loaded: &LoadedProfile,
    paths: &ConfigPaths,
    cwd: &Path,
    home: Option<&Path>,
) -> Option<String> {
    if job_row.workflow == "ask" && request_file.is_none() {
        return Some(format!("error: {REQUEST_GONE_MSG}\n"));
    }

    let mut effective = loaded.clone();
    if let Some(base) = paths.maestro_home.as_deref() {
        effective.guard = effective.guard.with_base_dir(base);
    }
    if let Some(h) = home {
        effective.guard = effective.guard.with_home(h);
    }

    let Ok(wf_path) = resolve_workflow_spec(&job_row.workflow, &effective, paths, cwd, home) else {
        return None;
    };
    let Ok((validated, _)) =
        validate_workflow(&wf_path, &effective, paths, paths.maestro_home.as_deref())
    else {
        return None;
    };

    let inputs_spec = &validated.workflow().inputs;
    if request_file.is_none()
        && inputs_spec
            .get("request")
            .is_some_and(|spec| spec.required && spec.default.is_none())
    {
        return Some(format!("error: {REQUEST_GONE_MSG}\n"));
    }

    let mut provided_keys: BTreeSet<&str> = BTreeSet::new();
    for kv in saved_inputs {
        if let Some((key, _)) = kv.split_once('=') {
            let trimmed = key.trim();
            if !trimmed.is_empty() && trimmed != "request" {
                provided_keys.insert(trimmed);
            }
        }
    }

    let project_has_check = {
        let (projects, _) = config_loader::load_projects(paths, &effective);
        projects
            .iter()
            .find(|p| p.id == job_row.project)
            .and_then(|p| p.check.as_ref())
            .is_some_and(|argv| !argv.is_empty())
    };

    let mut missing = Vec::new();
    for (name, spec) in inputs_spec {
        if name == "request" || !spec.required || spec.default.is_some() {
            continue;
        }
        if name == "check" && spec.input_type.eq_ignore_ascii_case("argv") && project_has_check {
            continue;
        }
        if !provided_keys.contains(name.as_str()) {
            missing.push(name.as_str());
        }
    }

    if !missing.is_empty() {
        return Some(format!(
            "error: no se puede reintentar '{}': faltan los inputs originales obligatorios ({}); volvé a ejecutar `maestro run {}`\n",
            job_row.job,
            missing.join(", "),
            job_row.workflow,
        ));
    }

    None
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
