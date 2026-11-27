use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

/// Maximum allowed size of a `--request-file` payload (128 KiB, spec 0003 §4).
pub const REQUEST_FILE_MAX_BYTES: u64 = 128 * 1024;

use maestro_core::{
    normalize_lexical, now_ms, sha256_hex, validate_ticket_key, Control, ControlQueue, ErrorCode,
    Event, EventEnvelope, EventSink, JobId, JobStatus, MaestroError, Profile, ProjectConfig,
    ProjectId, RepoConfig, RepoMount, Result,
};
use maestro_engine::{preflight_with_repos, run_job, JobEnv, JobRepo, JobReport, RunInputs};
use maestro_store::Store;
use tokio_util::sync::CancellationToken;

use crate::config_loader::{self, LoadedProfile};
use crate::paths::{resolve_workflow_path_from, ConfigPaths};
use crate::signals::spawn_signal_watcher;
use crate::validate_cmd::validate_workflow;
use crate::wiring::{
    build_job_deps, build_run_notifier, recover_stale_jobs, JobBackends, HEARTBEAT_INTERVAL,
    STALE_AFTER_MS,
};

/// Integration hook for the `maestro-jira` crate (built separately).
///
/// Returns a formatted `<ticket>` request payload when Jira is configured for `profile`,
/// or `None` when Jira is not configured (causing a Warning and key-only linking per 0004 §11.3).
pub fn fetch_ticket_request(
    _profile: Profile,
    _ticket: &str,
    _paths: &ConfigPaths,
) -> Option<String> {
    None
}

/// Options controlling a single `maestro run` invocation.
pub struct RunOptions<'a> {
    pub workflow: &'a str,
    pub project: Option<&'a ProjectId>,
    pub ticket: Option<&'a str>,
    pub repos: Option<&'a str>,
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

