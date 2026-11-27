use std::fmt::Write as _;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Maximum allowed size of a `--request-file` payload (128 KiB, spec 0003 §4).
pub const REQUEST_FILE_MAX_BYTES: u64 = 128 * 1024;

use maestro_core::{
    now_ms, sha256_hex, Control, ControlQueue, ErrorCode, Event, EventEnvelope, EventSink, JobId,
    JobStatus, MaestroError, ProjectConfig, ProjectId, Result,
};
use maestro_engine::{preflight, run_job, JobEnv, JobReport, RunInputs};
use maestro_store::Store;
use tokio_util::sync::CancellationToken;

use crate::config_loader::{self, LoadedProfile};
use crate::paths::{remove_request_ref, resolve_workflow_path_from, write_job_ref, ConfigPaths};
use crate::signals::spawn_signal_watcher;
use crate::validate_cmd::validate_workflow;
use crate::wiring::{
    build_job_deps, build_run_notifier, recover_stale_jobs, JobBackends, HEARTBEAT_INTERVAL,
    STALE_AFTER_MS,
};

/// Options controlling a single `maestro run` invocation.
pub struct RunOptions<'a> {
    pub workflow: &'a str,
    pub project: Option<&'a ProjectId>,
    pub inputs: &'a [String],
    pub cwd: &'a Path,
    pub home: Option<&'a Path>,
    pub install_signals: bool,
    pub exit_on_second_signal: bool,
}

/// Result of executing `maestro run`.
#[derive(Debug, Clone)]
pub struct RunOutcome {
    pub exit_code: u8,
    pub job_id: Option<JobId>,
    pub report: Option<JobReport>,
    pub stdout: String,
    pub stderr: String,
}

impl RunOutcome {
    /// Formats a concise one-line status summary for stdout without leaking prompts or secrets.
    pub fn format_summary(&self) -> String {
        let (Some(job_id), Some(report)) = (self.job_id.as_ref(), self.report.as_ref()) else {
            return String::new();
        };
        match report.status {
            JobStatus::Done => format!("job {job_id} done (tokens: {})\n", report.usage.total),
            JobStatus::Blocked => {
                let step = report.failed_step.as_ref().map_or("-", |s| s.as_str());
                let code = report.code.map_or("UNKNOWN", |c| c.as_str());
                format!(
                    "job {job_id} blocked (step: {step}, code: {code}, tokens: {})\n",
                    report.usage.total
                )
            }
            JobStatus::Cancelled => {
                format!("job {job_id} cancelled (tokens: {})\n", report.usage.total)
            }
            other => format!("job {job_id} {other} (tokens: {})\n", report.usage.total),
        }
    }
}

