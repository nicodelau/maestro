use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use maestro_core::{
    now_ms, sha256_hex, Control, ControlQueue, ErrorCode, Event, EventEnvelope, EventSink, JobId,
    JobStatus, MaestroError, ProjectConfig, ProjectId, Result,
};
use maestro_engine::{preflight, run_job, JobEnv, JobReport, RunInputs};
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

    let mut request_short_sha: Option<String> = None;
    if let Some(req_path) = request_file {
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
        let raw_request = match fs::read_to_string(req_path) {
            Ok(content) => content,
            Err(err) => {
                let _ = writeln!(
                    stderr,
                    "error: no se pudo leer --request-file '{}': {err}",
                    req_path.display()
                );
                return Ok(RunOutcome {
                    exit_code: 2,
                    job_id: None,
                    report: None,
                    stdout: String::new(),
                    stderr,
                });
            }
        };
        let trimmed = raw_request.trim();
        if trimmed.is_empty() {
            let _ = writeln!(
                stderr,
                "error: --request-file '{}' está vacío",
                req_path.display()
            );
            return Ok(RunOutcome {
                exit_code: 2,
                job_id: None,
                report: None,
                stdout: String::new(),
                stderr,
            });
        }
        let digest = sha256_hex(trimmed);
        let short = digest.get(..12).unwrap_or(&digest).to_owned();
        request_short_sha = Some(short);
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
        if validated.workflow().inputs.contains_key("check") && parsed_inputs.get("check").is_none()
        {
            if let Some(check_cmd) = project_cfg
                .check
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                parsed_inputs.insert("check", check_cmd);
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
    store.create_job_with_runner(&project_cfg.id, &job_id, &workflow_name, std::process::id())?;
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

    let job_deps = build_job_deps(
        &effective_loaded,
        &project_cfg,
        &effective_loaded.guard,
        paths,
        Arc::clone(&store),
        &backends,
        notifier_build.notifier,
    )?;

    let job_env = JobEnv {
        profile: effective_loaded.profile.name,
        project: project_cfg,
        repo_root,
        job: job_id.clone(),
        guard: effective_loaded.guard.clone(),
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
        Some(spawn_signal_watcher(
            controls,
            job_id.clone(),
            cancel.clone(),
            backends.active_groups.clone(),
            bg_shutdown.clone(),
            opts.exit_on_second_signal,
        )?)
    } else {
        None
    };

    let report = run_job(plan, job_env, job_deps, cancel).await;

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