/// Runs `maestro --profile <p> run <workflow> [--project <id>] [--ticket <KEY>] [--repos a,b] [--request-file <path>] [k=v ...]`
/// in the foreground (D3 / 0004 §11.3).
#[allow(clippy::too_many_arguments)]
pub async fn run_foreground(
    workflow: &str,
    project: Option<&ProjectId>,
    ticket: Option<&str>,
    repos: Option<&str>,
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
        ticket,
        repos,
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
    let mut stderr = String::new();

    let mut request_short_sha: Option<String> = None;
    let mut request_file_guard: Option<RequestFileGuard> = None;
    let mut request_body: Option<String> = None;
    if let Some(req_path) = request_file {
        let (guard, trimmed) = match load_and_validate_request_file(req_path, paths) {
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

    let mut validated_ticket: Option<String> = None;
    let mut ticket_warning: Option<String> = None;
    let mut fetched_ticket_body: Option<String> = None;
    if let Some(raw_ticket) = opts.ticket {
        let tk = raw_ticket.trim();
        if let Err(err) = validate_ticket_key(tk) {
            let _ = writeln!(stderr, "error: {err}");
            return Ok(RunOutcome {
                exit_code: 2,
                job_id: None,
                report: None,
                stdout: String::new(),
                stderr,
            });
        }
        validated_ticket = Some(tk.to_owned());
        match fetch_ticket_request(loaded.profile.name, tk, paths) {
            Some(body) if !body.trim().is_empty() => {
                fetched_ticket_body = Some(body);
            }
            _ => {
                ticket_warning = Some("ticket sin contenido: Jira no configurado".to_owned());
            }
        }
    }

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

    if let Some(ticket_block) = fetched_ticket_body {
        let merged = match parsed_inputs.get("request") {
            Some(extra) if !extra.trim().is_empty() => format!("{extra}\n\n{ticket_block}"),
            _ => ticket_block,
        };
        parsed_inputs.insert("request", merged);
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
    let mut selected_repo_configs: Vec<RepoConfig> = Vec::new();
    if let Ok((ref project_cfg, _)) = project_res {
        selected_repo_configs = match select_job_repos(project_cfg, opts.repos) {
            Ok(list) => list,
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
        if selected_repo_configs.len() == 1
            && validated
                .workflow()
                .inputs
                .get("check")
                .is_some_and(|spec| spec.input_type.eq_ignore_ascii_case("argv"))
            && parsed_inputs.get_argv("check").is_none()
            && parsed_inputs.get("check").is_none()
        {
            if let Some(check_argv) = selected_repo_configs[0]
                .check
                .as_ref()
                .filter(|v| !v.is_empty())
            {
                parsed_inputs.insert_argv("check", check_argv.clone());
            }
        }
    }

    let (plan, pf_warnings) = match preflight_with_repos(
        &validated,
        parsed_inputs,
        &effective_loaded.guard,
        &selected_repo_configs,
    ) {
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

    let (project_cfg, _primary_root) = match project_res {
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

    let cwd_repo_cfg = match choose_cwd_repo(&project_cfg, &selected_repo_configs) {
        Ok(cfg) => cfg,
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

    let repo_root = match canonicalize_repo(&project_cfg.id, &cwd_repo_cfg, opts.home) {
        Ok(p) => p,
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
    let cwd_repo_name = cwd_repo_cfg.name.clone();

    let mut job_repos = Vec::with_capacity(selected_repo_configs.len());
    let mut lock_repos = Vec::with_capacity(selected_repo_configs.len());
    for repo in &selected_repo_configs {
        let canon = match canonicalize_repo(&project_cfg.id, repo, opts.home) {
            Ok(p) => p,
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
        lock_repos.push((repo.name.clone(), canon.clone()));
        job_repos.push(JobRepo {
            name: repo.name.clone(),
            path: canon,
            check: repo.check.clone(),
        });
    }

    let selected_names: HashSet<&str> = selected_repo_configs
        .iter()
        .map(|r| r.name.as_str())
        .collect();
    let repo_mounts: Vec<RepoMount> = project_cfg
        .repos()
        .into_iter()
        .map(|r| {
            let in_job = selected_names.contains(r.name.as_str());
            let expanded = expand_tilde(&r.path, opts.home);
            let path = fs::canonicalize(&expanded).unwrap_or_else(|_| normalize_lexical(&expanded));
            RepoMount {
                name: r.name,
                path,
                in_job,
            }
        })
        .collect();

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
    if let Err(err) = store.create_job_locked(
        &project_cfg.id,
        &job_id,
        &workflow_name,
        std::process::id(),
        validated_ticket.as_deref(),
        &lock_repos,
        Some(&cwd_repo_name),
    ) {
        if matches!(
            err.code,
            ErrorCode::RepoLocked | ErrorCode::TicketBusy | ErrorCode::ConfigInvalid
        ) {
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

    if let Some(msg) = ticket_warning {
        let _ = writeln!(stderr, "warning: {msg}");
        let _ = store.append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: effective_loaded.profile.name,
            project: project_cfg.id.clone(),
            job: Some(job_id.clone()),
            step: None,
            event: Event::Warning {
                code: ErrorCode::ConfigInvalid,
                message: msg,
            },
        });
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

    // F7: warn (non-blocking) if any job repo has uncommitted changes left after a blocked job.
    for repo in &job_repos {
        if let Ok(Some(prev_blocked)) = store.last_blocked_job_for_repo(&project_cfg.id, &repo.name)
        {
            if is_git_repo_dirty(&repo.path) {
                let msg = format!(
                    "repo {} tiene cambios sin commitear ({prev_blocked})",
                    repo.name
                );
                let _ = writeln!(stderr, "warning: {msg}");
                let _ = store.append(EventEnvelope {
                    seq: None,
                    ts_ms: now_ms(),
                    profile: effective_loaded.profile.name,
                    project: project_cfg.id.clone(),
                    job: Some(job_id.clone()),
                    step: None,
                    event: Event::Warning {
                        code: ErrorCode::Unknown,
                        message: msg,
                    },
                });
            }
        }
    }

    let locked_other_repos: HashSet<PathBuf> = store
        .repo_locks()
        .unwrap_or_default()
        .into_iter()
        .filter(|lock| lock.job_id != job_id)
        .map(|lock| lock.repo_path)
        .collect();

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
            let _ = store.release_repo_locks(&job_id);
            return Err(err);
        }
    };

    let job_env = JobEnv {
        profile: effective_loaded.profile.name,
        project: project_cfg,
        repo_root,
        job: job_id.clone(),
        guard: effective_loaded.guard.clone(),
        ticket: validated_ticket,
        cwd_repo: Some(cwd_repo_name),
        job_repos,
        repo_mounts,
        locked_other_repos,
    };

    let bg_shutdown = CancellationToken::new();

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
                bg_shutdown.cancel();
                let _ = hb_task.await;
                let _ = store.release_repo_locks(&job_id);
                return Err(err);
            }
        }
    } else {
        None
    };

    let report = run_job(plan, job_env, job_deps, cancel).await;

    if report.status.is_terminal() {
        let _ = store.release_repo_locks(&job_id);
    }

    if matches!(
        report.status,
        JobStatus::Done | JobStatus::Blocked | JobStatus::Cancelled
    ) {
        drop(request_file_guard.take());
    } else if let Some(ref mut guard) = request_file_guard {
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

fn status_to_exit_code(status: JobStatus) -> u8 {
    match status {
        JobStatus::Done => 0,
        JobStatus::Blocked => 3,
        JobStatus::Cancelled => 4,
        _ => 1,
    }
}

/// RAII guard that deletes a validated `--request-file` on drop unless explicitly disarmed.
struct RequestFileGuard {
    path: Option<PathBuf>,
}

impl RequestFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for RequestFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_file(path);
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
        let Some(euid) = current_effective_uid() else {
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

#[cfg(unix)]
fn current_effective_uid() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    if let Ok(status) = fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Uid:") {
                if let Some(euid) = rest.split_whitespace().nth(1).and_then(|s| s.parse().ok()) {
                    return Some(euid);
                }
            }
        }
    }
    fs::metadata("/proc/self").ok().map(|m| m.uid())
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

/// Parses `--repos a,b` against `project.repos()`, rejecting empty, unknown, or duplicate names (F8/61).
pub fn select_job_repos(
    project: &ProjectConfig,
    repos_flag: Option<&str>,
) -> Result<Vec<RepoConfig>> {
    let all_repos = project.repos();
    let Some(raw) = repos_flag else {
        return Ok(all_repos);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            "--repos no puede estar vacío",
        ));
    }

    let mut seen: HashSet<&str> = HashSet::new();
    let mut selected = Vec::new();
    for part in trimmed.split(',') {
        let name = part.trim();
        if name.is_empty() {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("--repos contiene un nombre vacío: '{raw}'"),
            ));
        }
        if !seen.insert(name) {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("--repos contiene un repo repetido: '{name}'"),
            ));
        }
        let Some(found) = all_repos.iter().find(|r| r.name == name) else {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("repo '{name}' no existe en el proyecto '{}'", project.id),
            ));
        };
        selected.push(found.clone());
    }
    Ok(selected)
}