/// Runs `maestro --profile <p> run <workflow> [--project <id>] [--request-file <path>] [k=v ...]`
/// in the foreground (D3).
pub async fn run_foreground(
    workflow: &str,
    project: Option<&ProjectId>,
    request_file: Option<&Path>,
    inputs: &[String],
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

    let opts = RunOptions {
        workflow,
        project,
        inputs,
        cwd: &cwd,
        home: home.as_deref(),
        install_signals: true,
        exit_on_second_signal: true,
    };

    let mut outcome = execute_run_with_request_file(
        opts,
        request_file,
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

/// Executes a workflow with injectable backends and cancellation token (used by both production
/// foreground runs and deterministic tests).
#[allow(dead_code)] // used by integration tests (tests/run.rs) via #[path]
pub async fn execute_run_with<F>(
    opts: RunOptions<'_>,
    loaded: &LoadedProfile,
    paths: &ConfigPaths,
    cancel: CancellationToken,
    make_backends: F,
) -> Result<RunOutcome>
where
    F: FnOnce(&JobId, &Path) -> JobBackends,
{
    execute_run_with_request_file(opts, None, loaded, paths, cancel, make_backends).await
}

/// Executes a workflow with an optional `--request-file <path>` that populates input `request`
/// without ever logging or passing its contents in argv or events (only a short sha256 is logged).
pub async fn execute_run_with_request_file<F>(
    opts: RunOptions<'_>,
    request_file: Option<&Path>,
    loaded: &LoadedProfile,
    paths: &ConfigPaths,
    cancel: CancellationToken,
    make_backends: F,
) -> Result<RunOutcome>
where
    F: FnOnce(&JobId, &Path) -> JobBackends,
{
    execute_run_inner(
        opts,
        request_file,
        false,
        None,
        loaded,
        paths,
        cancel,
        make_backends,
    )
    .await
}

/// Executes a workflow as a retry of `retry_of`: preserves the saved request file on early exits
/// or if the retried job blocks again, and removes both the request file and refs on `Done`/`Cancelled`.
pub async fn execute_run_for_retry<F>(
    opts: RunOptions<'_>,
    request_file: Option<&Path>,
    retry_of: &JobId,
    loaded: &LoadedProfile,
    paths: &ConfigPaths,
    cancel: CancellationToken,
    make_backends: F,
) -> Result<RunOutcome>
where
    F: FnOnce(&JobId, &Path) -> JobBackends,
{
    execute_run_inner(
        opts,
        request_file,
        true,
        Some(retry_of),
        loaded,
        paths,
        cancel,
        make_backends,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn execute_run_inner<F>(
    opts: RunOptions<'_>,
    request_file: Option<&Path>,
    preserve_request_on_early_exit: bool,
    retry_of: Option<&JobId>,
    loaded: &LoadedProfile,
    paths: &ConfigPaths,
    cancel: CancellationToken,
    make_backends: F,
) -> Result<RunOutcome>
where
    F: FnOnce(&JobId, &Path) -> JobBackends,
{
    let mut stderr = String::new();

    let mut request_short_sha: Option<String> = None;
    let mut request_file_guard: Option<RequestFileGuard> = None;
    let mut request_body: Option<String> = None;
    if let Some(req_path) = request_file {
        let (mut guard, trimmed) = match load_and_validate_request_file(req_path, paths) {
            Ok(pair) => pair,
            Err(err) => {
                let _ = writeln!(stderr, "error: {err}");
                return Ok(RunOutcome {
                    exit_code: 2,
                    job_id: None,
                    report: None,
                    stdout: String::new(),
                    stderr,
                });
            }
        };
        if preserve_request_on_early_exit {
            guard.disarm();
        }
        let digest = sha256_hex(&trimmed);
        let short = digest.get(..12).unwrap_or(&digest).to_owned();
        request_short_sha = Some(short);
        request_file_guard = Some(guard);
        request_body = Some(trimmed);
    }

    let mut parsed_inputs = match RunInputs::parse_kv(opts.inputs) {
        Ok(parsed) => parsed,
        Err(err) => {
            let _ = writeln!(stderr, "error: {err}");
            return Ok(RunOutcome {
                exit_code: 2,
                job_id: None,
                report: None,
                stdout: String::new(),
                stderr,
            });
        }
    };

    if let Some(trimmed) = request_body {
        if parsed_inputs.get("request").is_some() {
            let _ = writeln!(
                stderr,
                "error: duplicate input key 'request' (provided both via --request-file and inputs)"
            );
            return Ok(RunOutcome {
                exit_code: 2,
                job_id: None,
                report: None,
                stdout: String::new(),
                stderr,
            });
        }
        parsed_inputs.insert("request", trimmed);
    }

    let effective_loaded = with_effective_guard(loaded, paths, opts.home);

    let wf_path =
        match resolve_workflow_spec(opts.workflow, &effective_loaded, paths, opts.cwd, opts.home) {
            Ok(path) => path,
            Err(err) => {
                let _ = writeln!(stderr, "error: {err}");
                return Ok(RunOutcome {
                    exit_code: 2,
                    job_id: None,
                    report: None,
                    stdout: String::new(),
                    stderr,
                });
            }
        };

    let (validated, val_warnings) = match validate_workflow(
        &wf_path,
        &effective_loaded,
        paths,
        paths.maestro_home.as_deref(),
    ) {
        Ok(pair) => pair,
        Err(issues) => {
            for issue in issues {
                let _ = writeln!(stderr, "{issue}");
            }
            return Ok(RunOutcome {
                exit_code: 2,
                job_id: None,
                report: None,
                stdout: String::new(),
                stderr,
            });
        }
    };

    for warn in val_warnings {
        let _ = writeln!(stderr, "warning: {}: {}", warn.pointer, warn.message);
    }
    for warn in effective_loaded.router.warnings() {
        let _ = writeln!(stderr, "warning: router: {warn}");
    }

    let project_res =
        resolve_project_with_home(opts.project, opts.cwd, opts.home, &effective_loaded, paths);
    if let Ok((ref project_cfg, _)) = project_res {
        if validated
            .workflow()
            .inputs
            .get("check")
            .is_some_and(|spec| spec.input_type.eq_ignore_ascii_case("argv"))
            && parsed_inputs.get_argv("check").is_none()
            && parsed_inputs.get("check").is_none()
        {
            if let Some(check_argv) = project_cfg.check.as_ref().filter(|v| !v.is_empty()) {
                parsed_inputs.insert_argv("check", check_argv.clone());
            }
        }
    }

    let (plan, pf_warnings) = match preflight(&validated, parsed_inputs, &effective_loaded.guard) {
        Ok(pair) => pair,
        Err(issues) => {
            for issue in issues {
                let _ = writeln!(
                    stderr,
                    "[{}] {}: {}",
                    issue.code, issue.pointer, issue.message
                );
            }
            return Ok(RunOutcome {
                exit_code: 2,
                job_id: None,
                report: None,
                stdout: String::new(),
                stderr,
            });
        }
    };

    for warn in pf_warnings {
        let _ = writeln!(
            stderr,
            "warning: [{}] {}: {}",
            warn.code, warn.pointer, warn.message
        );
    }

    let (project_cfg, repo_root) = match project_res {
        Ok(pair) => pair,
        Err(err) => {
            let _ = writeln!(stderr, "error: {err}");
            return Ok(RunOutcome {
                exit_code: 2,
                job_id: None,
                report: None,
                stdout: String::new(),
                stderr,
            });
        }
    };

    let store = Arc::new(Store::open(
        &paths.sqlite_db(),
        effective_loaded.profile.name,
    )?);

    let recovered = recover_stale_jobs(&store, now_ms(), STALE_AFTER_MS)?;
    for stale in recovered {
        let _ = writeln!(
            stderr,
            "warning: marked stale job '{}' as blocked (runner lost)",
            stale.job
        );
    }

    let job_id = JobId::generate(now_ms());
    let workflow_name = plan.workflow().name.clone();
    let non_request_inputs: Vec<String> = opts
        .inputs
        .iter()
        .filter(|kv| !matches!(kv.split_once('='), Some((k, _)) if k.trim() == "request"))
        .cloned()
        .collect();
    let has_job_ref = request_file_guard.is_some() || !non_request_inputs.is_empty();
    if has_job_ref {
        write_job_ref(
            paths,
            &job_id,
            request_file_guard.as_ref().map(RequestFileGuard::path),
            &non_request_inputs,
        )?;
    }

    let single_live = workflow_name == "ask";
    if let Err(err) = store.create_job_with_runner_atomic(
        &project_cfg.id,
        &job_id,
        &workflow_name,
        std::process::id(),
        single_live,
        retry_of,
    ) {
        if has_job_ref {
            remove_request_ref(paths, &job_id);
        }
        if matches!(err.code, ErrorCode::PolicyDenied | ErrorCode::ConfigInvalid) {
            let _ = writeln!(stderr, "error: {err}");
            return Ok(RunOutcome {
                exit_code: 2,
                job_id: None,
                report: None,
                stdout: String::new(),
                stderr,
            });
        }
        return Err(err);
    }

    if let Some(source_job) = retry_of {
        // Original blocked job was atomically marked `cancelled`; drop its `.ref` immediately so
        // it cannot be retried again or dangle if the new job blocks.
        remove_request_ref(paths, source_job);
    }
    if let Some(short_sha) = request_short_sha {
        let _ = store.append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: effective_loaded.profile.name,
            project: project_cfg.id.clone(),
            job: Some(job_id.clone()),
            step: None,
            event: Event::log_line(None, format!("request sha256:{short_sha}")),
        });
    }
    let _ = std::io::Write::write_all(
        &mut std::io::stderr(),
        format!("job {job_id} started\n").as_bytes(),
    );

    let artifacts_dir = repo_root.join(".maestro").join(job_id.as_str());
    let backends = make_backends(&job_id, &artifacts_dir);

    let notifier_build = build_run_notifier(
        paths,
        effective_loaded.profile.name,
        Arc::clone(&backends.transport),
    );
    if let Some(err) = notifier_build.config_warning {
        let _ = writeln!(stderr, "warning: {err}");
        let _ = store.append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: effective_loaded.profile.name,
            project: project_cfg.id.clone(),
            job: Some(job_id.clone()),
            step: None,
            event: Event::Warning {
                code: err.code,
                message: err.message,
            },
        });
    }

    let job_deps = match build_job_deps(
        &effective_loaded,
        &project_cfg,
        &effective_loaded.guard,
        paths,
        Arc::clone(&store),
        &backends,
        notifier_build.notifier,
    ) {
        Ok(deps) => deps,
        Err(err) => {
            abort_unstarted_job(
                &store,
                effective_loaded.profile.name,
                &project_cfg.id,
                &job_id,
                paths,
                preserve_request_on_early_exit,
            );
            return Err(err);
        }
    };

    let job_env = JobEnv {
        profile: effective_loaded.profile.name,
        project: project_cfg,
        repo_root,
        job: job_id.clone(),
        guard: effective_loaded.guard.clone(),
    };

    let bg_shutdown = CancellationToken::new();

    let sig_task = if opts.install_signals {
        let controls: Arc<dyn ControlQueue> = store.clone();
        match spawn_signal_watcher(
            controls,
            job_id.clone(),
            cancel.clone(),
            backends.active_groups.clone(),
            bg_shutdown.clone(),
            opts.exit_on_second_signal,
        ) {
            Ok(handle) => Some(handle),
            Err(err) => {
                abort_unstarted_job(
                    &store,
                    effective_loaded.profile.name,
                    &job_env.project.id,
                    &job_id,
                    paths,
                    preserve_request_on_early_exit,
                );
                return Err(err);
            }
        }
    } else {
        None
    };

    let hb_task = {
        let store_hb = Arc::clone(&store);
        let job_hb = job_id.clone();
        let pid = std::process::id();
        let stop = bg_shutdown.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(HEARTBEAT_INTERVAL);
            interval.tick().await;
            loop {
                tokio::select! {
                    () = stop.cancelled() => break,
                    _ = interval.tick() => {
                        let _ = store_hb.heartbeat(&job_hb, pid);
                    }
                }
            }
        })
    };

    let report = run_job(plan, job_env, job_deps, cancel).await;

    if matches!(report.status, JobStatus::Done | JobStatus::Cancelled) {
        if let Some(mut guard) = request_file_guard.take() {
            guard.set_delete_on_drop(true);
            drop(guard);
        }
        remove_request_ref(paths, &job_id);
    } else if let Some(ref mut guard) = request_file_guard {
        // Hotfix 0003b: keep the 0600 request file and private `<job>.ref` for blocked jobs.
        guard.disarm();
    }

    bg_shutdown.cancel();
    let _ = hb_task.await;
    if let Some(handle) = sig_task {
        let _ = handle.await;
    }

    if report.status == JobStatus::Cancelled {
        if let Ok(pending) = store.pending(&job_id) {
            for row in pending {
                if matches!(row.control, Control::Cancel) {
                    let _ = store.consume(row.id);
                }
            }
        }
    }

    if !backends.active_groups.is_empty() {
        backends.active_groups.force_kill_all();
        let _ = writeln!(
            stderr,
            "warning: cleaned up lingering owned process groups on exit"
        );
    }

    let exit_code = status_to_exit_code(report.status);
    let outcome = RunOutcome {
        exit_code,
        job_id: Some(job_id),
        report: Some(report),
        stdout: String::new(),
        stderr,
    };
    Ok(outcome)
}

fn abort_unstarted_job(
    store: &Store,
    profile: maestro_core::Profile,
    project: &ProjectId,
    job_id: &JobId,
    paths: &ConfigPaths,
    preserve_for_retry: bool,
) {
    let target = if preserve_for_retry {
        JobStatus::Blocked
    } else {
        JobStatus::Cancelled
    };
    let to_running = store.append(EventEnvelope {
        seq: None,
        ts_ms: now_ms(),
        profile,
        project: project.clone(),
        job: Some(job_id.clone()),
        step: None,
        event: Event::JobStatusChanged {
            from: JobStatus::Queued,
            to: JobStatus::Running,
        },
    });
    if to_running.is_ok() {
        let _ = store.append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile,
            project: project.clone(),
            job: Some(job_id.clone()),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Running,
                to: target,
            },
        });
    }
    if !preserve_for_retry {
        remove_request_ref(paths, job_id);
    }
}

fn status_to_exit_code(status: JobStatus) -> u8 {
    match status {
        JobStatus::Done => 0,
        JobStatus::Blocked => 3,
        JobStatus::Cancelled => 4,
        _ => 1,
    }
}

/// RAII guard that deletes a validated `--request-file` on drop unless disarmed.
struct RequestFileGuard {
    path: PathBuf,
    delete_on_drop: bool,
}