/// Selects the job's working directory repo (§11.3 / criterion 54):
/// uses the project's primary repo if it is part of the job; otherwise the first repo in the job.
pub fn choose_cwd_repo(project: &ProjectConfig, selected: &[RepoConfig]) -> Result<RepoConfig> {
    let primary = project.primary_repo();
    if let Some(found) = selected.iter().find(|r| r.name == primary.name) {
        return Ok(found.clone());
    }
    selected.first().cloned().ok_or_else(|| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("project '{}' has no repos selected", project.id),
        )
    })
}

/// Resolves the target project either from `--project <id>` or by matching the git root of `cwd`
/// against any repo of configured projects in the active profile (§4.9 / 0004 §2.1 / E17).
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
        let primary = project.primary_repo();
        let repo_root = canonicalize_repo(&project.id, &primary, home)?;
        return Ok((project, repo_root));
    }

    let git_root = find_git_root(cwd).ok_or_else(|| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            "current directory is not inside a git repository; pass --project <id>",
        )
    })?;

    let mut matches: Vec<(ProjectConfig, PathBuf)> = Vec::new();
    for project in projects {
        let matched = project.repos().iter().any(|repo| {
            let expanded = expand_tilde(&repo.path, home);
            fs::canonicalize(&expanded).is_ok_and(|canon| canon == git_root)
        });
        if matched {
            let primary = project.primary_repo();
            let primary_root = canonicalize_repo(&project.id, &primary, home)?;
            matches.push((project, primary_root));
        }
    }

    if matches.len() > 1 {
        let ids: Vec<&str> = matches.iter().map(|(p, _)| p.id.as_str()).collect();
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "ambiguo, usá --project (el repo '{}' pertenece a: {})",
                git_root.display(),
                ids.join(", ")
            ),
        ));
    }

    if let Some(found) = matches.into_iter().next() {
        return Ok(found);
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

fn canonicalize_repo(
    project_id: &ProjectId,
    repo: &RepoConfig,
    home: Option<&Path>,
) -> Result<PathBuf> {
    let expanded = expand_tilde(&repo.path, home);
    fs::canonicalize(&expanded).map_err(|err| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "project '{}' repo '{}' ('{}') could not be resolved: {err}",
                project_id, repo.name, repo.path
            ),
        )
    })
}

fn is_git_repo_dirty(repo_path: &Path) -> bool {
    Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(repo_path)
        .output()
        .is_ok_and(|out| out.status.success() && !out.stdout.is_empty())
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