impl RequestFileGuard {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            delete_on_drop: true,
        }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn set_delete_on_drop(&mut self, delete: bool) {
        self.delete_on_drop = delete;
    }

    fn disarm(&mut self) {
        self.delete_on_drop = false;
    }
}

impl Drop for RequestFileGuard {
    fn drop(&mut self) {
        if self.delete_on_drop {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Validates and reads `--request-file` under spec 0003 §4:
/// - must be a regular, non-symlink file inside `<state_root>/requests/`;
/// - on Unix, must be owned by the current effective UID and have exact mode `0600`;
/// - must be non-empty and at most 128 KiB (`REQUEST_FILE_MAX_BYTES`).
fn load_and_validate_request_file(
    req_path: &Path,
    paths: &ConfigPaths,
) -> Result<(RequestFileGuard, String)> {
    let lmeta = fs::symlink_metadata(req_path).map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "no se pudo inspeccionar --request-file '{}': {err}",
                req_path.display()
            ),
        )
    })?;
    if lmeta.file_type().is_symlink() {
        return Err(MaestroError::new(
            ErrorCode::PolicyDenied,
            format!(
                "--request-file '{}' no puede ser un symlink",
                req_path.display()
            ),
        ));
    }
    if !lmeta.file_type().is_file() {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "--request-file '{}' debe ser un archivo regular",
                req_path.display()
            ),
        ));
    }

    let requests_dir = paths.state_root.join("requests");
    if matches!(fs::symlink_metadata(&requests_dir), Ok(meta) if meta.file_type().is_symlink()) {
        return Err(MaestroError::new(
            ErrorCode::PolicyDenied,
            format!(
                "el directorio de pedidos '{}' no puede ser un symlink",
                requests_dir.display()
            ),
        ));
    }
    let canon_dir = fs::canonicalize(&requests_dir).map_err(|_| {
        MaestroError::new(
            ErrorCode::PolicyDenied,
            format!(
                "--request-file debe estar dentro de '{}'",
                requests_dir.display()
            ),
        )
    })?;
    let canon_file = fs::canonicalize(req_path).map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "no se pudo resolver --request-file '{}': {err}",
                req_path.display()
            ),
        )
    })?;
    if !canon_file.starts_with(&canon_dir) || canon_file == canon_dir {
        return Err(MaestroError::new(
            ErrorCode::PolicyDenied,
            format!(
                "--request-file '{}' está fuera de '{}'",
                req_path.display(),
                requests_dir.display()
            ),
        ));
    }

    let file = fs::File::open(&canon_file).map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "no se pudo abrir --request-file '{}': {err}",
                req_path.display()
            ),
        )
    })?;
    let fmeta = file.metadata().map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "no se pudo leer metadatos de --request-file '{}': {err}",
                req_path.display()
            ),
        )
    })?;
    if !fmeta.is_file() {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "--request-file '{}' debe ser un archivo regular",
                req_path.display()
            ),
        ));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if fmeta.dev() != lmeta.dev() || fmeta.ino() != lmeta.ino() {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                "--request-file cambió durante la validación",
            ));
        }
        let Some(euid) = crate::paths::current_effective_uid() else {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                "no se pudo verificar el propietario de --request-file",
            ));
        };
        if fmeta.uid() != euid {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                format!(
                    "--request-file '{}' no pertenece al usuario actual",
                    req_path.display()
                ),
            ));
        }
        let mode = fmeta.mode() & 0o777;
        if mode != 0o600 {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                format!(
                    "--request-file '{}' debe tener modo 0600 (actual: {mode:04o})",
                    req_path.display()
                ),
            ));
        }
    }

    if fmeta.len() > REQUEST_FILE_MAX_BYTES {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "--request-file '{}' excede el tope de 128 KiB",
                req_path.display()
            ),
        ));
    }

    let mut bytes = Vec::new();
    file.take(REQUEST_FILE_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "no se pudo leer --request-file '{}': {err}",
                    req_path.display()
                ),
            )
        })?;
    if bytes.len() as u64 > REQUEST_FILE_MAX_BYTES {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "--request-file '{}' excede el tope de 128 KiB",
                req_path.display()
            ),
        ));
    }

    let raw = String::from_utf8(bytes).map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "--request-file '{}' no es UTF-8 válido: {err}",
                req_path.display()
            ),
        )
    })?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("--request-file '{}' está vacío", req_path.display()),
        ));
    }

    Ok((RequestFileGuard::new(canon_file), trimmed.to_owned()))
}

fn with_effective_guard(
    loaded: &LoadedProfile,
    paths: &ConfigPaths,
    home: Option<&Path>,
) -> LoadedProfile {
    let mut copy = loaded.clone();
    if let Some(base) = paths.maestro_home.as_deref() {
        copy.guard = copy.guard.with_base_dir(base);
    }
    if let Some(h) = home {
        copy.guard = copy.guard.with_home(h);
    }
    copy
}

/// Resolves `<workflow|path.yaml>` according to §4.9:
/// a bare name without `/` is searched as `<name>.yaml` inside the profile's `workflow_dirs`.
pub fn resolve_workflow_spec(
    spec: &str,
    loaded: &LoadedProfile,
    paths: &ConfigPaths,
    cwd: &Path,
    home: Option<&Path>,
) -> Result<PathBuf> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err(MaestroError::new(
            ErrorCode::WorkflowInvalid,
            "workflow name or path must not be empty",
        ));
    }

    if trimmed.contains('/') || trimmed.contains('\\') {
        let raw_path = Path::new(trimmed);
        return Ok(match paths.maestro_home.as_deref() {
            Some(maestro_home) => resolve_workflow_path_from(raw_path, Some(cwd), maestro_home),
            None if raw_path.is_absolute() => raw_path.to_path_buf(),
            None => cwd.join(raw_path),
        });
    }

    let has_ext = trimmed.ends_with(".yaml") || trimmed.ends_with(".yml");
    let filenames: Vec<String> = if has_ext {
        vec![trimmed.to_owned()]
    } else {
        vec![format!("{trimmed}.yaml"), format!("{trimmed}.yml")]
    };

    let mut search_dirs = Vec::new();
    search_dirs.push(paths.workflows_dir());

    let rel_base = paths.maestro_home.as_deref().unwrap_or(cwd);
    for dir_raw in &loaded.guard.allowlist().workflow_dirs {
        let dir_trimmed = dir_raw.trim();
        if dir_trimmed.is_empty() {
            continue;
        }
        let expanded = expand_tilde(dir_trimmed, home);
        let dir = if expanded.is_absolute() {
            expanded
        } else {
            rel_base.join(expanded)
        };
        if !search_dirs.contains(&dir) {
            search_dirs.push(dir);
        }
    }

    for dir in &search_dirs {
        for filename in &filenames {
            let candidate = dir.join(filename);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }

    if has_ext {
        let cwd_candidate = cwd.join(trimmed);
        if cwd_candidate.is_file() {
            return Ok(cwd_candidate);
        }
    }

    Err(MaestroError::new(
        ErrorCode::WorkflowInvalid,
        format!(
            "workflow '{trimmed}' not found in workflow_dirs for profile '{}'",
            loaded.profile.name
        ),
    ))
}

/// Resolves the target project either from `--project <id>` or by matching the git root of `cwd`
/// against configured projects in the active profile (§4.9).
pub fn resolve_project_with_home(
    project_flag: Option<&ProjectId>,
    cwd: &Path,
    home: Option<&Path>,
    loaded: &LoadedProfile,
    paths: &ConfigPaths,
) -> Result<(ProjectConfig, PathBuf)> {
    let effective = with_effective_guard(loaded, paths, home);
    let (projects, _errors) = config_loader::load_projects(paths, &effective);

    if let Some(target_id) = project_flag {
        let project = projects
            .into_iter()
            .find(|p| &p.id == target_id)
            .ok_or_else(|| {
                MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    format!(
                        "project '{target_id}' is not configured for profile '{}'",
                        loaded.profile.name
                    ),
                )
            })?;
        let repo_root = canonicalize_project_repo(&project, home)?;
        return Ok((project, repo_root));
    }

    let git_root = find_git_root(cwd).ok_or_else(|| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            "current directory is not inside a git repository; pass --project <id>",
        )
    })?;

    for project in projects {
        let expanded = expand_tilde(&project.repo, home);
        if let Ok(canon) = fs::canonicalize(&expanded) {
            if canon == git_root {
                return Ok((project, canon));
            }
        }
    }

    Err(MaestroError::new(
        ErrorCode::ConfigInvalid,
        format!(
            "no configured project for profile '{}' matches git root '{}'; pass --project <id>",
            loaded.profile.name,
            git_root.display()
        ),
    ))
}

/// Finds the nearest enclosing git repository root (supports both `.git` directories and worktree
/// `.git` files) without spawning external processes.
pub fn find_git_root(cwd: &Path) -> Option<PathBuf> {
    let abs = fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    for ancestor in abs.ancestors() {
        if ancestor.join(".git").exists() {
            return Some(ancestor.to_path_buf());
        }
    }
    None
}

fn canonicalize_project_repo(project: &ProjectConfig, home: Option<&Path>) -> Result<PathBuf> {
    let expanded = expand_tilde(&project.repo, home);
    fs::canonicalize(&expanded).map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "project '{}' repo '{}' could not be resolved: {err}",
                project.id, project.repo
            ),
        )
    })
}

fn expand_tilde(raw: &str, home: Option<&Path>) -> PathBuf {
    if raw == "~" {
        return home.map_or_else(|| PathBuf::from(raw), Path::to_path_buf);
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return home.map_or_else(|| PathBuf::from(raw), |h| h.join(rest));
    }
    PathBuf::from(raw)
}
